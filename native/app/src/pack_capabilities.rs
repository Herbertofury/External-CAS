// SPDX-License-Identifier: GPL-3.0-or-later
//! External CAS's explicit authorized-installed-assets policy. These numeric
//! format identifiers never assert EA account ownership, native pack mounting,
//! or the game's three-bit availability/entitlement state. Resolve on a worker
//! from the same freshly validated source generation used by the editor.
use external_cas_assets::Catalog;
use external_cas_scene::GameInstallScope;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, Metadata},
    io::{Read, Seek, SeekFrom},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

pub const POLICY: &str = "external-cas-authorized-installed-assets-v1";
pub const MAPPING_VERSION: &str = "1.129.39.1030";
const TABLE_OFFSET: u64 = 0xF79DF0;
const TABLE_BYTES: usize = 4800;
const TABLE_SHA256: &str = "dcd43d3f875bcf99ff2e213e02647e9136d6591eeca0683c8d056ce5c0a404c2";
// The 1.130 table has 149 named rows followed by the native terminator.
// Their numeric IDs agree with every existing code. Embedded Pack metadata
// independently verifies BASE_GAME = 0 and 140 named rows. The strings are
// outside the table, so the current provider is pinned as well.
const PC_130: &str = "1.130.87.1020";
const PC_130_OFFSET: u64 = 0xF79FF0;
const PC_130_TABLE: &str = "d06dcc866c7dd517c6ab3eba7354a83c1b4b92b27d289759791333d7115c35d2";
const PC_130_LIBRARY: &str = "58f4b65ec85e48300b50d44f8fff0152af9352ba497c6e2b5909267a3548fdb5";

fn mapping_layout(version: Option<&str>) -> Result<(u64, &'static str, Option<u32>),String> {
    match version {
        Some(MAPPING_VERSION) => Ok((TABLE_OFFSET,TABLE_SHA256,Some(0x8964F0))),
        Some(PC_130) => Ok((PC_130_OFFSET,PC_130_TABLE,None)),
        _ => Err(format!("Pack-code mapping is unqualified for {version:?}")),
    }
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct MappingEvidence {
    pub game_version: String,
    pub source_path: PathBuf,
    pub table_offset: u64,
    pub table_bytes: usize,
    pub verified_table_sha256: String,
    /// Proven numeric-ID lookup, not an entitlement/availability getter.
    pub original_lookup_rva: Option<u32>,
    pub numeric_id_member_offset: u32,
}
#[derive(Clone, Debug, serde::Serialize)]
pub struct PackageEvidence {
    pub path: PathBuf,
    pub index_sha256: [u8; 32],
    pub file_size: u64,
    pub entries: usize,
    pub has_live_resource: bool,
}
#[derive(Clone, Debug, serde::Serialize)]
pub struct ConfigEvidence {
    pub path: PathBuf,
    pub sha256: String,
}
#[derive(Clone, Debug, serde::Serialize)]
pub struct PackEvidence {
    pub code: String,
    pub pack_id: i64,
    pub packages: Vec<PackageEvidence>,
    pub configs: Vec<ConfigEvidence>,
}
#[derive(Clone, Debug, serde::Serialize)]
pub struct Registry {
    pub policy: &'static str,
    pub authorized_asset_pack_ids: BTreeSet<i64>,
    pub evidence: Vec<PackEvidence>,
    pub mapping: Option<MappingEvidence>,
    pub indexed_scope_complete: bool,
    pub unindexed_paths: Vec<PathBuf>,
    pub ambiguous_index_paths: Vec<PathBuf>,
    pub unmapped_paths: Vec<PathBuf>,
    pub unscoped_catalog_packages: usize,
    pub issues: Vec<String>,
}
impl Default for Registry {
    fn default() -> Self {
        Self {
            policy: POLICY, authorized_asset_pack_ids: BTreeSet::new(),
            evidence: Vec::new(), mapping: None, indexed_scope_complete: false,
            unindexed_paths: Vec::new(), ambiguous_index_paths: Vec::new(),
            unmapped_paths: Vec::new(), unscoped_catalog_packages: 0, issues: Vec::new(),
        }
    }
}
fn check(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) { Err("Authorized asset-pack resolution cancelled".into()) } else { Ok(()) }
}
fn same_file(before: &Metadata, after: &Metadata) -> bool {
    before.len() == after.len() && before.modified().ok() == after.modified().ok()
        && before.created().ok() == after.created().ok()
}
fn verify_mapping(scope: &GameInstallScope, cancel: &AtomicBool) -> Result<MappingEvidence, String> {
    check(cancel)?;
    let version=scope.observed_game_version.as_deref();
    let (table_offset,expected,original_lookup_rva)=mapping_layout(version)?;
    let path = scope.root.join("Game/Bin/Simulation_x64.dll");
    let leaf = fs::symlink_metadata(&path).map_err(|e| format!("Pack mapping source: {e}"))?;
    #[cfg(windows)] {
        use std::os::windows::fs::MetadataExt;
        if leaf.file_attributes() & 0x400 != 0 { return Err("Pack mapping source is a reparse path".into()); }
    }
    if !leaf.is_file() || leaf.file_type().is_symlink() { return Err("Pack mapping source is not a plain file".into()); }
    let source_path = fs::canonicalize(&path).map_err(|e| e.to_string())?;
    if !source_path.starts_with(&scope.root) { return Err("Pack mapping source escapes selected install".into()); }
    let mut file = File::open(&source_path).map_err(|e| e.to_string())?;
    let before = file.metadata().map_err(|e| e.to_string())?;
    if !same_file(&leaf, &before) || before.len() < table_offset + TABLE_BYTES as u64 {
        return Err("Pack mapping source changed or its table extent differs".into());
    }
    if version==Some(PC_130) {
        if before.len()!=17_424_240 {
            return Err("Installed numeric pack-code provider size changed".into());
        }
        let mut digest=Sha256::new();
        let mut buf=vec![0u8;256*1024];
        let mut remaining=before.len() as usize;
        while remaining>0 {
            check(cancel)?;
            let count=remaining.min(buf.len());
            file.read_exact(&mut buf[..count]).map_err(|e|e.to_string())?;
            digest.update(&buf[..count]);
            remaining-=count;
        }
        if format!("{:x}",digest.finalize())!=PC_130_LIBRARY {
            return Err("Installed numeric pack-code provider changed".into());
        }
    }
    file.seek(SeekFrom::Start(table_offset)).map_err(|e| e.to_string())?;
    let mut table = [0u8; TABLE_BYTES];
    file.read_exact(&mut table).map_err(|e| e.to_string())?;
    check(cancel)?;
    let hash = format!("{:x}", Sha256::digest(table));
    if hash != expected || !same_file(&before, &file.metadata().map_err(|e| e.to_string())?)
        || !same_file(&before, &fs::symlink_metadata(&source_path).map_err(|e| e.to_string())?) {
        return Err("Installed numeric pack-code table changed; mapping requires qualification".into());
    }
    Ok(MappingEvidence {
        game_version: version.ok_or("The installed game version is missing")?.into(), source_path, table_offset,
        table_bytes: TABLE_BYTES, verified_table_sha256: hash,
        original_lookup_rva, numeric_id_member_offset: 0x10,
    })
}
fn pack_code(root: &Path, path: &Path) -> Option<String> {
    let parts = path.strip_prefix(root).ok()?.components().map(|p| match p {
        Component::Normal(s) => s.to_str(), _ => None,
    }).collect::<Option<Vec<_>>>()?;
    if parts.len() == 3 && parts[0].eq_ignore_ascii_case("Data")
        && ["Client", "Simulation"].iter().any(|p| parts[1].eq_ignore_ascii_case(p)) {
        return Some("BASE_GAME".into());
    }
    let code = match parts.as_slice() {
        [code, _file] => *code,
        [delta, code, _file] if delta.eq_ignore_ascii_case("Delta") => *code,
        _ => return None,
    };
    let code = code.to_ascii_uppercase();
    let b = code.as_bytes();
    if b.len() < 4 || !matches!(&b[..2], b"EP" | b"GP" | b"SP" | b"FP")
        || !b[2..].iter().all(u8::is_ascii_digit) { return None; }
    Some(code)
}

/// Snapshot-based policy resolution. The caller retains the normal fresh scope
/// and pinned-resource checks before use/publication. This performs no game
/// calls and reopens no packages; every eligible file already has a validated
/// PackageIndex in the selected Catalog. Unknown or incomplete inputs gate the
/// policy rather than manufacturing an all-packs or observed-empty result.
pub fn resolve(scope: &GameInstallScope, catalog: &Catalog, cancel: &AtomicBool) -> Registry {
    let mapping = match verify_mapping(scope, cancel) {
        Ok(mapping) => mapping,
        Err(issue) => return Registry { issues: vec![issue], ..Registry::default() },
    };
    resolve_indexed(scope, catalog, cancel, mapping)
}
fn resolve_indexed(scope: &GameInstallScope, catalog: &Catalog, cancel: &AtomicBool, mapping: MappingEvidence) -> Registry {
    let mut result = Registry { mapping: Some(mapping), ..Registry::default() };
    let mut indexes = BTreeMap::<&Path, Option<usize>>::new();
    for (i, package) in catalog.packages.iter().enumerate() {
        if i % 256 == 0 { if let Err(issue) = check(cancel) { result.issues.push(issue); return result; } }
        indexes.entry(package.path.as_path()).and_modify(|entry| *entry = None).or_insert(Some(i));
    }
    let configs = scope.configs.iter().map(|c| (c.path.as_path(), c)).collect::<BTreeMap<_, _>>();
    if configs.len() != scope.configs.len() { result.issues.push("Duplicate configured source observations".into()); }
    let blocking = scope.issues.iter().filter(|issue| !issue.qualified_inert || !issue.matched_paths.is_empty()).count();
    if blocking != 0 { result.issues.push(format!("Installed source policy has {blocking} unqualified configuration directives")); }
    let mut packs = BTreeMap::<String, PackEvidence>::new();
    let mut configured = BTreeSet::new();
    for (i, package) in scope.packages.iter().enumerate() {
        if i % 256 == 0 { if let Err(issue) = check(cancel) { result.issues.push(issue); return result; } }
        if !configured.insert(package.path.as_path()) { result.issues.push("Duplicate configured package observation".into()); }
        let Some(code) = pack_code(&scope.root, &package.path) else { result.unmapped_paths.push(package.path.clone()); continue; };
        let Some(pack_id) = pack_id_for_code(&code) else { result.unmapped_paths.push(package.path.clone()); continue; };
        let Some(index) = indexes.get(package.path.as_path()) else { result.unindexed_paths.push(package.path.clone()); continue; };
        let Some(index) = index else { result.ambiguous_index_paths.push(package.path.clone()); continue; };
        let indexed = &catalog.packages[*index];
        let valid_rules = !package.rules.is_empty() && package.rules.iter().all(|rule| {
            rule.config_path.parent() == package.path.parent()
                && configs.get(rule.config_path.as_path()).is_some_and(|c| c.sha256 == rule.config_sha256)
        }) && package.rules.iter().map(|r| r.priority).max() == Some(package.priority);
        if !valid_rules { result.issues.push(format!("Configured priority lacks exact config evidence: {}", package.path.display())); continue; }
        let pack = packs.entry(code.clone()).or_insert_with(|| PackEvidence { code, pack_id, packages: Vec::new(), configs: Vec::new() });
        pack.packages.push(PackageEvidence {
            path: indexed.path.clone(), index_sha256: indexed.index_sha256, file_size: indexed.file_size,
            entries: indexed.entries.entry_count(), has_live_resource: indexed.entries.live_count() != 0,
        });
        for rule in &package.rules {
            if !pack.configs.iter().any(|c| c.path == rule.config_path) {
                pack.configs.push(ConfigEvidence { path: rule.config_path.clone(), sha256: rule.config_sha256.clone() });
            }
        }
    }
    result.unscoped_catalog_packages = indexes.keys().filter(|p| !configured.contains(**p)).count();
    if !result.unindexed_paths.is_empty() { result.issues.push(format!("{} configured packages are not indexed", result.unindexed_paths.len())); }
    if !result.ambiguous_index_paths.is_empty() { result.issues.push(format!("{} configured packages have ambiguous indexes", result.ambiguous_index_paths.len())); }
    if !result.unmapped_paths.is_empty() { result.issues.push(format!("{} configured paths have no qualified pack-code mapping", result.unmapped_paths.len())); }
    if scope.packages.is_empty() { result.issues.push("Installed configured package inventory is empty".into()); }
    for pack in packs.values() {
        if !pack.packages.iter().any(|p| p.has_live_resource) { result.issues.push(format!("{} has no indexed live resource", pack.code)); }
    }
    result.evidence = packs.into_values().collect();
    if let Err(issue) = check(cancel) { result.issues.push(issue); }
    result.indexed_scope_complete = result.issues.is_empty();
    if result.indexed_scope_complete { result.authorized_asset_pack_ids = result.evidence.iter().map(|p| p.pack_id).collect(); }
    result
}

/// Numeric format identifiers transcribed from the qualified source lookup
/// table. No native availability/default/order bits were imported. Its common
/// entries independently agree with the embedded protobuf Pack enum; EP21=141
/// and later entries are explicit table rows, not inferred sequential values.
pub fn pack_id_for_code(code: &str) -> Option<i64> {
    PACK_CODES.iter().find_map(|(name, id)| (*name == code).then_some(*id))
}
const PACK_CODES: &[(&str, i64)] = &[
    ("BASE_GAME", 0),
    ("SP01", 1),
    ("GP01", 2),
    ("EP01", 3),
    ("SP02", 4),
    ("FP01", 5),
    ("GP02", 6),
    ("SP03", 7),
    ("SP04", 8),
    ("EP02", 9),
    ("GP03", 10),
    ("SP05", 11),
    ("SP06", 12),
    ("SP07", 13),
    ("SP08", 14),
    ("SP09", 15),
    ("SP10", 16),
    ("GP04", 17),
    ("GP05", 18),
    ("GP06", 19),
    ("GP07", 20),
    ("GP08", 21),
    ("GP09", 22),
    ("GP10", 23),
    ("EP03", 24),
    ("EP04", 25),
    ("EP05", 26),
    ("EP06", 27),
    ("EP07", 28),
    ("EP08", 29),
    ("EP09", 30),
    ("EP10", 31),
    ("SP11", 32),
    ("SP12", 33),
    ("SP13", 34),
    ("SP14", 35),
    ("SP15", 36),
    ("SP16", 37),
    ("SP17", 38),
    ("SP18", 39),
    ("SP19", 40),
    ("SP20", 41),
    ("SP21", 42),
    ("SP22", 43),
    ("SP23", 44),
    ("SP24", 45),
    ("SP25", 46),
    ("SP26", 47),
    ("SP27", 48),
    ("SP28", 49),
    ("SP29", 50),
    ("SP30", 51),
    ("EP11", 52),
    ("EP12", 53),
    ("EP13", 54),
    ("EP14", 55),
    ("EP15", 56),
    ("EP16", 57),
    ("EP17", 58),
    ("EP18", 59),
    ("EP19", 60),
    ("EP20", 61),
    ("GP11", 62),
    ("GP12", 63),
    ("GP13", 64),
    ("GP14", 65),
    ("GP15", 66),
    ("GP16", 67),
    ("GP17", 68),
    ("GP18", 69),
    ("GP19", 70),
    ("GP20", 71),
    ("SP31", 72),
    ("SP32", 73),
    ("SP33", 74),
    ("SP34", 75),
    ("SP35", 76),
    ("SP36", 77),
    ("SP37", 78),
    ("SP38", 79),
    ("SP39", 80),
    ("SP40", 81),
    ("SP41", 82),
    ("SP42", 83),
    ("SP43", 84),
    ("SP44", 85),
    ("SP45", 86),
    ("SP46", 87),
    ("SP47", 88),
    ("SP48", 89),
    ("SP49", 90),
    ("SP50", 91),
    ("SP51", 92),
    ("SP52", 93),
    ("SP53", 94),
    ("SP54", 95),
    ("SP55", 96),
    ("SP56", 97),
    ("SP57", 98),
    ("SP58", 99),
    ("SP59", 100),
    ("SP60", 101),
    ("SP61", 102),
    ("SP62", 103),
    ("SP63", 104),
    ("SP64", 105),
    ("SP65", 106),
    ("SP66", 107),
    ("SP67", 108),
    ("SP68", 109),
    ("SP69", 110),
    ("SP70", 111),
    ("SP71", 112),
    ("SP72", 113),
    ("SP73", 114),
    ("SP74", 115),
    ("SP75", 116),
    ("SP76", 117),
    ("SP77", 118),
    ("SP78", 119),
    ("SP79", 120),
    ("SP80", 121),
    ("SP81", 122),
    ("SP82", 123),
    ("SP83", 124),
    ("SP84", 125),
    ("SP85", 126),
    ("SP86", 127),
    ("SP87", 128),
    ("SP88", 129),
    ("SP89", 130),
    ("SP90", 131),
    ("SP91", 132),
    ("SP92", 133),
    ("SP93", 134),
    ("SP94", 135),
    ("SP95", 136),
    ("SP96", 137),
    ("SP97", 138),
    ("SP98", 139),
    ("SP99", 140),
    ("EP21", 141),
    ("EP22", 142),
    ("EP23", 143),
    ("EP24", 144),
    ("EP25", 145),
    ("EP26", 146),
    ("EP27", 147),
    ("EP28", 148),
    ("EP29", 149),
];

#[cfg(test)]
mod tests {
    use super::*;
    fn package(path: &Path) {
        let mut b=vec![0u8;96]; b[..4].copy_from_slice(b"DBPF");
        b[4..8].copy_from_slice(&2u32.to_le_bytes());b[8..12].copy_from_slice(&1u32.to_le_bytes());
        b[36..40].copy_from_slice(&1u32.to_le_bytes());b.push(b'x');
        let mut index=0u32.to_le_bytes().to_vec();
        for n in [0x034aeecbu32,0,0,1,96,0x80000001,1]{index.extend(n.to_le_bytes());}
        index.extend(0u16.to_le_bytes());index.extend(1u16.to_le_bytes());
        b[44..48].copy_from_slice(&(index.len()as u32).to_le_bytes());b[64..68].copy_from_slice(&97u32.to_le_bytes());b.extend(index);
        fs::write(path,b).unwrap();
    }
    fn fixture() -> (PathBuf, GameInstallScope, Catalog) {
        let root=PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target-fixtures").join(format!("pack-policy-{}-{}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        for name in ["Game/Bin","Data/Client","Data/Simulation","EP01"]{fs::create_dir_all(root.join(name)).unwrap();}
        fs::write(root.join("Game/Bin/Default.ini"),format!("[Version]\ngameversion = {MAPPING_VERSION}\n")).unwrap();
        for name in ["Data/Client/Resource.cfg","Data/Simulation/Resource.cfg","EP01/ResourceClient.cfg"]{fs::write(root.join(name),"Priority -30\nPackedFile *.package\n").unwrap();}
        package(&root.join("Data/Client/Base.package"));package(&root.join("EP01/Pack.package"));
        let scope=GameInstallScope::discover(&root).unwrap();
        let catalog=Catalog::scan_roots(&[root.clone()],&AtomicBool::new(false),|_|{}).unwrap();
        (root,scope,catalog)
    }
    // Tests below isolate inventory policy from the separately checked native
    // table read. They do not execute or bundle a game DLL or copied table.
    fn mapping() -> MappingEvidence {
        MappingEvidence{game_version:MAPPING_VERSION.into(),source_path:PathBuf::from("unit-test-observation"),table_offset:TABLE_OFFSET,table_bytes:TABLE_BYTES,verified_table_sha256:TABLE_SHA256.into(),original_lookup_rva:Some(0x8964F0),numeric_id_member_offset:16}
    }
    #[test]
    fn numeric_mapping_is_unique_and_installed_evidence_never_becomes_all_packs() {
        assert_eq!(PACK_CODES.len(),150);
        assert_eq!(PACK_CODES.iter().map(|p|p.0).collect::<BTreeSet<_>>().len(),150);
        assert_eq!(PACK_CODES.iter().map(|p|p.1).collect::<BTreeSet<_>>().len(),150);
        assert_eq!(["BASE_GAME","FP01","EP02","GP04","EP21"].map(pack_id_for_code),[Some(0),Some(5),Some(9),Some(17),Some(141)]);
        assert_eq!(pack_id_for_code("EP30"),None);
        let (_,scope,catalog)=fixture();
        let registry=resolve_indexed(&scope,&catalog,&AtomicBool::new(false),mapping());
        assert!(registry.indexed_scope_complete,"{:?}",registry.issues);
        assert_eq!(registry.authorized_asset_pack_ids,BTreeSet::from([0,3]));
        assert_eq!(registry.evidence.len(),2);assert_eq!(registry.policy,POLICY);
        assert!(!registry.authorized_asset_pack_ids.contains(&149));
    }
    #[test]
    fn missing_ambiguous_and_cancelled_configured_indexes_are_gated() {
        let (_,scope,mut catalog)=fixture();let last=catalog.packages.pop().unwrap();
        let result=resolve_indexed(&scope,&catalog,&AtomicBool::new(false),mapping());
        assert!(!result.indexed_scope_complete&&result.authorized_asset_pack_ids.is_empty());assert_eq!(result.unindexed_paths.len(),1);
        catalog.packages.push(last);catalog.packages.push(catalog.packages[0].clone());
        let result=resolve_indexed(&scope,&catalog,&AtomicBool::new(false),mapping());
        assert!(!result.indexed_scope_complete&&result.authorized_asset_pack_ids.is_empty());assert_eq!(result.ambiguous_index_paths.len(),1);
        let result=resolve_indexed(&scope,&catalog,&AtomicBool::new(true),mapping());
        assert!(!result.indexed_scope_complete&&result.authorized_asset_pack_ids.is_empty());assert!(result.issues.iter().any(|s|s.contains("cancelled")));
    }
    #[test]
    fn unknown_configured_pack_and_blocking_config_state_remain_explicit() {
        let (root,_,_)=fixture();fs::create_dir(root.join("EP99")).unwrap();
        fs::write(root.join("EP99/ResourceClient.cfg"),"Priority 10\nPackedFile *.package\n").unwrap();package(&root.join("EP99/Unknown.package"));
        let scope=GameInstallScope::discover(&root).unwrap();let catalog=Catalog::scan_roots(&[root],&AtomicBool::new(false),|_|{}).unwrap();
        let result=resolve_indexed(&scope,&catalog,&AtomicBool::new(false),mapping());
        assert!(!result.indexed_scope_complete&&result.authorized_asset_pack_ids.is_empty());assert_eq!(result.unmapped_paths.len(),1);
        assert_eq!(result.evidence.len(),2,"Known evidence must survive a policy gate");
        let (_,mut scope,catalog)=fixture();
        scope.issues.push(external_cas_scene::ScopeIssue{path:scope.root.join("fixture.cfg"),line:Some(1),detail:"Unresolved priority-changing condition".into(),qualified_inert:false,matched_paths:Vec::new()});
        let result=resolve_indexed(&scope,&catalog,&AtomicBool::new(false),mapping());
        assert!(!result.indexed_scope_complete&&result.authorized_asset_pack_ids.is_empty());
        scope.issues[0].qualified_inert=true;
        assert!(resolve_indexed(&scope,&catalog,&AtomicBool::new(false),mapping()).indexed_scope_complete);
    }
    #[test]
    fn ordinary_cc_is_reported_without_authorizing_a_pack_or_blocking_game_evidence() {
        let (root,scope,_)=fixture();let mods=root.join("Mods/EP29");fs::create_dir_all(&mods).unwrap();package(&mods.join("creator.package"));
        let catalog=Catalog::scan_roots(&[root],&AtomicBool::new(false),|_|{}).unwrap();
        let result=resolve_indexed(&scope,&catalog,&AtomicBool::new(false),mapping());
        assert!(result.indexed_scope_complete,"{:?}",result.issues);
        assert_eq!(result.unscoped_catalog_packages,1);assert_eq!(result.authorized_asset_pack_ids,BTreeSet::from([0,3]));
    }
    #[test]
    fn mapping_version_and_changed_numeric_table_cannot_be_assumed() {
        let (root,mut scope,catalog)=fixture();scope.observed_game_version=Some("unknown".into());
        assert!(verify_mapping(&scope,&AtomicBool::new(false)).unwrap_err().contains("qualified"));
        scope.observed_game_version=Some(MAPPING_VERSION.into());
        let path=root.join("Game/Bin/Simulation_x64.dll");File::create(&path).unwrap().set_len(TABLE_OFFSET+TABLE_BYTES as u64).unwrap();
        assert!(verify_mapping(&scope,&AtomicBool::new(false)).unwrap_err().contains("changed"));
        let result=resolve(&scope,&catalog,&AtomicBool::new(false));
        assert!(!result.indexed_scope_complete&&result.authorized_asset_pack_ids.is_empty()&&result.mapping.is_none());
        assert!(verify_mapping(&scope,&AtomicBool::new(true)).unwrap_err().contains("cancelled"));
    }
    #[test]
    #[ignore="Requires explicit private CAS_PACK_GAME_ROOT; reads the installed table without executing game code"]
    fn selected_installed_numeric_table_matches_static_source_proof() {
        let root=std::env::var_os("CAS_PACK_GAME_ROOT").expect("explicit selected game root");
        let scope=GameInstallScope::discover(Path::new(&root)).unwrap();let observed=verify_mapping(&scope,&AtomicBool::new(false)).unwrap();
        let (offset, hash, reference)=mapping_layout(scope.observed_game_version.as_deref()).unwrap();
        assert_eq!(observed.verified_table_sha256,hash);
        assert_eq!(observed.table_offset,offset);
        assert_eq!(observed.original_lookup_rva,reference);
        if observed.game_version==PC_130 {
            let mut file=File::open(&observed.source_path).unwrap();
            file.seek(SeekFrom::Start(offset)).unwrap();
            let mut rows=[0u8;TABLE_BYTES];
            file.read_exact(&mut rows).unwrap();
            for (i,row) in rows.chunks_exact(32).enumerate() {
                let id=u32::from_le_bytes(row[16..20].try_into().unwrap());
                if i<149 {assert_eq!(i64::from(id),PACK_CODES[i+1].1);}
                else {assert_eq!(id,u32::MAX);}
            }
        }
    }
    #[test]
    fn current_mapping_requires_the_exact_current_provider_and_transcription() {
        let canonical=PACK_CODES.iter().map(|(k,v)|format!("{k}={v}\n")).collect::<String>();
        assert_eq!(format!("{:x}",Sha256::digest(canonical.as_bytes())),
                   "f91745faae155d1bff60e58370615bcaed503013358ec8d912196a0df0bbe8b9");
        assert!(mapping_layout(Some("1.130.87.1021")).is_err());
        let (root,mut scope,_)=fixture();
        scope.observed_game_version=Some(PC_130.into());
        File::create(root.join("Game/Bin/Simulation_x64.dll")).unwrap().set_len(17_424_240).unwrap();
        assert!(verify_mapping(&scope,&AtomicBool::new(false)).unwrap_err().contains("provider changed"));
    }
}
