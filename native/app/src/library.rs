use crate::{
    storage::SavedRecovery, texture, viewport,
    wardrobe_evidence::{IndexedAppearanceEvidence, SourceSlot},
};
#[path = "search_groups.rs"]
mod search_groups;
use search_groups::group_search_rows;
pub(crate) use search_groups::GalleryGroup;
use external_cas_assets::{
    CasPart, Catalog, Geometry, PackageReader, ReadLimits, ResourceKey, scan::Provider,
};
use external_cas_catalog_cache::{CachedPackage, CachedPart, CachedUnsupported, CatalogCache};
#[path = "library_scan_cache.rs"]
mod scan_cache;
#[path = "library_background.rs"]
mod background;
pub use scan_cache::CacheScanStats;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::Sender,
    },
    time::Instant,
};

pub struct Item {
    pub name: String,
    pub key: ResourceKey,
    pub source: Provider,
    pub source_label: String,
    pub body_type: u32,
    pub age: u8,
    pub gender: u8,
    pub meshes: Vec<ResourceKey>,
    pub diffuse: Option<ResourceKey>,
    pub colors: Vec<u32>,
    pub search: String,
    pub payload_sha256: [u8; 32],
    pub design: usize,
    pub swatch_order: u16,
    pub color_sliders: Option<external_cas_assets::casp::CaspColorSliders>,
}
#[derive(PartialEq, Eq, Hash)]
struct DesignKey {
    package: usize,
    outfit: u32,
    body: u32,
    age: u8,
    gender: u8,
    species: Option<u32>,
    texture_space: u8,
    meshes: Vec<ResourceKey>,
    unique: Option<usize>,
}
pub struct Library {
    pub catalog: Arc<Catalog>,
    pub items: Arc<Vec<Item>>,
    pub unsupported: Vec<String>,
    pub elapsed: std::time::Duration,
    pub poses: Vec<(Provider, ResourceKey, String)>,
    pub cache_hits: usize,
    pub cache_misses: usize,
    pub cache_issues: Vec<String>,
    pub cache_path: Option<PathBuf>,
    pub cache_scope: Option<String>,
    pub cache_stats: CacheScanStats,
    pub thumbnails: external_cas_assets::thumbnail::ThumbnailDesignIndex,
    package_lookup: HashMap<PathBuf, usize>,
    item_lookup: HashMap<(usize, usize), usize>,
}
impl Library {
    pub(crate) fn find_item(&self,provider:Provider,key:ResourceKey,payload_sha256:[u8;32])->Option<usize> {
        let index=*self.item_lookup.get(&(provider.package_index,provider.entry_index))?;
        let item=self.items.get(index)?;
        (item.source==provider && item.key==key && item.payload_sha256==payload_sha256).then_some(index)
    }
}
pub enum Event {
    /// Resource discovery is available; this is not complete browse metadata.
    BrowseSource {
        generation: u64,
        catalog: Arc<Catalog>,
    },
    Progress {
        generation: u64,
        message: String,
    },
    Library {
        generation: u64,
        result: Result<Arc<Library>, String>,
    },
    Search {
        generation: u64,
        rows: Vec<usize>,
        elapsed: std::time::Duration,
        cache_used: bool,
        groups: Vec<GalleryGroup>,
    },
    Preview {
        generation: u64,
        result: Result<PreparedPreview, String>,
    },
    Tray {
        generation: u64,
        result: Result<external_cas_tray::TrayLibrary, String>,
    },
    Export {
        generation: u64,
        result: Result<external_cas_tray::NativeExportReceipt, String>,
    },
    Project {
        generation: u64,
        recovery: bool,
        result: Result<PreparedProject, String>,
    },
    Rig {
        generation: u64,
        result: Result<external_cas_animation::Rig, String>,
    },
    Clip {
        generation: u64,
        result: Result<external_cas_animation::Clip, String>,
    },
    Draft {
        generation: u64,
        scan_generation: u64,
        selection_generation: u64,
        base_revision: u64,
        result: Result<(external_cas_tray::ProjectDraft, Option<SavedRecovery>, ColorCache), String>,
    },
}
pub struct PreparedProject {
    pub project: external_cas_tray::TrayProject,
    pub draft: Option<external_cas_tray::ProjectDraft>,
    pub draft_error: Option<String>,
    pub colors: ColorCache,
}
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct SlotColorKey {
    pub sim_id: u64,
    pub form: Option<usize>,
    pub outfit_index: usize,
    pub outfit_id: u64,
    pub part_index: usize,
}
#[derive(Default)]
pub struct ColorCache {
    pub values: HashMap<SlotColorKey, Option<u64>>,
    pub issue: Option<String>,
}
pub fn draft_color_cache(draft: &external_cas_tray::ProjectDraft) -> ColorCache {
    let result = (|| {
        let mut values = HashMap::new();
        for sim in draft.appearance().map_err(|e| e.to_string())? {
            for form in std::iter::once(&sim.base).chain(sim.occult_forms.iter()) {
                for outfit in &form.outfits {
                    for part in &outfit.parts {
                        values.insert(
                            SlotColorKey {
                                sim_id: sim.sim_id,
                                form: form.occult_form_index,
                                outfit_index: outfit.outfit_index,
                                outfit_id: outfit.outfit_id,
                                part_index: part.part_index,
                            },
                            part.color_shift,
                        );
                    }
                }
            }
        }
        Ok::<_, String>(values)
    })();
    match result {
        Ok(values) => ColorCache {
            values,
            issue: None,
        },
        Err(issue) => ColorCache {
            values: HashMap::new(),
            issue: Some(issue),
        },
    }
}
pub fn project_ready(
    project: Result<external_cas_tray::TrayProject, external_cas_tray::TrayError>,
) -> Result<PreparedProject, String> {
    prepare_project(project.map_err(|e| e.to_string()))
}

pub(crate) fn prepare_project(
    project: Result<external_cas_tray::TrayProject, String>,
) -> Result<PreparedProject, String> {
    let project = project?;
    let (draft, draft_error) = match external_cas_tray::ProjectDraft::from_project(&project) {
        Ok(draft) => (Some(draft), None),
        Err(error) => (None, Some(error.to_string())),
    };
    Ok(PreparedProject {
        colors: draft.as_ref().map(draft_color_cache).unwrap_or_default(),
        project,
        draft,
        draft_error,
    })
}
pub struct PreparedPreview {
    pub fully_transparent: bool,
    pub parts: Vec<viewport::MeshPart>,
    pub warnings: Vec<String>,
    pub vertices: usize,
    pub triangles: usize,
    pub elapsed: std::time::Duration,
    pub geometries: Vec<Geometry>,
    pub source_pins: Vec<SourcePin>,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SourcePin {
    pub key: String,
    pub provider_path: PathBuf,
    pub ordinal: u32,
    pub index_sha256: String,
    pub payload_sha256: String,
}
/// A saved source passing preflight does not prove it was the source used to
/// build the new preview. Match the app's receipt order (CASP, diffuse, meshes)
/// and all original provider/entry/content observations before publishing it.
fn verify_prepared_source_pins(expected: &[SourcePin], observed: &[SourcePin]) -> Result<(), String> {
    if expected.is_empty()
        || expected.len() != observed.len()
        || !expected.iter().zip(observed).all(|(expected, observed)| {
            expected.key == observed.key
                && crate::same_provider_path(&expected.provider_path, &observed.provider_path)
                && expected.ordinal == observed.ordinal
                && expected.index_sha256 == observed.index_sha256
                && expected.payload_sha256 == observed.payload_sha256
        })
    {
        return Err(
            "Prepared appearance sources differ from the saved receipt; reselect explicitly to inspect current content."
                .into(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod restore_source_receipt_tests {
    use super::*;

    fn pin(path: &str) -> SourcePin {
        SourcePin {
            key: "synthetic key".into(),
            provider_path: PathBuf::from(path),
            ordinal: 1,
            index_sha256: "synthetic index".into(),
            payload_sha256: "synthetic payload".into(),
        }
    }

    #[test]
    fn source_pin_grouping_keeps_provider_order_and_duplicate_receipts() {
        let a = pin("second.package");
        let b = pin("first.package");
        let mut a2 = a.clone();
        a2.ordinal = 7;
        let pins = [a.clone(), b, a2, a];
        let cancel = AtomicBool::new(false);
        let grouped = group_source_pins(&pins, &cancel).unwrap();
        assert_eq!(grouped.iter().map(|(path, _)| *path).collect::<Vec<_>>(),
                   vec![pins[0].provider_path.as_path(), pins[1].provider_path.as_path()]);
        assert_eq!(grouped[0].1.iter().map(|pin| pin.ordinal).collect::<Vec<_>>(), vec![1, 7, 1]);
        assert_eq!(grouped[1].1.len(), 1);
        cancel.store(true, Ordering::Relaxed);
        assert!(group_source_pins(&pins, &cancel).is_err());
    }

    fn synthetic_package(payload: &[u8; 4]) -> Vec<u8> {
        let mut bytes = vec![0; 96];
        bytes[..4].copy_from_slice(b"DBPF");
        for (at, value) in [(4, 2u32), (8, 1), (36, 1), (44, 32), (64, 100)] {
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes.extend_from_slice(payload);
        for value in [0u32, 0x034a_eecb, 0, 0, 7, 96, 4, 4] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn source_pin_validation_checks_each_provider_and_repeated_receipt_against_disk() {
        use std::fs;
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("eca-receipt-{}-{nonce}", std::process::id()));
        fs::create_dir(&root).unwrap();
        struct RemoveFixture(PathBuf);
        impl Drop for RemoveFixture {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = RemoveFixture(root.clone());
        let make_pin = |folder: &str, payload: &[u8; 4]| {
            fs::create_dir(root.join(folder)).unwrap();
            let path = root.join(folder).join("same-name.package");
            fs::write(&path, synthetic_package(payload)).unwrap();
            let index = external_cas_assets::PackageIndex::open(&path).unwrap();
            SourcePin {
                key: ResourceKey::new(0x034a_eecb, 0, 7).to_string(),
                provider_path: path,
                ordinal: 0,
                index_sha256: hex(&index.index_sha256),
                payload_sha256: hex(&Sha256::digest(payload)),
            }
        };
        let a = make_pin("a", b"aaaa");
        let b = make_pin("b", b"bbbb");
        let cancel = AtomicBool::new(false);
        let pins = [a.clone(), b.clone(), a.clone()];
        assert!(verify_source_pins(&pins, &cancel).is_ok());

        let mut stale = pins.clone();
        stale[2].payload_sha256 = b.payload_sha256.clone();
        let err = verify_source_pins(&stale, &cancel).unwrap_err();
        assert!(err.contains("Source content changed"));

        fs::write(&b.provider_path, synthetic_package(b"zzzz")).unwrap();
        let changed = external_cas_assets::PackageIndex::open(&b.provider_path).unwrap();
        assert_eq!(hex(&changed.index_sha256), b.index_sha256);
        let err = verify_source_pins(&pins, &cancel).unwrap_err();
        assert!(err.contains("Source content changed"));

        fs::write(&b.provider_path, synthetic_package(b"bbbb")).unwrap();
        assert!(verify_source_pins(&pins, &cancel).is_ok());
        cancel.store(true, Ordering::Relaxed);
        assert!(
            verify_source_pins(&pins, &cancel)
                .unwrap_err()
                .contains("cancelled")
        );
    }

    #[test]
    fn verified_restore_requires_the_exact_nonempty_ordered_receipt() {
        let casp = pin("appearance.package");
        let diffuse = pin("first-texture.package");
        let expected = [casp.clone(), diffuse.clone()];
        assert!(verify_prepared_source_pins(&expected, &expected).is_ok());
        assert!(verify_prepared_source_pins(&[], &[]).is_err());
        assert!(verify_prepared_source_pins(&expected, &[casp.clone()]).is_err());
        assert!(verify_prepared_source_pins(&expected, &[diffuse.clone(), casp.clone()]).is_err());
        // Even identical content from another package is not the saved provider.
        let other = pin("other-texture.package");
        assert!(verify_prepared_source_pins(&expected, &[casp.clone(), other]).is_err());
        let changes: [fn(&mut SourcePin); 4] = [
            |p| p.key.push('!'),
            |p| p.ordinal += 1,
            |p| p.index_sha256.push('!'),
            |p| p.payload_sha256.push('!'),
        ];
        for change in changes {
            let mut edited = diffuse.clone();
            change(&mut edited);
            assert!(verify_prepared_source_pins(&expected, &[casp.clone(), edited]).is_err());
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn group_source_pins<'a>(
    pins: &'a [SourcePin],
    cancel: &AtomicBool,
) -> Result<Vec<(&'a std::path::Path, Vec<&'a SourcePin>)>, String> {
    let mut lookup = HashMap::new();
    let mut groups: Vec<(&std::path::Path, Vec<&SourcePin>)> = Vec::new();
    for pin in pins {
        if cancel.load(Ordering::Relaxed) {
            return Err("Source validation cancelled".into());
        }
        let path = pin.provider_path.as_path();
        let next = groups.len();
        let slot = *lookup.entry(path).or_insert(next);
        if slot == next {
            groups.push((path, Vec::new()));
        }
        groups[slot].1.push(pin);
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("Source validation cancelled".into());
    }
    Ok(groups)
}

pub fn verify_source_pins(pins: &[SourcePin], cancel: &AtomicBool) -> Result<(), String> {
    let groups = group_source_pins(pins, cancel)?;
    // Verify each path in first-seen order and close its handle before opening
    // the next. No pin is deduplicated: individual slot receipts still count.
    for (path, pins) in groups {
        let package = external_cas_assets::PackageIndex::open_cancellable(path, cancel)
            .map_err(|e| e.to_string())?;
        verify_source_pin_group(&package, &pins, cancel)?;
    }
    Ok(())
}

/// Reuse each retained package index, but open a fresh validating reader.
/// Ambiguity is an error even if both providers have identical contents.
pub fn verify_source_pins_in_catalog(
    pins: &[SourcePin],
    catalog: &Catalog,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let groups = group_source_pins(pins, cancel)?;
    if groups.is_empty() {
        return Ok(());
    }
    let mut packages = HashMap::with_capacity(groups.len());
    for (path, _) in &groups {
        packages.insert(crate::provider_key(path), None);
    }
    for package in &catalog.packages {
        if cancel.load(Ordering::Relaxed) {
            return Err("Source validation cancelled".into());
        }
        if let Some(slot) = packages.get_mut(&crate::provider_key(&package.path)) {
            if slot.replace(package).is_some() {
                return Err(format!("Pinned source is ambiguous in the selected catalog: {}", package.path.display()));
            }
        }
    }
    for (path, group) in groups {
        let Some(Some(package)) = packages.get(&crate::provider_key(path)) else {
            return Err(format!("Pinned source is absent from the selected catalog: {}", path.display()));
        };
        verify_source_pin_group(package, &group, cancel)?;
    }
    Ok(())
}

fn verify_source_pin_group(
    package: &external_cas_assets::PackageIndex,
    pins: &[&SourcePin],
    cancel: &AtomicBool,
) -> Result<(), String> {
    let path = &package.path;
    let mut reader = package.reader_cancellable(cancel).map_err(|e| e.to_string())?;
    let index_sha256 = hex(&package.index_sha256);
    for pin in pins {
        if cancel.load(Ordering::Relaxed) {
            return Err("Source validation cancelled".into());
        }
        if index_sha256 != pin.index_sha256 {
            return Err(format!("Source index changed: {}", path.display()));
        }
        let entry = package
            .entries
            .get(pin.ordinal as usize)
            .filter(|e| e.key.to_string() == pin.key)
            .ok_or("Resource locator changed")?;
        let expected = pin.payload_sha256.as_bytes();
        if expected.len() != 64 || !expected.iter().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b)) {
            return Err(format!("Invalid source content fingerprint: {}", pin.key));
        }
        let mut digest = [0; 32];
        for (byte, hex) in digest.iter_mut().zip(expected.chunks_exact(2)) {
            let digit = |v: u8| if v.is_ascii_digit() { v - b'0' } else { v - b'a' + 10 };
            *byte = (digit(hex[0]) << 4) | digit(hex[1]);
        }
        reader
            .read_pinned_resource(entry, digest, ReadLimits::default(), cancel)
            .map_err(|e| match e {
                external_cas_assets::Error::Changed => format!("Source content changed: {}", pin.key),
                _ => format!("Source validation failed for {}: {e}", pin.key),
            })?;
    }
    Ok(())
}
/// Bytes can remain unchanged while a new higher-priority package becomes the
/// effective provider. Reopening must preserve every previously observed pin;
/// newly qualified dependencies may add pins, but cannot replace existing ones.
pub fn verify_expected_source_resolution(expected: &[SourcePin], observed: &[SourcePin], cancel: &AtomicBool) -> Result<(), String> {
    let mut by_fingerprint = HashMap::<_, Vec<&SourcePin>>::new();
    for pin in observed {
        if cancel.load(Ordering::Relaxed) { return Err("Source validation cancelled".into()); }
        by_fingerprint.entry((pin.key.as_str(), pin.ordinal, pin.index_sha256.as_str(), pin.payload_sha256.as_str())).or_default().push(pin);
    }
    for pin in expected {
        if cancel.load(Ordering::Relaxed) { return Err("Source validation cancelled".into()); }
        if !by_fingerprint.get(&(pin.key.as_str(), pin.ordinal, pin.index_sha256.as_str(), pin.payload_sha256.as_str()))
            .is_some_and(|candidates| candidates.iter().any(|current| crate::same_provider_path(&current.provider_path, &pin.provider_path))) {
            return Err(format!("Saved Sim source resolution changed for {}; draft preserved. Select View full Sim explicitly to inspect current installed sources", pin.key));
        }
    }
    Ok(())
}
#[cfg(test)]
mod source_pin_tests {
    use super::*;

    fn own_package(payload: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0; 96]; bytes[..4].copy_from_slice(b"DBPF");
        bytes[4..8].copy_from_slice(&2u32.to_le_bytes()); bytes[8..12].copy_from_slice(&1u32.to_le_bytes());
        bytes[36..40].copy_from_slice(&1u32.to_le_bytes()); bytes.extend_from_slice(payload);
        let index_at = bytes.len() as u32;
        let mut index = Vec::new();
        for value in [0, 0x00b2d882, 0, 0, 7, 96, 0x80000000 | payload.len() as u32, payload.len() as u32] {
            index.extend_from_slice(&value.to_le_bytes());
        }
        index.extend_from_slice(&0u16.to_le_bytes()); index.extend_from_slice(&1u16.to_le_bytes());
        bytes[44..48].copy_from_slice(&(index.len() as u32).to_le_bytes());
        bytes[64..68].copy_from_slice(&index_at.to_le_bytes()); bytes.extend(index); bytes
    }
    fn chosen_pin(scope: &external_cas_scene::GameInstallScope, catalog: &Catalog) -> SourcePin {
        let key = ResourceKey::new(0x00b2d882, 0, 7);
        let policy = scope.prepare(catalog).unwrap();
        let chosen = policy.resolve_key(key).selected.unwrap();
        let (index, entry) = catalog.provider(chosen).unwrap();
        let raw = index.read_resource(entry, ReadLimits::default()).unwrap();
        SourcePin { key: key.to_string(), provider_path: index.path.clone(), ordinal: entry.ordinal,
            index_sha256: hex(&index.index_sha256), payload_sha256: hex(&Sha256::digest(&raw)) }
    }
    #[test]
    fn higher_priority_override_refuses_restored_resolution_without_changing_native_state() {
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("external-cas-source-resolution-{}-{unique}", std::process::id()));
        let client = root.join("Data/Client"); let simulation = root.join("Data/Simulation");
        std::fs::create_dir_all(&client).unwrap(); std::fs::create_dir_all(&simulation).unwrap();
        std::fs::write(client.join("Resource.cfg"), "Priority 100\nPackedFile Base.package\nPriority 200\nPackedFile Override.package\n").unwrap();
        std::fs::write(simulation.join("Resource.cfg"), "").unwrap();
        let base = own_package(b"unchanged original payload");
        std::fs::write(client.join("Base.package"), &base).unwrap();
        let native: external_cas_tray::NativeMessage = serde_json::from_value(serde_json::json!({
            "bytes": [0x08, 7], "sha256": external_cas_tray::sha256(&[0x08, 7]),
            "fields": [{"number": 1, "wire": 0, "encoded_range": {"start": 0, "end": 2}, "payload_range": {"start": 1, "end": 2}}]
        })).unwrap();
        let native_before = native.bytes.clone();
        let cancel = AtomicBool::new(false);
        let scope = external_cas_scene::GameInstallScope::discover(&root).unwrap();
        let catalog = Catalog::scan_roots(&scope.package_paths(), &cancel, |_| {}).unwrap();
        let expected = chosen_pin(&scope, &catalog);
        verify_expected_source_resolution(&[expected.clone()], &[expected.clone()], &cancel).unwrap();
        let mut ordinary_path = expected.clone(); ordinary_path.provider_path = client.join("Base.package");
        verify_source_pins_in_catalog(&[ordinary_path.clone()], &catalog, &cancel).unwrap();
        verify_expected_source_resolution(&[ordinary_path], &[expected.clone()], &cancel).unwrap();

        std::fs::write(client.join("Override.package"), own_package(b"new higher priority payload")).unwrap();
        verify_source_pins(&[expected.clone()], &cancel).expect("old bytes remain valid despite new winner");
        let scope = external_cas_scene::GameInstallScope::discover(&root).unwrap();
        let catalog = Catalog::scan_roots(&scope.package_paths(), &cancel, |_| {}).unwrap();
        let observed = chosen_pin(&scope, &catalog);
        assert!(!crate::same_provider_path(&expected.provider_path, &observed.provider_path));
        assert!(verify_expected_source_resolution(&[expected], &[observed], &cancel).unwrap_err().contains("draft preserved"));
        assert_eq!(std::fs::read(client.join("Base.package")).unwrap(), base);
        assert_eq!(native.bytes, native_before);
    }

    /// Explicit private fixture only: opens installed source packages read-only.
    #[test]
    #[ignore = "requires EXTERNAL_CAS_TEST_SOURCE_RECEIPT pointing to a real app receipt"]
    fn real_receipt_catalog_validation_preserves_rejection_gates() {
        let receipt_path = std::env::var_os("EXTERNAL_CAS_TEST_SOURCE_RECEIPT")
            .expect("select a private real-app receipt explicitly");
        let receipt: serde_json::Value = serde_json::from_slice(
            &std::fs::read(receipt_path).expect("read real-app receipt"),
        ).unwrap();
        let pins: Vec<SourcePin> = serde_json::from_value(
            receipt["native_character"]["source_pins"].clone(),
        ).unwrap();
        assert!(!pins.is_empty(), "fixture must contain production source pins");
        let cancel = AtomicBool::new(false);
        let mut catalog = Catalog::default();
        for pin in &pins {
            if !catalog.packages.iter().any(|p| p.path == pin.provider_path) {
                catalog.packages.push(external_cas_assets::PackageIndex::open(&pin.provider_path).unwrap());
            }
        }
        verify_source_pins(&pins, &cancel).expect("independent validation");
        verify_source_pins_in_catalog(&pins, &catalog, &cancel).expect("retained-index validation");

        for field in ["key", "ordinal", "index", "payload", "malformed-payload"] {
            let mut pin = pins[0].clone();
            match field {
                "key" => pin.key = "invalid-key".into(),
                "ordinal" => pin.ordinal = u32::MAX,
                "index" => pin.index_sha256 = "00".repeat(32),
                "payload" => pin.payload_sha256 = "00".repeat(32),
                "malformed-payload" => pin.payload_sha256 = "not-a-sha256".into(),
                _ => unreachable!(),
            }
            assert!(verify_source_pins_in_catalog(&[pin], &catalog, &cancel).is_err(), "must reject changed {field}");
        }
        assert!(verify_source_pins_in_catalog(&pins, &Catalog::default(), &cancel).is_err());
        assert!(verify_source_pins_in_catalog(&pins, &catalog, &AtomicBool::new(true)).is_err());
        catalog.packages.push(external_cas_assets::PackageIndex::open(&pins[0].provider_path).unwrap());
        assert!(verify_source_pins_in_catalog(&pins, &catalog, &cancel).is_err(), "must reject an ambiguous source scope");
    }
}
pub fn scan(
    roots: Vec<PathBuf>,
    generation: u64,
    cancel: Arc<AtomicBool>,
    cache_path: Option<PathBuf>,
    optional_index: bool,
    tx: Sender<Event>,
) {
    if cancel.load(Ordering::Relaxed) {
        return;
    }
    // A requested wardrobe is on the critical path. Windows background I/O
    // can make each synchronous SQLite commit take seconds on a busy drive.
    // Yield only when the user can already work on an independent Sim.
    let background = optional_index.then(background::BackgroundWork::begin).transpose();
    let start = Instant::now();
    let mut last = Instant::now();
    let mut publication_path=None;
    let result = (|| {
        let loaded=crate::source_catalog::load(&roots,cache_path.clone(),&cancel,|message|{let _=tx.send(Event::Progress{generation,message});})?;
        publication_path=loaded.publication_path;
        let catalog=Arc::new(loaded.catalog);
        if cancel.load(Ordering::Relaxed) {return Err("Discovery cancelled".into());}
        tx.send(Event::BrowseSource{generation,catalog:catalog.clone()}).map_err(|_|"Browse consumer closed".to_owned())?;
        let mut publisher = scan_cache::Publisher::new();
        publisher.stats.background_io_active = background.as_ref().is_ok_and(|guard| guard.as_ref().is_some_and(|g| g.active()));
        publisher.stats.resource_catalog_hit=loaded.cache_hit;
        publisher.stats.resource_catalog_load_timings_ms=catalog.progress.timings_ms.clone();
        publisher.stats.index_discovery_ms = start.elapsed().as_secs_f64() * 1000.;
        let mut items = Vec::new();
        let mut thumbnails = external_cas_assets::thumbnail::ThumbnailDesignIndex::new();
        let mut designs = HashMap::<DesignKey, usize>::new();
        let mut unsupported = Vec::new();
        let mut poses = Vec::new();
        let mut cache_issues = Vec::new();
        if let Err(error) = &background { cache_issues.push(error.clone()); }
        cache_issues.extend(loaded.cache_issue);
        if cancel.load(Ordering::Relaxed) { return Err("Discovery cancelled".into()); }
        let mut cache = cache_path.and_then(|path| match CatalogCache::open(path) {
                Ok(cache) => {
                    if let Ok(value)=std::env::var("EXTERNAL_CAS_CATALOG_CACHE_KIB") {
                        match value.parse::<u32>(){Ok(kib)=>match cache.set_page_cache_budget_kib(kib){Ok(())=>publisher.stats.page_cache_target_kib=Some(kib),Err(error)=>cache_issues.push(format!("Catalog page-cache configuration: {error}"))},Err(error)=>cache_issues.push(format!("Catalog page-cache configuration: {error}"))}
                    }
                    Some(cache)
                },
            Err(e) => {
                cache_issues.push(e.to_string());
                None
            }
        });
        let (mut cache_hits, mut cache_misses) = (0, 0);
        let mut metadata_fences=Vec::new();
        let mut fallback_pin_bytes=0usize;
        let pose_start=Instant::now();
        for (key,provider) in catalog.providers_of_type(external_cas_assets::dbpf::CLIP,&cancel).map_err(|error|error.to_string())? {
            if cancel.load(Ordering::Relaxed){return Err("Discovery cancelled".into());}
            let (package,entry)=catalog.provider(provider).ok_or("Pose locator is outside its authenticated source index")?;
            if entry.key!=key{return Err("Pose locator differs from its authenticated source index".into());}
            if !entry.deleted(){poses.push((provider,key,package.path.file_name().unwrap_or_default().to_string_lossy().into_owned()));}
        }
        publisher.stats.pose_discovery_ms=pose_start.elapsed().as_secs_f64()*1000.;
        for (package_index, package) in catalog.packages.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return Err("Discovery cancelled".into());
            }
            if package.entries.casp_count()==0 {publisher.stats.zero_casp_packages_skipped+=1;continue;}
            // Capture before cache use or actual CASP decoding. Never refresh
            // this original epoch after the parsed rows enter a queue.
            let source_epoch=match external_cas_catalog_cache::MetadataSourceEpoch::capture(package,&cancel) {
                Ok(epoch)=>epoch,
                Err(error)=>{if cancel.load(Ordering::Relaxed){return Err("Discovery cancelled".into());}publisher.stats.source_packages_failed+=1;unsupported.push(format!("{}: {error}",package.path.display()));continue;}
            };
            let load_started = Instant::now();
            let cached = match cache.as_ref().map(|c| c.load_package_profiled(package, &cancel)) {
                Some(Ok((cached,timing))) => {publisher.add_load(timing);cached},
                Some(Err(e)) => {
                    if cancel.load(Ordering::Relaxed) {
                        return Err("Discovery cancelled".into());
                    }
                    cache_issues.push(e.to_string());
                    None
                }
                None => None,
            };
            publisher.stats.cache_load_ms += load_started.elapsed().as_secs_f64() * 1000.;
            let metadata = if let Some(cached) = cached {
                cache_hits += 1;
                cached
            } else {
                cache_misses += 1;
                let decode_started = Instant::now();
                let mut metadata = CachedPackage::default();
                let mut reader = match package.reader_cancellable(&cancel) {
                    Ok(r) => r,
                    Err(e) => {
                        publisher.stats.source_packages_failed += 1;
                        unsupported.push(format!("{}: {e}", package.path.display()));
                        continue;
                    }
                };
                for (entry_index, entry) in package.entries.iter().enumerate() {
                    if cancel.load(Ordering::Relaxed) {
                        return Err("Discovery cancelled".into());
                    }
                    if entry.deleted() || entry.key.type_id != external_cas_assets::dbpf::CASP {
                        continue;
                    }
                    let result = reader
                        .read_resource_cancellable(entry, ReadLimits::default(), &cancel)
                        .and_then(|b| {
                            Ok((CasPart::parse(&b)?, <[u8; 32]>::from(Sha256::digest(&b))))
                        });
                    match result {
                        Ok((casp, payload_sha256)) => metadata.rows.push(CachedPart {
                            entry_index,
                            payload_sha256,
                            casp,
                        }),
                        Err(e) => metadata.unsupported.push(CachedUnsupported {
                            entry_index,
                            message: e.to_string(),
                        }),
                    }
                    if last.elapsed().as_millis() >= 100 {
                        let _ = tx.send(Event::Progress {
                            generation,
                            message: format!(
                                "Reading appearance · {} items · {} unsupported",
                                items.len() + metadata.rows.len(),
                                unsupported.len() + metadata.unsupported.len()
                            ),
                        });
                        last = Instant::now();
                    }
                }
                publisher.stats.metadata_decode_ms +=
                    decode_started.elapsed().as_secs_f64() * 1000.;
                source_epoch.validate_metadata(package,&metadata.rows,&metadata.unsupported,&cancel).map_err(|error|error.to_string())?;
                if let Some(cache) = &mut cache {
                    publisher.enqueue(
                        cache,
                        &catalog,
                        package_index,
                        &metadata,
                        &source_epoch,
                        &cancel,
                        generation,
                        &tx,
                        &mut last,
                        &mut cache_issues,
                    )?;
                }
                metadata
            };
            let fallback=if source_epoch.has_change_token(){None}else{
                let pins=metadata.rows.iter().map(|row|(row.entry_index,row.payload_sha256)).collect::<Vec<_>>();
                let statuses=metadata.unsupported.iter().map(|row|row.entry_index).collect::<Vec<_>>();
                fallback_pin_bytes=fallback_pin_bytes.saturating_add(pins.len().saturating_mul(std::mem::size_of::<(usize,[u8;32])>())).saturating_add(statuses.len().saturating_mul(std::mem::size_of::<usize>()));
                if fallback_pin_bytes>64*1024*1024{return Err("Source filesystem lacks change tokens and final metadata payload pins exceed64MiB; original sources preserved".into());}
                Some((pins,statuses))
            };
            metadata_fences.push((package_index,source_epoch,fallback));
            let assemble_started = Instant::now();
            for row in metadata.rows {
                append_cached_item(package,package_index,row,&mut items,&mut thumbnails,&mut designs)?;
            }
            for row in metadata.unsupported {
                unsupported.push(format!(
                    "{} · {}: {}",
                    package.path.display(),
                    package.entries[row.entry_index].key,
                    row.message
                ));
            }
            publisher.stats.item_assembly_ms += assemble_started.elapsed().as_secs_f64() * 1000.;
        }
        if let Some(cache) = &mut cache {
            publisher.flush(
                cache,
                &catalog,
                &cancel,
                generation,
                &tx,
                &mut last,
                &mut cache_issues,
            )?;
        }
        items.sort_by(|a, b| a.name.cmp(&b.name).then(a.key.cmp(&b.key)));
        let mut cache_scope = None;
        let scope_started = Instant::now();
        if catalog.issues.is_empty()
            && catalog.progress.skipped_links == 0
            && publisher.stats.publication_failures == 0
            && publisher.stats.source_packages_failed == 0
        {
            if let Some(cache) = &mut cache {
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|e| e.to_string())?
                    .as_nanos();
                let token = format!("native-{}-{generation}-{stamp}", std::process::id());
                let fingerprints = catalog
                    .packages
                    .iter()
                    .filter(|package|package.entries.casp_count()!=0)
                    .map(|p| p.fingerprint())
                    .collect::<Vec<_>>();
                match cache.bind_scope_with_progress(&token, &fingerprints, &cancel, |done| {
                    if last.elapsed().as_millis() >= 100 {
                        let _ = tx.send(Event::Progress {
                            generation,
                            message: format!("Qualifying indexed search · {done} sources"),
                        });
                        last = Instant::now();
                    }
                }) {
                    Ok(_) => cache_scope = Some(token),
                    Err(error) => {
                        if cancel.load(Ordering::Relaxed) {
                            return Err("Discovery cancelled".into());
                        }
                        cache_issues.push(error.to_string());
                    }
                }
            }
        } else {
            cache_issues.push("Indexed-search scope is unqualified because source discovery or complete cache publication failed".into());
        }
        publisher.stats.scope_bind_ms = scope_started.elapsed().as_secs_f64() * 1000.;
        let validate_start=Instant::now();
        for (package,epoch,fallback) in &metadata_fences {
            let source=&catalog.packages[*package];
            if let Some((pins,statuses))=fallback {epoch.validate_payload_pins(source,pins,statuses,&cancel).map_err(|error|error.to_string())?;}
            else{epoch.validate_source(source,&cancel).map_err(|error|error.to_string())?;}
        }
        catalog.validate_cached_sources(&cancel).map_err(|error|error.to_string())?;
        publisher.stats.final_source_validation_ms=validate_start.elapsed().as_secs_f64()*1000.;
        publisher.stats.resource_catalog_hydrated_packages=catalog.packages.iter().filter(|package|package.entries.is_hydrated()).count();
        publisher.stats.locator_publication_deferred=publication_path.is_some()&&catalog.issues.is_empty()&&catalog.progress.skipped_links==0;
        if let Some(path) = std::env::var_os("EXTERNAL_CAS_SCAN_PROFILE").map(PathBuf::from) {
            let written = (|| -> Result<(), String> {
                use std::io::Write;
                if !path.is_absolute() {
                    return Err("Scan profile path must be absolute".into());
                }
                let mut output = std::fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .open(&path)
                    .map_err(|e| e.to_string())?;
                let bytes =
                    serde_json::to_vec_pretty(&publisher.stats).map_err(|e| e.to_string())?;
                output.write_all(&bytes).map_err(|e| e.to_string())?;
                Ok(())
            })();
            if let Err(error) = written {
                cache_issues.push(format!("Scan profiling receipt: {error}"));
            }
        }
        let package_lookup = catalog
            .packages
            .iter()
            .enumerate()
            .map(|(i, p)| (p.path.clone(), i))
            .collect();
        let item_lookup = items
            .iter()
            .enumerate()
            .map(|(i, item)| ((item.source.package_index, item.source.entry_index), i))
            .collect();
        let cache_path = cache.as_ref().map(|cache| cache.path.clone());
        Ok(Arc::new(Library {
            catalog,
            items: Arc::new(items),
            unsupported,
            elapsed: start.elapsed(),
            poses,
            cache_hits,
            cache_misses,
            cache_issues,
            cache_path,
            cache_scope,
            cache_stats: publisher.stats,
            thumbnails,
            package_lookup,
            item_lookup,
        }))
    })();
    let publication=publication_path.and_then(|path|result.as_ref().ok().filter(|library|library.catalog.issues.is_empty()&&library.catalog.progress.skipped_links==0).map(|library|(path,library.clone())));
    if tx.send(Event::Library { generation, result }).is_ok() {
        if let Some((path,library))=publication {
            // The complete usable library is already published. This optional
            // durable setup never holds first browse/Sim publication hostage.
            let _=std::thread::Builder::new().name("browse-resource-cache".into()).spawn(move||{
                let _background = background::BackgroundWork::begin();
                if cancel.load(Ordering::Relaxed){return;}
                let outcome=(||->Result<bool,String>{
                    let mut cache=CatalogCache::open(path).map_err(|error|error.to_string())?;
                    cache.publish_resource_catalog_if_unqualified(&library.catalog,&roots,&cancel,|_|{}).map_err(|error|error.to_string())
                })();
                if let Err(error)=outcome {if !cancel.load(Ordering::Relaxed){let _=tx.send(Event::Progress{generation,message:format!("Browse resource cache setup deferred · {error}")});}}
            });
        }
    }
}
fn append_cached_item(package:&external_cas_assets::PackageIndex,package_index:usize,row:CachedPart,
    items:&mut Vec<Item>,thumbnails:&mut external_cas_assets::thumbnail::ThumbnailDesignIndex,designs:&mut HashMap<DesignKey,usize>)->Result<(),String> {
    let entry=package.entries.validated().map_err(|e|e.to_string())?.get(row.entry_index).ok_or("Appearance ordinal is outside its source index")?;
    if entry.key.type_id!=external_cas_assets::dbpf::CASP || entry.deleted(){return Err("Appearance item is not a live source CASP".into());}
    let casp=row.casp;
    let source_label=package.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let search=format!("{} {} {}",casp.name,source_label,entry.key).to_lowercase();
    let source=Provider{package_index,entry_index:row.entry_index};
    thumbnails.register(entry.key,source,row.payload_sha256,&casp).map_err(|e|e.to_string())?;
    let design_key=DesignKey{package:package_index,outfit:casp.outfit_id,body:casp.body_type,age:casp.age,gender:casp.gender,species:casp.species,texture_space:casp.texture_space,meshes:casp.lod0_meshes.clone(),unique:(casp.outfit_id==0||casp.lod0_meshes.is_empty()).then_some(row.entry_index)};
    let next=designs.len();let design=*designs.entry(design_key).or_insert(next);
    items.push(Item{name:casp.name,key:entry.key,source,source_label,body_type:casp.body_type,age:casp.age,gender:casp.gender,meshes:casp.lod0_meshes,diffuse:casp.diffuse,colors:casp.colors,search,payload_sha256:row.payload_sha256,design,swatch_order:casp.swatch_order,color_sliders:casp.color_sliders});
    Ok(())
}
/// Adapt only the worker-qualified visible page to the existing card, search,
/// thumbnail and selection machinery. No Library event or global-complete
/// state is emitted. The caller keeps its page coverage/cursor separately.
pub(crate) fn page_library(catalog:Arc<Catalog>,page:external_cas_catalog_cache::BrowsePage)->Result<Arc<Library>,String> {
    let start=Instant::now();
    if page.rows.len()>128 || catalog.authenticated_source_identity()!=Some(page.source_identity){return Err("Browse page belongs to an obsolete or foreign resource generation".into());}
    let mut items=Vec::with_capacity(page.rows.len());let mut thumbnails=external_cas_assets::thumbnail::ThumbnailDesignIndex::new();let mut designs=HashMap::new();let mut seen=std::collections::HashSet::new();let mut package_lookup=HashMap::new();
    for row in page.rows {
        if !seen.insert((row.provider.package_index,row.provider.entry_index)){return Err("Browse page contains duplicate source ordinals".into());}
        let package=catalog.packages.get(row.provider.package_index).ok_or("Browse page source package is outside the active catalog")?;
        let entry=package.entries.validated().map_err(|e|e.to_string())?.get(row.provider.entry_index).ok_or("Browse page ordinal is outside the source index")?;
        if package.path!=row.source_path || package.index_sha256!=row.index_sha256 || entry.key!=row.key || entry.deleted(){return Err("Browse page source path, index or full TGI changed".into());}
        if row.casp.compatibility.is_none() || row.casp.version>=44&&row.casp.color_sliders.is_none() || row.casp.version>=27&&row.casp.shared_uv_space.is_none() || row.casp.region_overrides.is_none(){return Err("Browse page compatibility metadata is unqualified".into());}
        package_lookup.insert(package.path.clone(),row.provider.package_index);
        append_cached_item(package,row.provider.package_index,CachedPart{entry_index:row.provider.entry_index,payload_sha256:row.payload_sha256,casp:row.casp},&mut items,&mut thumbnails,&mut designs)?;
    }
    // Preserve the producer's keyset order. Visible indices belong to this
    // Arc only; persistent selection uses source/provider/key/hash identity.
    let item_lookup=items.iter().enumerate().map(|(index,item)|((item.source.package_index,item.source.entry_index),index)).collect();
    let cache_hits=package_lookup.len();
    let cache_stats=CacheScanStats{resource_catalog_hit:true,resource_catalog_hydrated_packages:catalog.packages.iter().filter(|package|package.entries.is_hydrated()).count(),..Default::default()};
    Ok(Arc::new(Library{catalog,items:Arc::new(items),unsupported:Vec::new(),elapsed:start.elapsed(),poses:Vec::new(),cache_hits,cache_misses:0,cache_issues:Vec::new(),cache_path:None,cache_scope:None,cache_stats,thumbnails,package_lookup,item_lookup}))
}
#[cfg(all(test,windows))]
pub(crate) mod page_adapter_tests {
    use super::*;
    use external_cas_catalog_cache::{BrowsePage,BrowseQuery};
    fn casp(name:&str)->Vec<u8> {
        let mut raw=Vec::new();for value in [26u32,0,0]{raw.extend(value.to_le_bytes());}
        let name=name.encode_utf16().flat_map(u16::to_be_bytes).collect::<Vec<_>>();raw.push(name.len() as u8);raw.extend(name);
        raw.extend(1f32.to_le_bytes());raw.extend(2u16.to_le_bytes());raw.extend(1u32.to_le_bytes());raw.extend(0u32.to_le_bytes());raw.push(0);raw.extend(0u64.to_le_bytes());
        for value in [0u32,0,0,13,14]{raw.extend(value.to_le_bytes());}raw.push(0);raw.extend(5u32.to_le_bytes());raw.extend(0u32.to_le_bytes());raw.extend([255,32]);raw.extend(0u16.to_le_bytes());
        raw.extend([0,2]);raw.extend(0xff00aa00u32.to_le_bytes());raw.extend(0x80000000u32.to_le_bytes());raw.extend([0;4]);raw.extend(0i32.to_le_bytes());
        raw.extend([1,0]);raw.extend(0u32.to_le_bytes());raw.extend([0,1,1]);raw.extend([0;8]);
        let offset=raw.len() as u32-8;raw[4..8].copy_from_slice(&offset.to_le_bytes());raw.push(2);raw.extend([0;16]);raw.extend(11u64.to_le_bytes());raw.extend(22u32.to_le_bytes());raw.extend(external_cas_assets::dbpf::GEOM.to_le_bytes());
        CasPart::parse(&raw).expect("valid own source CASP");raw
    }
    fn fixture_count(count:usize)->(Arc<Catalog>,CatalogCache) {
        let root=PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.local/test-fixtures/page-library").join(format!("own-{}-{}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));std::fs::create_dir_all(&root).unwrap();
        let path=root.join("own.package");let mut raw=vec![0;96];raw[..4].copy_from_slice(b"DBPF");raw[4..8].copy_from_slice(&2u32.to_le_bytes());raw[8..12].copy_from_slice(&1u32.to_le_bytes());raw[36..40].copy_from_slice(&(count as u32).to_le_bytes());let mut index=0u32.to_le_bytes().to_vec();
        for ordinal in 0..count {let name=match ordinal {0=>"alpha".to_owned(),1=>"beta".to_owned(),_=>format!("item-{ordinal:04}")};let id=41+ordinal as u32;let payload=casp(&name);let offset=raw.len() as u32;raw.extend(&payload);for value in [external_cas_assets::dbpf::CASP,0x80000000,0,id,offset,0x80000000|payload.len() as u32,payload.len() as u32]{index.extend(value.to_le_bytes());}index.extend(0u16.to_le_bytes());index.extend(1u16.to_le_bytes());}
        let offset=raw.len() as u32;raw[64..68].copy_from_slice(&offset.to_le_bytes());raw[44..48].copy_from_slice(&(index.len() as u32).to_le_bytes());raw.extend(index);std::fs::write(&path,raw).unwrap();
        let cancel=AtomicBool::new(false);let roots=vec![path];let original=Catalog::scan_roots(&roots,&cancel,|_|{}).unwrap();let mut cache=CatalogCache::open(root.join("cache.sqlite3")).unwrap();cache.publish_resource_catalog(&original,&cancel,|_|{}).unwrap();
        let package=&original.packages[0];let epoch=external_cas_catalog_cache::MetadataSourceEpoch::capture(package,&cancel).unwrap();let mut reader=package.reader().unwrap();let rows=package.entries.iter().enumerate().map(|(entry_index,entry)|{let bytes=reader.read_resource(entry,ReadLimits::default()).unwrap();CachedPart{entry_index,payload_sha256:Sha256::digest(&bytes).into(),casp:CasPart::parse(&bytes).unwrap()}}).collect::<Vec<_>>();cache.store_package_bound_with_progress(package,&rows,&[],&epoch,&cancel,|_|{}).unwrap();
        let catalog=Arc::new(cache.try_load_resource_catalog(&roots,&cancel,|_|{}).unwrap().unwrap());(catalog,cache)
    }
    fn fixture()->(Arc<Catalog>,CatalogCache) {fixture_count(2)}
    /// Task-owned real parsed CASPs, available only to in-crate unit tests.
    pub(crate) fn fixture_for_worker(count:usize)->(PathBuf,Arc<Catalog>,PathBuf) {
        assert!((3..=260).contains(&count));let(catalog,cache)=fixture_count(count);let path=cache.path.clone();let root=path.parent().unwrap().to_path_buf();drop(cache);(root,catalog,path)
    }
    fn page(catalog:&Catalog,cache:&CatalogCache)->BrowsePage {let cancel=AtomicBool::new(false);cache.begin_browse(catalog,&cancel).unwrap().unwrap().page(cache,catalog,&BrowseQuery::default(),&cancel).unwrap()}
    #[test]
    fn visible_library_shares_source_arc_preserves_swatch_identity_and_source_pin_reads() {
        let(catalog,cache)=fixture();let page=page(&catalog,&cache);let expected=page.rows.iter().map(|row|(row.provider,row.key,row.payload_sha256)).collect::<Vec<_>>();let view=page_library(catalog.clone(),page).unwrap();
        assert!(Arc::ptr_eq(&catalog,&view.catalog));assert_eq!(view.items.len(),2);assert!(view.cache_scope.is_none());assert!(view.poses.is_empty());
        let selected=&view.items[0];assert_eq!(view.find_item(selected.source,selected.key,selected.payload_sha256),Some(0));let mut wrong=selected.key;wrong.group_id^=1;assert!(view.find_item(selected.source,wrong,selected.payload_sha256).is_none());let mut wrong=selected.payload_sha256;wrong[0]^=1;assert!(view.find_item(selected.source,selected.key,wrong).is_none());assert!(view.find_item(Provider{package_index:selected.source.package_index,entry_index:999},selected.key,selected.payload_sha256).is_none());
        for(item,(provider,key,hash))in view.items.iter().zip(expected){assert_eq!(item.source,provider);assert_eq!(item.key,key);assert_eq!(item.payload_sha256,hash);assert_eq!(item.colors,[0xff00aa00,0x80000000]);assert_eq!(item.meshes,[ResourceKey::new(external_cas_assets::dbpf::GEOM,22,11)]);assert!(item.color_sliders.is_none(),"v26 source has no slider block; no zero block is fabricated");}
        let cancel=AtomicBool::new(false);
        let groups=group_rows(&view,&[0,1],&cancel).unwrap();assert_eq!(groups.len(),1);assert_eq!(groups[0].items,[0,1]);
        let mut resources=Resources{library:&view,readers:HashMap::new(),cancel:&cancel,pins:vec![]};let raw=resources.read_provider(view.items[0].source).unwrap();assert_eq!(<[u8;32]>::from(Sha256::digest(&raw)),view.items[0].payload_sha256);assert_eq!(resources.pins[0].key,view.items[0].key.to_string());
        let(tx,rx)=std::sync::mpsc::channel();search(view.clone(),"BETA".into(),None,7,Arc::new(AtomicBool::new(false)),tx);match rx.recv().unwrap(){Event::Search{rows,cache_used,..}=>{assert_eq!(rows,[1]);assert!(!cache_used);},_=>panic!("expected subset search result")}
    }
    #[test]
    fn page_adapter_refuses_foreign_generation_paths_keys_indices_and_duplicate_ordinals() {
        let(catalog,cache)=fixture();
        for damage in 0..5 {let mut page=page(&catalog,&cache);match damage {0=>page.source_identity[0]^=1,1=>page.rows[0].source_path=PathBuf::from("foreign.package"),2=>page.rows[0].key.group_id^=1,3=>page.rows[0].index_sha256[0]^=1,_=>{let row=&page.rows[0];let duplicate=external_cas_catalog_cache::BrowseRow{provider:row.provider,key:row.key,source_path:row.source_path.clone(),index_sha256:row.index_sha256,payload_sha256:row.payload_sha256,casp:row.casp.clone()};page.rows.push(duplicate);}}assert!(page_library(catalog.clone(),page).is_err(),"reject damaged provenance {damage}");}
    }
}
pub fn search(
    library: Arc<Library>,
    query: String,
    body: Option<u32>,
    generation: u64,
    cancel: Arc<AtomicBool>,
    tx: Sender<Event>,
) {
    // Obsolete queued work must not open or create SQLite state.
    if cancel.load(Ordering::Relaxed) {
        return;
    }
    let start = Instant::now();
    let query = query.to_lowercase();
    let words: Vec<_> = query.split_whitespace().collect();
    if !words.is_empty() {
        if let (Some(path), Some(scope)) = (&library.cache_path, &library.cache_scope) {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let indexed = (|| -> Result<Vec<usize>, String> {
                let cache = CatalogCache::open(path).map_err(|e| e.to_string())?;
                let hits = cache
                    .search_scoped(scope, &query, body, 0, usize::MAX, &cancel)
                    .map_err(|e| e.to_string())?;
                let mut rows = Vec::with_capacity(hits.len());
                for hit in hits {
                    if cancel.load(Ordering::Relaxed) {
                        return Err("Search cancelled".into());
                    }
                    let package = library
                        .package_lookup
                        .get(&hit.package_path)
                        .ok_or("Search provider is outside the active library")?;
                    let index = *library
                        .item_lookup
                        .get(&(*package, hit.entry_index))
                        .ok_or("Search item is outside the active source epoch")?;
                    let item = &library.items[index];
                    if item.key != hit.key
                        || item.payload_sha256 != hit.payload_sha256
                        || item.name != hit.name
                        || item.body_type != hit.body_type
                    {
                        return Err("Cached search metadata changed from the active library".into());
                    }
                    if !words.iter().all(|word| item.search.contains(word)) {
                        return Err("Cached search semantics differ from the active library".into());
                    }
                    rows.push(index);
                }
                if cancel.load(Ordering::Relaxed) {
                    return Err("Search cancelled".into());
                }
                rows.sort_unstable();
                Ok(rows)
            })();
            if let Ok(rows) = indexed {
                if let Some(groups) = group_rows(&library, &rows, &cancel) {
                    let _ = tx.send(Event::Search {
                        generation,
                        rows,
                        elapsed: start.elapsed(),
                        cache_used: true,
                        groups,
                    });
                }
                return;
            }
        }
    }
    if cancel.load(Ordering::Relaxed) {
        return;
    }
    let mut rows = Vec::new();
    for (i, item) in library.items.iter().enumerate() {
        if i % 256 == 0 && cancel.load(Ordering::Relaxed) {
            return;
        }
        if body.is_none_or(|b| b == item.body_type) && words.iter().all(|w| item.search.contains(w))
        {
            rows.push(i);
        }
    }
    if let Some(groups) = group_rows(&library, &rows, &cancel) {
        let _ = tx.send(Event::Search {
            generation,
            rows,
            elapsed: start.elapsed(),
            cache_used: false,
            groups,
        });
    }
}
pub(crate) fn group_rows(library: &Library, rows: &[usize], cancel: &AtomicBool) -> Option<Vec<GalleryGroup>> {
    group_search_rows(
        rows,
        cancel,
        |index| library.items[index].design,
        |index| (library.items[index].swatch_order, library.items[index].key),
    )
}
struct Resources<'a> {
    library: &'a Library,
    readers: HashMap<usize, PackageReader<'a>>,
    cancel: &'a AtomicBool,
    pins: Vec<SourcePin>,
}
impl<'a> Resources<'a> {
    fn read_provider(&mut self, provider: Provider) -> Result<Vec<u8>, String> {
        let (package, entry) = self
            .library
            .catalog
            .provider(provider)
            .ok_or("Missing source provider")?;
        if !self.readers.contains_key(&provider.package_index) {
            self.readers.insert(
                provider.package_index,
                package
                    .reader_cancellable(self.cancel)
                    .map_err(|e| e.to_string())?,
            );
        }
        let raw = self
            .readers
            .get_mut(&provider.package_index)
            .unwrap()
            .read_resource_cancellable(entry, ReadLimits::default(), self.cancel)
            .map_err(|e| e.to_string())?;
        self.pins.push(SourcePin {
            key: entry.key.to_string(),
            provider_path: package.path.clone(),
            ordinal: entry.ordinal,
            index_sha256: hex(&package.index_sha256),
            payload_sha256: hex(&Sha256::digest(&raw)),
        });
        Ok(raw)
    }
    fn read(&mut self, key: ResourceKey) -> Result<Vec<u8>, String> {
        match self.library.catalog.providers(key).to_vec().as_slice() {
            [provider] => self.read_provider(*provider),
            [] => Err(format!("Missing dependency {key}")),
            providers => Err(format!(
                "Ambiguous dependency {key}: {} providers. Choose a source scope without this ambiguity.",
                providers.len()
            )),
        }
    }
}
pub fn prepare(
    library: Arc<Library>,
    index: usize,
    generation: u64,
    cancel: Arc<AtomicBool>,
    expected_pins: Option<Vec<SourcePin>>,
    tx: Sender<Event>,
) {
    let start = Instant::now();
    let result = (|| {
        let item = library.items.get(index).ok_or("Selection changed")?;
        let mut resources = Resources {
            library: &library,
            readers: HashMap::new(),
            cancel: &cancel,
            pins: Vec::new(),
        };
        if item.meshes.is_empty() {
            return Err("This item has no supported LOD 0 geometry reference".into());
        }
        // Re-read the selected CASP; a cached label cannot authorize stale content.
        let current_bytes = resources.read_provider(item.source)?;
        if <[u8; 32]>::from(Sha256::digest(&current_bytes)) != item.payload_sha256 {
            return Err("Selected CASP bytes changed; refresh the library".into());
        }
        let current = CasPart::parse(&current_bytes).map_err(|e| e.to_string())?;
        if current.lod0_meshes != item.meshes || current.diffuse != item.diffuse {
            return Err("Selected source changed; refresh the library".into());
        }
        let diffuse = item
            .diffuse
            .ok_or("Diffuse texture is missing; material cannot be rendered accurately")?;
        let (texture, alternative) = if !library.catalog.providers(diffuse).is_empty() {
            let raw = resources.read(diffuse)?;
            let image = texture::decode_diffuse(diffuse, &raw, &cancel).map_err(|error| {
                format!("Exact diffuse texture {diffuse} could not be decoded: {error}")
            })?;
            (image, None)
        } else {
            let candidates = library
                .catalog
                .texture_candidates(diffuse, true)
                .into_iter()
                .filter(|c| !c.providers.is_empty())
                .collect::<Vec<_>>();
            match candidates.as_slice() {
                [candidate] if candidate.providers.len() == 1 => {
                    let raw = resources.read_provider(candidate.providers[0])?;
                    let image =
                        texture::decode_diffuse(candidate.key, &raw, &cancel).map_err(|error| {
                            format!(
                                "Alternate diffuse texture {} could not be decoded: {error}",
                                candidate.key
                            )
                        })?;
                    (
                        image,
                        Some(format!(
                            "Diffuse resolved through the documented {} texture-family alternative with identical group and instance.",
                            candidate.kind
                        )),
                    )
                }
                [] => {
                    return Err(format!(
                        "Diffuse texture is unavailable in this source scope: {diffuse}"
                    ));
                }
                _ => {
                    return Err(format!(
                        "Diffuse has {} alternative providers; select an unambiguous source scope",
                        candidates.iter().map(|c| c.providers.len()).sum::<usize>()
                    ));
                }
            }
        };
        let mut warnings = texture.warnings;
        if let Some(warning) = alternative {
            warnings.push(warning);
        }
        warnings.push("Item preview uses original GEOM bind geometry and diffuse cutout material. Complete Sim, shader family, morphs and game appearance are not yet qualified.".into());
        let mut parts = Vec::new();
        let mut geometries = Vec::new();
        let shared_rgba: Arc<[u8]> = texture.rgba.into();
        let (mut vertices, mut triangles) = (0, 0);
        for key in &item.meshes {
            if cancel.load(Ordering::Relaxed) {
                return Err("Preview cancelled".into());
            }
            let geometry = Geometry::parse(&resources.read(*key)?).map_err(|e| e.to_string())?;
            vertices += geometry.vertices.len();
            triangles += geometry.indices.len() / 3;
            // A bind-geometry preview does not apply unresolved skin indices or alter
            // original weights. GPU identity projection stays separate from source data.
            parts.push(viewport::MeshPart {
                vertices: geometry
                    .vertices
                    .iter()
                    .map(|v| viewport::Vertex {
                        position: v.position,
                        normal: v.normal,
                        uv: v.uv,
                        joints: [0; 4],
                        weights: [1., 0., 0., 0.],
                        tangent: [0.; 3],
                    })
                    .collect(),
                indices: geometry.indices.clone(),
                rgba: shared_rgba.clone(),
                texture_size: [texture.width, texture.height],
                normal_map: None,
                ambient_map: None,
            });
            geometries.push(geometry);
        }
        if let Some(expected) = expected_pins.as_deref() {
            verify_prepared_source_pins(expected, &resources.pins)?;
        }
        Ok(PreparedPreview {
            fully_transparent: parts
                .iter()
                .all(|part| part.rgba.chunks_exact(4).all(|pixel| pixel[3] == 0)),
            parts,
            warnings,
            vertices,
            triangles,
            elapsed: start.elapsed(),
            geometries,
            source_pins: resources.pins,
        })
    })();
    let _ = tx.send(Event::Preview { generation, result });
}
pub fn load_pose(library: Arc<Library>, provider: Provider, generation: u64, tx: Sender<Event>) {
    let result = (|| {
        let (package, entry) = library
            .catalog
            .provider(provider)
            .ok_or("Pose source missing")?;
        let bytes = package
            .read_resource(entry, ReadLimits::default())
            .map_err(|e| e.to_string())?;
        external_cas_animation::Clip::parse(
            &bytes,
            external_cas_animation::FrameLayout::Conservative,
        )
        .map_err(|e| e.to_string())
    })();
    let _ = tx.send(Event::Clip { generation, result });
}
pub fn body_label(body: u32) -> String {
    SourceSlot::from_native_body_type(body).label()
}
impl Item {
    pub(crate) fn indexed_appearance_evidence(&self) -> IndexedAppearanceEvidence {
        IndexedAppearanceEvidence::from_casp_index(
            self.body_type,
            !self.meshes.is_empty(),
            self.diffuse.is_some(),
        )
    }
}
pub enum DraftChange {
    Apply {
        index: usize,
        slot: external_cas_tray::OutfitSlot,
    },
    ColorShift {
        slot: external_cas_tray::OutfitSlot,
        expected: Option<u64>,
        value: u64,
        materialize: bool,
    },
    Undo,
    Redo,
}
pub fn change_draft(
    mut draft: external_cas_tray::ProjectDraft,
    change: DraftChange,
    library: Option<Arc<Library>>,
    source_pins: Vec<SourcePin>,
    generation: u64,
    scan_generation: u64,
    selection_generation: u64,
    recovery_root: Option<PathBuf>,
    tx: Sender<Event>,
) {
    let base_revision = draft.revision();
    let result = (|| {
        match change {
            DraftChange::Apply { index, slot } => {
                if source_pins.is_empty() {
                    return Err("The visible preview has no verified source receipt".into());
                }
                verify_source_pins(&source_pins, &AtomicBool::new(false))?;
                let library = library.ok_or("No source library is loaded")?;
                let item = library
                    .items
                    .get(index)
                    .ok_or("Selected source is absent")?;
                let (package, entry) = library
                    .catalog
                    .provider(item.source)
                    .ok_or("Selected provider is absent")?;
                let mut reader = package.reader().map_err(|e| e.to_string())?;
                let raw = reader
                    .read_pinned_resource(
                        entry,
                        item.payload_sha256,
                        ReadLimits::default(),
                        &AtomicBool::new(false),
                    )
                    .map_err(|e| e.to_string())?;
                let current = CasPart::parse(&raw).map_err(|e| e.to_string())?;
                draft
                    .apply_slot(
                        base_revision,
                        &slot,
                        entry.key.instance_id,
                        current.body_type,
                    )
                    .map_err(|e| e.to_string())?;
            }
            DraftChange::ColorShift {
                slot,
                expected,
                value,
                materialize,
            } => {
                if source_pins.is_empty() {
                    return Err("The visible color preview has no verified source receipt".into());
                }
                verify_source_pins(&source_pins, &AtomicBool::new(false))?;
                draft
                    .apply_color_shift(
                        base_revision,
                        &slot,
                        expected,
                        value,
                        if materialize {
                            external_cas_tray::MissingColorShiftPolicy::MaterializeNeutralOthers
                        } else {
                            external_cas_tray::MissingColorShiftPolicy::RequireExisting
                        },
                    )
                    .map_err(|e| e.to_string())?;
            }
            DraftChange::Undo => draft.undo(base_revision).map_err(|e| e.to_string())?,
            DraftChange::Redo => draft.redo(base_revision).map_err(|e| e.to_string())?,
        }
        // Save-backed drafts have no Tray manifest. Their owning tab makes
        // a transactional native archive entry before the UI publishes them.
        let destination = if draft.save_source().is_some() {None}
            else{Some(crate::storage::save_draft_recovery(&draft, recovery_root.as_deref())?)};
        let colors = draft_color_cache(&draft);
        Ok((draft, destination, colors))
    })();
    let _ = tx.send(Event::Draft {
        generation,
        scan_generation,
        selection_generation,
        base_revision,
        result,
    });
}

#[cfg(test)]
mod wardrobe_search_worker_tests {
    use super::*;

    fn fixture() -> Arc<Library> {
        let items = [
            ("café linen", 5, 2, 3),
            ("café linen", 5, 2, 1),
            ("café wool", 5, 0, 0),
            ("café linen", 2, 1, 0),
            ("café linen", 5, 4, 1),
            ("café linen", 5, 2, 1),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (name, body_type, design, swatch_order))| Item {
            name: name.into(),
            key: ResourceKey::new(1, 0, index as u64 + 1),
            source: Provider {
                package_index: 0,
                entry_index: index,
            },
            source_label: "synthetic".into(),
            body_type,
            age: 0,
            gender: 0,
            meshes: Vec::new(),
            diffuse: None,
            colors: Vec::new(),
            search: name.into(),
            payload_sha256: [0; 32],
            design,
            swatch_order,
            color_sliders: None,
        })
        .collect();
        Arc::new(Library {
            catalog: Arc::new(Catalog::default()),
            items: Arc::new(items),
            unsupported: Vec::new(),
            elapsed: std::time::Duration::ZERO,
            poses: Vec::new(),
            cache_hits: 0,
            cache_misses: 0,
            cache_issues: Vec::new(),
            cache_path: None,
            cache_scope: None,
            cache_stats: CacheScanStats::default(),
            thumbnails: Default::default(),
            package_lookup: HashMap::new(),
            item_lookup: HashMap::new(),
        })
    }

    #[test]
    fn current_worker_publishes_all_filtered_rows_and_exact_group_order() {
        let (tx, rx) = std::sync::mpsc::channel();
        search(
            fixture(),
            " CAFÉ  linen ".into(),
            Some(5),
            42,
            Arc::new(AtomicBool::new(false)),
            tx,
        );
        let Event::Search {
            generation,
            rows,
            groups,
            cache_used,
            ..
        } = rx.try_recv().unwrap()
        else {
            panic!("search worker returned the wrong event");
        };
        assert_eq!(generation, 42);
        assert!(!cache_used);
        assert_eq!(rows, vec![0, 1, 4, 5]);
        assert_eq!(
            groups
                .into_iter()
                .map(|group| group.items)
                .collect::<Vec<_>>(),
            vec![vec![1, 5, 0], vec![4]]
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn a_pre_cancelled_search_never_opens_or_creates_its_cache_path() {
        use std::sync::atomic::AtomicU64;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let folder = std::env::temp_dir().join(format!(
            "external-cas-cancel-search-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&folder).unwrap();
        let probe = folder.join("metadata").join("cache.sqlite");
        let mut library = fixture();
        let candidate = Arc::get_mut(&mut library).unwrap();
        candidate.cache_path = Some(probe.clone());
        candidate.cache_scope = Some("expired".into());

        let (tx, rx) = std::sync::mpsc::channel();
        search(
            library,
            "café".into(),
            None,
            40,
            Arc::new(AtomicBool::new(true)),
            tx,
        );
        let touched = probe.parent().unwrap().exists();
        std::fs::remove_dir_all(folder).unwrap();
        assert!(!touched, "a cancelled search opened its cache");
        assert!(matches!(
            rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        ));
    }

    #[test]
    fn obsolete_worker_does_not_publish_an_empty_or_partial_success() {
        let (tx, rx) = std::sync::mpsc::channel();
        search(
            fixture(),
            "café".into(),
            None,
            41,
            Arc::new(AtomicBool::new(true)),
            tx,
        );
        assert!(matches!(
            rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        ));
    }
}
