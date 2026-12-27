//! Caller-selected exact GFX overlays, with the installed UI as the default
//! movie provider. No automatic package order or Mods discovery occurs.

use external_cas_assets::{PackageIndex, ResourceKey};
use external_cas_fidelity::installed::{
    DDS_TYPE, GFX_TYPE, InstalledMovie, PinnedAtlasProvider, SourcePin, load_movie_cancellable, load_pinned_movie, movie_key,
    verify_resource_pin,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

const MAX_SELECTED_MOVIES: usize = 64;
const MAX_SELECTED_ATLASES: usize = 64;
const MAX_SELECTED_PACKAGES: usize = 16;
const MAX_SELECTED_ENTRIES: usize = 200_000;

pub(super) struct MovieProviders<'a> {
    base: &'a PackageIndex,
    selected: BTreeMap<ResourceKey, SourcePin>,
    packages: BTreeMap<PathBuf, PackageIndex>,
    consumed: BTreeSet<ResourceKey>,
}

pub(super) struct ResolvedMovie<'a> {
    pub(super) movie: InstalledMovie,
    pub(super) native_pin: Option<SourcePin>,
    pub(super) movie_provider: Option<&'a PackageIndex>,
    pub(super) supplements: Vec<PinnedAtlasProvider<'a>>,
}

impl<'a> MovieProviders<'a> {
    pub(super) fn new(
        base: &'a PackageIndex,
        overrides: &[SourcePin],
        cancel: &AtomicBool,
    ) -> Result<Self, String> {
        let mut result = Self {
            base,
            selected: BTreeMap::new(),
            packages: BTreeMap::new(),
            consumed: BTreeSet::new(),
        };
        let movies = overrides.iter().filter(|pin| pin.key.type_id == GFX_TYPE).count();
        let atlases = overrides.len() - movies;
        if movies > MAX_SELECTED_MOVIES || atlases > MAX_SELECTED_ATLASES {
            return Err("Explicit source UI movie or atlas selection exceeds its count budget".into());
        }
        if movies == 0 && atlases != 0 {
            return Err("Supplemental DDS atlases require an explicit movie override".into());
        }
        if overrides.is_empty() {
            return Ok(result);
        }
        let base_path = base
            .path
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let mut entries = 0usize;
        for selected in overrides {
            if cancel.load(Ordering::Relaxed) {
                return Err("source movie provider selection cancelled".into());
            }
            let is_hash = |value: &str| {
                value.len() == 64
                    && value
                        .bytes()
                        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
            };
            let is_movie = selected.key.type_id == GFX_TYPE;
            if (!is_movie && selected.key.type_id != DDS_TYPE)
                || (is_movie && selected.key.group_id != 0)
                || !is_hash(&selected.index_sha256)
                || !is_hash(&selected.payload_sha256)
            {
                return Err(
                    "Explicit UI selection requires an exact group-zero GFX or full DDS key and exact hashes"
                        .into(),
                );
            }
            if result.selected.contains_key(&selected.key) {
                return Err(if is_movie {
                    "Multiple explicit providers selected for the same full GFX key".into()
                } else {
                    "Multiple explicit providers selected for the same full DDS key".into()
                });
            }
            if is_movie && base
                .matching(selected.key)
                .filter(|entry| !entry.deleted())
                .take(2)
                .count()
                != 1
            {
                return Err(format!(
                    "Selected GFX {} has no unique counterpart in the installed UI package",
                    selected.key
                ));
            }
            let path = ordinary_package(&selected.provider_path)?;
            if path == base_path {
                return Err(
                    "An explicit UI selection must use a provider distinct from the native UI package"
                        .into(),
                );
            }
            if !result.packages.contains_key(&path) {
                if result.packages.len() == MAX_SELECTED_PACKAGES {
                    return Err(
                        "Explicit source UI movie providers exceed the package budget".into(),
                    );
                }
                let index = PackageIndex::open_cancellable(&path, cancel)
                    .map_err(|error| error.to_string())?;
                entries = entries
                    .checked_add(index.entries.len())
                    .ok_or("Source UI provider index size overflow")?;
                if entries > MAX_SELECTED_ENTRIES {
                    return Err(
                        "Explicit source UI movie providers exceed the index-entry budget".into(),
                    );
                }
                result.packages.insert(path.clone(), index);
            }
            let mut selected = selected.clone();
            selected.provider_path = path;
            if !is_movie {
                verify_resource_pin(&result.packages[&selected.provider_path], &selected, cancel)?;
            }
            result.selected.insert(selected.key, selected);
        }
        Ok(result)
    }

    pub(super) fn load(
        &mut self,
        name: &str,
        cancel: &AtomicBool,
    ) -> Result<ResolvedMovie<'_>, String> {
        let native = load_movie_cancellable(self.base, name, cancel)?;
        let Some(selected) = self.selected.get(&movie_key(name)) else {
            return Ok(ResolvedMovie {
                movie: native,
                native_pin: None,
                movie_provider: None,
                supplements: Vec::new(),
            });
        };
        let package = self
            .packages
            .get(&selected.provider_path)
            .ok_or("Selected UI movie package was not retained")?;
        let movie = load_pinned_movie(package, selected, cancel)?;
        for source in [&native, &movie] {
            let inspected = source.inspect()?;
            if !matches!(inspected.exporter_info.as_slice(), [info] if info.movie_name.eq_ignore_ascii_case(name))
            {
                return Err(format!(
                    "The native and selected movie must both declare the original {name} role"
                ));
            }
        }
        self.consumed.insert(selected.key);
        let mut atlas_packages = BTreeMap::<&Path, Vec<&SourcePin>>::new();
        for atlas in self.selected.values().filter(|pin| pin.key.type_id == DDS_TYPE) {
            atlas_packages.entry(&atlas.provider_path).or_default().push(atlas);
        }
        let supplements = atlas_packages.into_iter().map(|(path, pins)| {
            PinnedAtlasProvider { index: &self.packages[path], pins }
        }).collect();
        Ok(ResolvedMovie {
            movie,
            native_pin: Some(native.pin),
            movie_provider: Some(package),
            supplements,
        })
    }

    pub(super) fn finish(&self, pins: &[SourcePin], cancel: &AtomicBool) -> Result<(), String> {
        if let Some(unused) = self
            .selected
            .values()
            .find(|pin| pin.key.type_id == GFX_TYPE && !self.consumed.contains(&pin.key))
        {
            return Err(format!(
                "Selected GFX {} is outside the requested movie dependency graph", unused.key
            ));
        }
        if let Some(unused) = self.selected.values()
            .find(|pin| pin.key.type_id == DDS_TYPE && !pins.contains(pin))
        {
            return Err(format!("Selected DDS {} is unused by the requested movie overrides", unused.key));
        }
        if self.selected.is_empty() {
            return Ok(());
        }
        self.base
            .revalidate(cancel)
            .map_err(|error| error.to_string())?;
        for pin in pins {
            if let Some(package) = self.packages.get(&pin.provider_path) {
                verify_resource_pin(package, pin, cancel)?;
            } else if self.selected.contains_key(&pin.key) {
                verify_resource_pin(self.base, pin, cancel)?;
            }
        }
        Ok(())
    }
}

fn ordinary_package(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute()
        || !path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("package"))
    {
        return Err("An explicit UI movie provider must be an absolute .package file".into());
    }
    for component in path.ancestors() {
        if component.as_os_str().is_empty() {
            continue;
        }
        let metadata = std::fs::symlink_metadata(component).map_err(|error| error.to_string())?;
        #[cfg(windows)]
        let reparse = {
            use std::os::windows::fs::MetadataExt;
            metadata.file_attributes() & 0x400 != 0
        };
        #[cfg(not(windows))]
        let reparse = false;
        if reparse || metadata.file_type().is_symlink() {
            return Err(
                "An explicit UI movie provider path cannot traverse links or reparse points".into(),
            );
        }
        if component == path && !metadata.is_file() {
            return Err("An explicit UI movie provider must be an ordinary .package file".into());
        }
    }
    path.canonicalize().map_err(|error| error.to_string())
}
