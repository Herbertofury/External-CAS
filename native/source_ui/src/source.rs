// SPDX-License-Identifier: GPL-3.0-or-later
#[path = "movie_provider.rs"]
mod movie_provider;
use self::movie_provider::MovieProviders;
use external_cas_assets::PackageIndex;
use external_cas_fidelity::GfxMovie;
use external_cas_fidelity::{
    installed::{SourcePin, load_movie, verify_pin_set},
    ui_layout::{UiPlatform, load_manifest},
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
#[derive(Clone)]
pub struct PreparedResource {
    pub runtime_bytes: Arc<[u8]>,
    pub runtime_sha256: String,
    /// The movie used to prepare these actual runtime bytes. Source bundles
    /// retain the displaced base movie separately for provenance.
    pub(crate) movie_provider: Option<SourcePin>,
}
impl PreparedResource {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self {
            runtime_sha256: format!("{:x}", Sha256::digest(&bytes)),
            runtime_bytes: bytes.into(),
            movie_provider: None,
        }
    }
}
pub struct PreparedUiBundle {
    pub root: String,
    pub resources: BTreeMap<String, PreparedResource>,
    pub source_pins: Vec<SourcePin>,
    pub device_fonts: Vec<(String, Vec<u8>)>,
    /// Original/derived hashes and conversion details; contains private paths.
    pub preparation: Vec<serde_json::Value>,
}
impl PreparedUiBundle {
    pub fn validate(&self) -> Result<(), String> {
        if !self.resources.contains_key(&self.root) {
            return Err("source UI root is absent".into());
        }
        let mut size = 0usize;
        for (name, r) in &self.resources {
            if name.is_empty()
                || !name.is_ascii()
                || name != &name.to_ascii_lowercase()
                || name.contains(['/', '\\', ':', '?', '#'])
                || name == ".."
            {
                return Err("source virtual resource name is invalid".into());
            }
            size = size
                .checked_add(r.runtime_bytes.len())
                .ok_or("source UI byte overflow")?;
            if size > 256 * 1024 * 1024 {
                return Err("prepared UI memory budget exceeded".into());
            }
            if format!("{:x}", Sha256::digest(&r.runtime_bytes)) != r.runtime_sha256 {
                return Err(format!("prepared source UI resource changed: {name}"));
            }
        }
        Ok(())
    }
}
fn bare(s: &str) -> Result<String, String> {
    let n = s
        .strip_suffix(".swf")
        .or_else(|| s.strip_suffix(".gfx"))
        .unwrap_or(s);
    if n.is_empty() || !n.is_ascii() || n.contains(['/', '\\', ':']) {
        Err("unqualified original import name".into())
    } else {
        Ok(n.into())
    }
}
/// Off-UI worker boundary. Read only the explicit package and the original CAS
/// manifest/import graph. It does not index Mods or infer provider precedence.
pub fn prepare_cas_bundle(
    index: &PackageIndex,
    expected_pins: Option<&[SourcePin]>,
    cancel: &AtomicBool,
) -> Result<PreparedUiBundle, String> {
    prepare_movie_bundle(index, "UIContainer", true, expected_pins, cancel)
}
pub fn prepare_movie_bundle(
    index: &PackageIndex,
    root: &str,
    include_cas_widgets: bool,
    expected_pins: Option<&[SourcePin]>,
    cancel: &AtomicBool,
) -> Result<PreparedUiBundle, String> {
    prepare_movie_bundle_with_aliases(
        index,
        root,
        include_cas_widgets,
        &BTreeMap::new(),
        expected_pins,
        cancel,
    )
}
pub fn locale_aliases(locale: &str) -> Result<BTreeMap<String, String>, String> {
    let locale = locale.to_ascii_lowercase();
    let bytes = locale.as_bytes();
    if bytes.len() != 5
        || bytes[2] != b'_'
        || !bytes[..2]
            .iter()
            .chain(bytes[3..].iter())
            .all(u8::is_ascii_alphabetic)
    {
        return Err("explicit installed UI locale must use ll_cc form".into());
    }
    Ok(["LocalizedLibraryBase", "LocalizedLibraryConsole"]
        .into_iter()
        .map(|n| (n.to_ascii_lowercase(), format!("{n}_{locale}")))
        .collect())
}
/// A standalone widget normally runs below UIContainer's preloaded global
/// source libraries. Carry only the host's actual dependency declarations into
/// the in-memory derivative; no host timeline, ActionScript, or artwork is run.
fn host_imports(index: &PackageIndex) -> Result<(SourcePin, Vec<(u16, Vec<u8>, String)>), String> {
    let host = load_movie(index, "UIContainer")?;
    let movie = host.inspect()?;
    let imports=movie.imports.iter().filter(|i|!i.movie.is_empty()).map(|i|{
        let tag=movie.tags.get(i.tag_index).ok_or("source host import tag absent")?;
        if !matches!(tag.code,57|71) {return Err("source host dependency is not ImportAssets".into());}
        if !i.characters.is_empty() {return Err("source host dependency has display symbol bindings; cannot reuse as global-only import".into());}
        Ok((tag.code,movie.payload(tag).to_vec(),i.movie.clone()))
    }).collect::<Result<Vec<_>,String>>()?;
    Ok((host.pin, imports))
}
fn add_host_imports(raw: &[u8], imports: &[(u16, Vec<u8>, String)]) -> Result<Vec<u8>, String> {
    let movie = GfxMovie::inspect(raw).map_err(|e| e.to_string())?;
    let names = movie
        .imports
        .iter()
        .map(|i| i.movie.to_ascii_lowercase())
        .collect::<BTreeSet<_>>();
    let added = imports
        .iter()
        .filter(|(_, _, name)| !names.contains(&name.to_ascii_lowercase()))
        .collect::<Vec<_>>();
    if added.is_empty() {
        return Ok(raw.to_vec());
    }
    let first = movie.tags.first().ok_or("source widget has no tags")?;
    let header = first.payload.start - if first.payload.len() < 63 { 2 } else { 6 };
    let mut out = raw[..header].to_vec();
    fn tag(out: &mut Vec<u8>, code: u16, payload: &[u8]) {
        out.extend_from_slice(&((code << 6) | payload.len().min(63) as u16).to_le_bytes());
        if payload.len() >= 63 {
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        }
        out.extend_from_slice(payload);
    }
    let mut published = false;
    for source in &movie.tags {
        if !published && source.code != 69 {
            for (code, payload, _) in &added {
                tag(&mut out, *code, payload);
            }
            published = true;
        }
        tag(&mut out, source.code, movie.payload(source));
    }
    if !published {
        return Err("source widget has no executable tag boundary".into());
    }
    out.extend_from_slice(&raw[movie.trailing_bytes.clone()]);
    let len = u32::try_from(out.len()).map_err(|_| "source widget extent")?;
    out[4..8].copy_from_slice(&len.to_le_bytes());
    Ok(out)
}
pub fn prepare_movie_bundle_with_aliases(
    index: &PackageIndex,
    root: &str,
    include_cas_widgets: bool,
    aliases: &BTreeMap<String, String>,
    expected_pins: Option<&[SourcePin]>,
    cancel: &AtomicBool,
) -> Result<PreparedUiBundle, String> {
    prepare_movie_bundle_with_overrides(index, root, include_cas_widgets, aliases, &[], expected_pins, cancel)
}

/// Build an explicit movie graph with exact caller-selected provider pins.
/// The original UI package supplies the base graph, widget manifest, fonts,
/// and dependencies outside the selected movie's owned resources.
pub fn prepare_movie_bundle_with_overrides(
    index: &PackageIndex,
    root: &str,
    include_cas_widgets: bool,
    aliases: &BTreeMap<String, String>,
    overrides: &[SourcePin],
    expected_pins: Option<&[SourcePin]>,
    cancel: &AtomicBool,
) -> Result<PreparedUiBundle, String> {
    let root = bare(root)?;
    let mut providers = MovieProviders::new(index, overrides, cancel)?;
    let mut pending = vec![root.clone()];
    let mut pins = Vec::new();
    let host_global_imports = if root != "UIContainer" {
        let (pin, imports) = host_imports(index)?;
        pending.extend(
            imports
                .iter()
                .map(|(_, _, name)| bare(name))
                .collect::<Result<Vec<_>, _>>()?,
        );
        pins.push(pin);
        imports
    } else {
        Vec::new()
    };
    let mut resources = BTreeMap::new();
    if root == "UIContainer" || include_cas_widgets {
        let manifest = load_manifest(index)?;
        if include_cas_widgets {
            pending.extend(
                manifest
                    .manifest
                    .widgets_for_state("cas", UiPlatform::Pc)?
                    .into_iter()
                    .map(|w| w.name),
            );
        }
        pins.push(manifest.pin);
        resources.insert(
            "widgetlist.xml".into(),
            PreparedResource::new(manifest.source_bytes),
        );
    }
    let mut seen = BTreeSet::new();
    let mut preparation = Vec::new();
    let mut source_bytes = 0usize;
    while let Some(name) = pending.pop() {
        if cancel.load(Ordering::Relaxed) {
            return Err("source UI preparation cancelled".into());
        }
        if !seen.insert(name.to_ascii_lowercase()) {
            continue;
        }
        let selected = aliases
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
            .unwrap_or(&name);
        let found = providers.load(selected, cancel)
            .map_err(|e| format!("original source movie {name}: {e}"))?;
        let loaded = found.movie;
        source_bytes = source_bytes.checked_add(loaded.source_bytes.len()).ok_or("source movie graph byte overflow")?;
        if source_bytes > 128 * 1024 * 1024 {
            return Err("source movie graph exceeds memory budget".into());
        }
        let movie = loaded.inspect()?;
        for i in &movie.imports {
            if !i.movie.is_empty() {
                pending.push(bare(&i.movie)?);
            }
        }
        let (mut bytes, mut report, atlas_pins) =
            crate::source_assets::adapt(index, found.movie_provider, &found.supplements, &loaded.source_bytes, cancel)?;
        if let Some(original) = found.native_pin {
            report["explicit_movie_override"] = serde_json::json!({
                "requested": name,
                "installed_native": original,
                "selected_provider": loaded.pin,
            });
            pins.push(original);
        }
        if name == root && !host_global_imports.is_empty() {
            bytes = add_host_imports(&bytes, &host_global_imports)?;
            report["original_host_dependency_declarations"] = serde_json::json!({"host":"UIContainer","imports":host_global_imports.iter().map(|(_,_,name)|name).collect::<Vec<_>>(),"runtime_sha256":format!("{:x}",Sha256::digest(&bytes)),"host_timeline_executed":false,"source_abc_modified":false});
        }
        if selected != name {
            report["caller_explicit_alias"] =
                serde_json::json!({"requested":name,"selected":selected});
        }
        pins.push(loaded.pin.clone());
        pins.extend(atlas_pins);
        preparation.push(report);
        let mut resource = PreparedResource::new(bytes);
        resource.movie_provider = Some(loaded.pin);
        resources.insert(
            format!("{}.swf", name.to_ascii_lowercase()),
            resource.clone(),
        );
        resources.insert(format!("{}.gfx", name.to_ascii_lowercase()), resource);
    }
    let source_ui = crate::source_fonts::Ui::load(index, crate::Audit::new())?;
    if let Some(pin) = source_ui.config_pin.clone() {
        pins.push(pin);
    }
    let mut unique = BTreeMap::new();
    for pin in pins {
        let key = (pin.provider_path.clone(), pin.key, pin.ordinal);
        if let Some(old) = unique.insert(key, pin.clone()) {
            if old != pin {
                return Err("source UI dependency changed during preparation".into());
            }
        }
    }
    let pins = unique.into_values().collect::<Vec<_>>();
    providers.finish(&pins, cancel)?;
    if let Some(expected) = expected_pins {
        verify_pin_set(expected, &pins)?;
    }
    if !pins
        .iter()
        .any(|p| Some(p) == source_ui.source_pin.as_ref())
    {
        return Err("source font provider changed during preparation".into());
    }
    let result = PreparedUiBundle {
        root: format!("{}.gfx", root.to_ascii_lowercase()),
        resources,
        source_pins: pins,
        device_fonts: source_ui.fonts,
        preparation,
    };
    result.validate()?;
    Ok(result)
}
#[cfg(test)]
mod tests {
    use super::*;
    use external_cas_assets::ResourceKey;

    #[test]
    #[ignore = "requires approved installed UI and private paired GIFx/DDS provider selections"]
    fn paired_cas_movies_prepare_visible_pinned_atlas_bitmaps() {
        use std::io::Read;
        use external_cas_fidelity::{dds, installed::{DDS_TYPE, verify_resource_pin}};

        let setting = |name| std::env::var_os(name).unwrap_or_else(|| panic!("{name} required"));
        let base = PackageIndex::open(setting("EXTERNAL_CAS_GFX_BASE_UI")).unwrap();
        let path = setting("EXTERNAL_CAS_GFX_PAIRED_ATLAS_PINS");
        let pins: Vec<SourcePin> = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let atlas_pins: Vec<_> = pins.iter().filter(|pin| pin.key.type_id == DDS_TYPE).collect();
        let [selected_atlas] = atlas_pins.as_slice() else { panic!("expected just the required atlas") };
        let atlas_provider = PackageIndex::open(&selected_atlas.provider_path).unwrap();
        let atlas_entry = atlas_provider.matching(selected_atlas.key)
            .find(|entry| entry.ordinal == selected_atlas.ordinal).unwrap();
        let atlas_bytes = atlas_provider.read_resource(
            atlas_entry, external_cas_assets::ReadLimits { max_resource_bytes: 4 * 1024 * 1024 },
        ).unwrap();
        assert_eq!(dds::header(&atlas_bytes).unwrap().dimensions, [192, 128]);
        let cancel = AtomicBool::new(false);
        verify_resource_pin(&atlas_provider, selected_atlas, &cancel).unwrap();
        let aliases = locale_aliases("en_us").unwrap();
        let bundle = prepare_movie_bundle_with_overrides(
            &base, "UIContainer", true, &aliases, &pins, None, &cancel,
        ).unwrap();
        assert_eq!(bundle.root, "uicontainer.gfx");
        let mut visible = 0;
        for name in ["cascustomizer", "caslibrary"] {
            let resource = &bundle.resources[&format!("{name}.gfx")];
            let provider = resource.movie_provider.as_ref().unwrap();
            assert!(pins.iter().any(|pin| pin.key == provider.key && pin.payload_sha256 == provider.payload_sha256));
            let report = bundle.preparation.iter().find(|report| {
                report["explicit_movie_override"]["requested"].as_str().is_some_and(|s| s.eq_ignore_ascii_case(name))
            }).unwrap();
            let atlas_chars: BTreeSet<_> = report["source_bitmaps"].as_array().unwrap().iter()
                .filter(|bitmap| bitmap["atlas_pin"]["payload_sha256"] == selected_atlas.payload_sha256)
                .map(|bitmap| bitmap["character_id"].as_u64().unwrap() as u16)
                .collect();
            let movie = GfxMovie::inspect(&resource.runtime_bytes).unwrap();
            for tag in movie.tags.iter().filter(|tag| tag.code == 36) {
                let payload = movie.payload(tag);
                let id = u16::from_le_bytes(payload[..2].try_into().unwrap());
                if !atlas_chars.contains(&id) { continue; }
                let mut pixels = Vec::new();
                flate2::read::ZlibDecoder::new(&payload[7..]).read_to_end(&mut pixels).unwrap();
                if pixels.chunks_exact(4).any(|pixel| pixel[0] != 0 && pixel[1..].iter().any(|channel| *channel != 0)) {
                    visible += 1;
                }
            }
        }
        assert!(visible > 0, "supplemental atlas produced no visible pixel asset");
        assert!(bundle.source_pins.iter().any(|pin| pin.key == selected_atlas.key
            && pin.payload_sha256 == selected_atlas.payload_sha256 && pin.ordinal == selected_atlas.ordinal));
        println!("Prepared {} resources with {visible} nonblank supplemental bitmap definitions", bundle.resources.len());

        let without_atlas = pins.iter().filter(|pin| pin.key.type_id != DDS_TYPE).cloned().collect::<Vec<_>>();
        let missing = prepare_movie_bundle_with_overrides(
            &base, "UIContainer", true, &aliases, &without_atlas, None, &cancel,
        ).err().unwrap();
        assert!(missing.contains("casuiexpansion.dds"));
        let mut extra = pins.clone();
        let mut small = (**selected_atlas).clone();
        small.key.group_id = 0x00064dc9;
        small.ordinal = atlas_provider.matching(small.key).next().unwrap().ordinal;
        small.payload_sha256 = "7bff35c2110de591d8b37252ff1e6a3c3b808806805f336b656e347f98a2c089".into();
        extra.push(small);
        assert!(prepare_movie_bundle_with_overrides(
            &base, "UIContainer", true, &aliases, &extra, None, &cancel,
        ).err().unwrap().contains("is unused"));
    }

    #[test]
    #[ignore = "requires caller-provided installed UI and authorized private provider pin fixtures"]
    fn authentic_full_cas_bundle_prepares_exact_provider_scenarios() {
        let setting = |name| std::env::var_os(name).unwrap_or_else(|| panic!("{name} required"));
        let base = PackageIndex::open(setting("EXTERNAL_CAS_GFX_BASE_UI")).unwrap();
        let read = |variable| -> Vec<SourcePin> {
            serde_json::from_slice(&std::fs::read(setting(variable)).unwrap()).unwrap()
        };
        let reviewed = read("EXTERNAL_CAS_GFX_REVIEWED_PINS");
        let alternate = read("EXTERNAL_CAS_GFX_TYJOKR_PINS");
        let cancel = AtomicBool::new(false);
        let aliases = locale_aliases("en_us").unwrap();
        let prepare = |overrides: &[SourcePin], expected: Option<&[SourcePin]>| {
            prepare_movie_bundle_with_overrides(
                &base, "UIContainer", true, &aliases, overrides, expected, &cancel,
            )
        };
        let original = prepare(&[], None).expect("installed full CAS graph");
        let movie_hashes = |bundle: &PreparedUiBundle| {
            ["cascustomizer.gfx", "caslibrary.gfx", "classlibrarygamedata.gfx"]
                .map(|name| bundle.resources[name].runtime_sha256.clone())
        };
        let mut rows = Vec::new();
        for (scope, selected) in [("reviewed", &reviewed), ("tyjokr", &alternate)] {
            let bundle = prepare(selected, None).unwrap_or_else(|error| panic!("{scope}: {error}"));
            assert_eq!(bundle.root, original.root);
            assert_eq!(bundle.resources["widgetlist.xml"].runtime_sha256,
                       original.resources["widgetlist.xml"].runtime_sha256);
            assert!(movie_hashes(&bundle).into_iter().zip(movie_hashes(&original)).all(|(a,b)| a != b));
            let selected_paths = selected.iter().map(|pin| pin.provider_path.canonicalize().unwrap())
                .collect::<BTreeSet<_>>();
            for requested in selected {
                let wanted = requested.provider_path.canonicalize().unwrap();
                assert!(bundle.source_pins.iter().any(|pin| {
                    pin.key == requested.key && pin.payload_sha256 == requested.payload_sha256
                        && pin.provider_path == wanted
                }));
                assert!(bundle.source_pins.iter().any(|pin| pin.key == requested.key && pin.provider_path == base.path));
            }
            let texture = ResourceKey::new(0x00b2d882, 0x00064dca, 0xacde850b92ae69f5);
            let extra_atlas = bundle.source_pins.iter().find(|pin| pin.key == texture);
            assert_eq!(extra_atlas.is_some(), scope == "reviewed");
            if let Some(atlas) = extra_atlas {
                assert!(selected_paths.contains(&atlas.provider_path));
                let editor_owner = selected.iter().find(|pin| pin.key == external_cas_fidelity::installed::movie_key("CASCustomizer")).unwrap();
                assert_eq!(atlas.provider_path, editor_owner.provider_path.canonicalize().unwrap());
            }
            let reopened = prepare(selected, Some(&bundle.source_pins)).expect("exact pinned bundle reopen");
            assert_eq!(movie_hashes(&reopened), movie_hashes(&bundle));
            rows.push(serde_json::json!({
                "scope": scope, "resources": bundle.resources.len(), "pins": bundle.source_pins.len(),
                "selected_movies": selected.iter().map(|pin| pin.key.to_string()).collect::<Vec<_>>(),
                "runtime_movie_sha256": movie_hashes(&bundle), "movie_owned_atlas": extra_atlas.map(|pin| pin.key.to_string()),
                "exact_reopen": true,
            }));
        }
        let duplicate = [reviewed[0].clone(), alternate[0].clone()];
        assert!(MovieProviders::new(&base, &duplicate, &cancel).err().unwrap().contains("same full GFX key"));
        let mut stale = reviewed[0].clone();
        stale.payload_sha256 = "00".repeat(32);
        let mut providers = MovieProviders::new(&base, &[stale], &cancel).unwrap();
        assert!(providers.load("CASCustomizer", &cancel).err().unwrap().contains("source changed"));
        let mut changed_ordinal = reviewed[0].clone();
        changed_ordinal.ordinal += 1;
        let mut providers = MovieProviders::new(&base, &[changed_ordinal], &cancel).unwrap();
        assert!(providers.load("CASCustomizer", &cancel).is_err());
        let unused = MovieProviders::new(&base, &reviewed, &cancel).unwrap();
        assert!(unused.finish(&[], &cancel).unwrap_err().contains("outside the requested movie dependency graph"));
        println!("{}", serde_json::json!({
            "baseline_resources": original.resources.len(), "baseline_source_pins": original.source_pins.len(),
            "scenarios": rows, "rejects_duplicate_selection_and_stale_selectors": true,
            "runtime_execution": false, "combined_mod_behavior_qualified": false,
        }));
    }

    #[test]
    fn original_host_import_declarations_preserve_every_abc_and_existing_import() {
        let raw = include_bytes!("../tests/fixtures/native-function-slot.swf");
        let before = GfxMovie::inspect(raw).unwrap();
        let mut payload = b"SourceGlobalLibrary.swf\0".to_vec();
        payload.extend_from_slice(&[1, 0, 0, 0]);
        let imports = vec![(71, payload.clone(), "SourceGlobalLibrary.swf".into())];
        let adapted = add_host_imports(raw, &imports).unwrap();
        let after = GfxMovie::inspect(&adapted).unwrap();
        assert_eq!(after.imports.len(), before.imports.len() + 1);
        assert_eq!(after.imports[0].movie, "SourceGlobalLibrary.swf");
        assert_eq!(
            after
                .tags
                .iter()
                .filter(|t| matches!(t.code, 72 | 82))
                .map(|t| after.payload(t))
                .collect::<Vec<_>>(),
            before
                .tags
                .iter()
                .filter(|t| matches!(t.code, 72 | 82))
                .map(|t| before.payload(t))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            add_host_imports(&adapted, &imports).unwrap(),
            adapted,
            "already present dependency must not duplicate"
        );
        assert_eq!(
            after.tags.first().unwrap().code,
            69,
            "FileAttributes stays first"
        );
        let _ = payload;
    }
    #[test]
    fn prepared_hash_and_virtual_name_must_match_exact_memory() {
        let mut b = PreparedUiBundle {
            root: "root.swf".into(),
            resources: BTreeMap::from([("root.swf".into(), PreparedResource::new(vec![1, 2, 3]))]),
            source_pins: vec![],
            device_fonts: vec![],
            preparation: vec![],
        };
        assert!(b.validate().is_ok());
        b.resources.get_mut("root.swf").unwrap().runtime_bytes = Arc::from([1, 2, 4]);
        assert!(b.validate().is_err());
        b.resources = BTreeMap::from([("../root.swf".into(), PreparedResource::new(vec![1]))]);
        b.root = "../root.swf".into();
        assert!(b.validate().is_err());
    }
}
