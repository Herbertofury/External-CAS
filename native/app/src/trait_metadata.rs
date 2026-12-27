//! Read-only classification of observed persisted trait IDs using installed
//! Trait SimData. Call on a worker; no game session or native draft is changed.
use crate::library::SourcePin;
use external_cas_assets::{Catalog, PackageReader, ReadLimits, ResourceKey};
use external_cas_room::{DataDocument, DataValue, parse_simdata};
use external_cas_scene::ScopePolicy;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, sync::atomic::{AtomicBool, Ordering}};

#[derive(Clone, Debug, serde::Serialize)]
pub struct TraitResource {
    pub pin: SourcePin,
    pub original_bytes: Vec<u8>,
    pub document: Option<DataDocument>,
    pub trait_type: Option<i64>,
    pub issue: Option<String>,
}
#[derive(Clone, Debug, serde::Serialize)]
pub struct TraitRow {
    pub id: u64,
    pub resource_index: Option<usize>,
    pub trait_type: Option<i64>,
    pub issue: Option<String>,
}
#[derive(Clone, Default, Debug, serde::Serialize)]
pub struct TraitProjection {
    pub personality_ids: Vec<u64>,
    pub bonus_trait_ids: Vec<u64>,
    pub ghost_trait_ids: Vec<u64>,
    pub preference_like_ids: Vec<u64>,
    pub preference_dislike_ids: Vec<u64>,
    pub other_ids: Vec<u64>,
}
#[derive(Clone, Debug, serde::Serialize)]
pub struct TraitSnapshot {
    /// None means the native tracker was not observed, never an empty tracker.
    pub native_ids: Option<Vec<u64>>,
    /// Preserves native order and duplicate IDs, including unresolved entries.
    pub rows: Vec<TraitRow>,
    /// Full source bytes and parsed unknown fields are retained once per ID.
    pub resources: Vec<TraitResource>,
    /// Only complete classification may supply the native personality filter.
    pub projection: Option<TraitProjection>,
    pub issues: Vec<String>,
}
fn check(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) { Err("Trait metadata loading cancelled".into()) } else { Ok(()) }
}
fn classify_document(document: &DataDocument) -> Result<i64, String> {
    let [(_, root)] = document.instances.as_slice() else {
        return Err("Trait SimData instance absent or ambiguous".into());
    };
    if !matches!(root, DataValue::Object { schema, .. } if schema == "Trait") {
        return Err("Trait SimData schema differs from Trait".into());
    }
    match root.field("trait_type")? {
        Some(DataValue::Signed64(value)) => Ok(*value),
        _ => Err("Trait SimData trait_type is absent or not Signed64".into()),
    }
}
fn project(rows: &[TraitRow]) -> Option<TraitProjection> {
    let mut result = TraitProjection::default();
    for row in rows {
        let list = match row.trait_type? {
            0 => &mut result.personality_ids,
            6 => &mut result.bonus_trait_ids,
            5 => &mut result.ghost_trait_ids,
            22 => &mut result.preference_like_ids,
            23 => &mut result.preference_dislike_ids,
            _ => &mut result.other_ids,
        };
        list.push(row.id);
    }
    Some(result)
}
fn read_trait<'a>(
    id: u64, catalog: &'a Catalog, policy: &ScopePolicy<'a>,
    readers: &mut BTreeMap<usize, Result<PackageReader<'a>, String>>, remaining_bytes: u64, cancel: &AtomicBool,
) -> Result<TraitResource, String> {
    check(cancel)?;
    // Verified installed Trait SimData group, independent of provider package.
    let key = ResourceKey::new(0x545a_c67a, 0x005f_dd0c, id);
    let resolution = policy.resolve_key(key);
    let provider = resolution.selected.ok_or_else(|| format!("Trait {id} source {key} unresolved: {:?}", resolution.state))?;
    let (index, entry) = catalog.provider(provider).ok_or("Selected trait provider disappeared")?;
    if entry.key != key || entry.deleted() { return Err("Selected trait source key changed or deleted".into()); }
    let reader = readers.entry(provider.package_index).or_insert_with(|| index.reader_cancellable(cancel).map_err(|e| e.to_string()));
    let original_bytes = reader.as_mut().map_err(|e| e.clone())?
        .read_resource_cancellable(entry, ReadLimits { max_resource_bytes: remaining_bytes.min(16 * 1024 * 1024) }, cancel)
        .map_err(|e| e.to_string())?;
    let pin = SourcePin {
        key: key.to_string(), provider_path: index.path.clone(), ordinal: entry.ordinal,
        index_sha256: crate::hash_string(&index.index_sha256),
        payload_sha256: format!("{:x}", Sha256::digest(&original_bytes)),
    };
    let (document, trait_type, issue) = match parse_simdata(&original_bytes, cancel) {
        Ok(document) => match classify_document(&document) {
            Ok(value) => (Some(document), Some(value), None),
            Err(issue) => (Some(document), None, Some(issue)),
        },
        Err(issue) => (None, None, Some(issue)),
    };
    check(cancel)?;
    Ok(TraitResource { pin, original_bytes, document, trait_type, issue })
}
/// Reuses an already validated policy. The enclosing preparation worker must
/// merge every returned source pin and perform its final source validation.
pub(crate) fn classify_scoped<'a>(
    native_ids: Option<&[u64]>, catalog: &'a Catalog, policy: &ScopePolicy<'a>, cancel: &AtomicBool,
) -> Result<TraitSnapshot, String> {
    check(cancel)?;
    let mut result = TraitSnapshot {
        native_ids: native_ids.map(|ids| ids.to_vec()), rows: Vec::new(), resources: Vec::new(),
        projection: None, issues: Vec::new(),
    };
    let Some(ids) = native_ids else {
        result.issues.push("Native persisted trait tracker is unobserved".into());
        return Ok(result);
    };
    if ids.is_empty() { result.projection = Some(TraitProjection::default()); return Ok(result); }
    if ids.len() > 4096 {
        result.issues.push("Native trait count exceeds classification budget; complete original IDs retained, projection withheld".into());
        return Ok(result);
    }
    let incomplete = !policy.coverage.unindexed_paths.is_empty() || policy.coverage.unqualified_config_directives != 0;
    let mut readers = BTreeMap::new();
    let mut observations = BTreeMap::<u64, (Option<usize>, Option<i64>, Option<String>)>::new();
    let mut retained_bytes = 0;
    for &id in ids {
        check(cancel)?;
        let (resource_index, trait_type, issue) = observations.entry(id).or_insert_with(|| {
            if incomplete { return (None, None, Some("Configured game source inventory is incomplete or contains unqualified directives; trait classification withheld".into())); }
            match read_trait(id, catalog, policy, &mut readers, (64 * 1024 * 1024u64).saturating_sub(retained_bytes), cancel) {
                Ok(resource) => {
                    let observation = (Some(result.resources.len()), resource.trait_type, resource.issue.clone());
                    retained_bytes += resource.original_bytes.len() as u64;
                    result.resources.push(resource);
                    observation
                }
                Err(issue) => (None, None, Some(issue)),
            }
        }).clone();
        if let Some(issue) = &issue { result.issues.push(format!("Trait {id}: {issue}")); }
        result.rows.push(TraitRow { id, resource_index, trait_type, issue });
    }
    check(cancel)?;
    result.projection = project(&result.rows);
    Ok(result)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn document(value: DataValue) -> DataDocument {
        DataDocument { version: 0x101, schemas: vec![], instances: vec![("native_trait".into(), value)], issues: vec![] }
    }
    fn object(fields: Vec<(String, DataValue)>) -> DataValue {
        DataValue::Object { schema: "Trait".into(), schema_hash: 1, fields }
    }
    #[test]
    fn trait_classification_requires_exact_schema_field_type_and_uniqueness() {
        let valid = object(vec![("trait_type".into(), DataValue::Signed64(0))]);
        assert_eq!(classify_document(&document(valid.clone())).unwrap(), 0);
        assert!(classify_document(&document(object(vec![]))).is_err());
        assert!(classify_document(&document(object(vec![("trait_type".into(), DataValue::Unsigned64(0))]))).is_err());
        assert!(classify_document(&document(object(vec![("trait_type".into(), DataValue::Signed64(0)), ("trait_type".into(), DataValue::Signed64(6))]))).is_err());
        let mut ambiguous = document(valid.clone()); ambiguous.instances.push(("second".into(), valid));
        assert!(classify_document(&ambiguous).is_err());
    }
    #[test]
    fn native_filters_preserve_order_duplicates_others_and_unknown_gates() {
        let rows = [(7,0),(9,6),(7,0),(8,5),(2,22),(3,23),(1,8)].into_iter()
            .map(|(id, typ)| TraitRow { id, resource_index: None, trait_type: Some(typ), issue: None }).collect::<Vec<_>>();
        let projected = project(&rows).unwrap();
        assert_eq!(projected.personality_ids, vec![7,7]); assert_eq!(projected.bonus_trait_ids, vec![9]);
        assert_eq!(projected.ghost_trait_ids, vec![8]); assert_eq!(projected.preference_like_ids, vec![2]);
        assert_eq!(projected.preference_dislike_ids, vec![3]); assert_eq!(projected.other_ids, vec![1]);
        let mut unknown = rows; unknown.push(TraitRow { id: 99, resource_index: None, trait_type: None, issue: Some("missing".into()) });
        assert!(project(&unknown).is_none());
        assert!(project(&[]).unwrap().personality_ids.is_empty());
    }
    #[test]
    #[ignore = "requires EXTERNAL_CAS_TEST_TRAIT_ORACLE from independent private source inspection"]
    fn actual_installed_trait_classification_matches_private_source_oracle() {
        let oracle = std::env::var_os("EXTERNAL_CAS_TEST_TRAIT_ORACLE").expect("select private source oracle explicitly");
        let oracle: serde_json::Value = serde_json::from_slice(&std::fs::read(oracle).unwrap()).unwrap();
        let index = external_cas_assets::PackageIndex::open(oracle["provider"].as_str().unwrap()).unwrap();
        let cancel = AtomicBool::new(false);
        let mut reader = index.reader_cancellable(&cancel).unwrap();
        let rows = oracle["result"].as_array().unwrap(); assert!(!rows.is_empty());
        for row in rows {
            let key: ResourceKey = row["key"].as_str().unwrap().parse().unwrap();
            let entries = index.matching(key).filter(|entry| !entry.deleted()).collect::<Vec<_>>();
            let [entry] = entries.as_slice() else { panic!("oracle key absent/ambiguous") };
            let raw = reader.read_resource_cancellable(entry, ReadLimits { max_resource_bytes: 16 * 1024 * 1024 }, &cancel).unwrap();
            let document = parse_simdata(&raw, &cancel).unwrap();
            assert_eq!(classify_document(&document).unwrap(), row["trait_type"].as_str().unwrap().parse::<i64>().unwrap());
            assert_eq!(document.instances[0].0, row["instance"].as_str().unwrap());
            reader.read_pinned_resource(entry, Sha256::digest(&raw).into(), ReadLimits::default(), &cancel).unwrap();
        }
    }
    fn own_trait_data() -> Vec<u8> {
        fn word(raw: &mut [u8], at: usize, value: u32) { raw[at..at+4].copy_from_slice(&value.to_le_bytes()); }
        fn pointer(raw: &mut [u8], at: usize, target: usize) { word(raw, at, (target as i32 - at as i32) as u32); }
        let mut raw = vec![0; 320]; raw[..4].copy_from_slice(b"DATA"); word(&mut raw,4,0x101);
        pointer(&mut raw,8,64); word(&mut raw,12,1); pointer(&mut raw,16,96); word(&mut raw,20,1);
        pointer(&mut raw,64,256); pointer(&mut raw,72,96); word(&mut raw,76,13); word(&mut raw,80,8); pointer(&mut raw,84,224); word(&mut raw,88,1);
        pointer(&mut raw,96,272); word(&mut raw,104,0x1234); word(&mut raw,108,8); pointer(&mut raw,112,144); word(&mut raw,116,1);
        pointer(&mut raw,144,288); raw[152..154].copy_from_slice(&8u16.to_le_bytes()); word(&mut raw,156,0);
        raw[256..266].copy_from_slice(b"own_trait\0"); raw[272..278].copy_from_slice(b"Trait\0"); raw[288..299].copy_from_slice(b"trait_type\0"); raw
    }
    fn own_package(key: ResourceKey, payload: &[u8]) -> Vec<u8> {
        let mut raw = vec![0;96]; raw[..4].copy_from_slice(b"DBPF"); raw[4..8].copy_from_slice(&2u32.to_le_bytes()); raw[8..12].copy_from_slice(&1u32.to_le_bytes()); raw[36..40].copy_from_slice(&1u32.to_le_bytes()); raw.extend_from_slice(payload);
        let index_at = raw.len() as u32; let mut index=Vec::new();
        for value in [0,key.type_id,key.group_id,(key.instance_id>>32) as u32,key.instance_id as u32,96,0x80000000|payload.len()as u32,payload.len()as u32] { index.extend_from_slice(&value.to_le_bytes()); }
        index.extend_from_slice(&0u16.to_le_bytes()); index.extend_from_slice(&1u16.to_le_bytes()); raw[44..48].copy_from_slice(&(index.len()as u32).to_le_bytes()); raw[64..68].copy_from_slice(&index_at.to_le_bytes()); raw.extend(index); raw
    }
    #[test]
    fn unrelated_unscoped_cc_is_allowed_but_same_trait_key_is_refused() {
        let unique=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let workspace=std::env::temp_dir().join(format!("external-cas-trait-coverage-{}-{unique}",std::process::id()));
        let game=workspace.join("Game"); let client=game.join("Data/Client"); let simulation=game.join("Data/Simulation");
        std::fs::create_dir_all(&client).unwrap(); std::fs::create_dir_all(&simulation).unwrap();
        std::fs::write(client.join("Resource.cfg"),"Priority 100\nPackedFile Game.package\n").unwrap(); std::fs::write(simulation.join("Resource.cfg"),"").unwrap();
        let trait_key=ResourceKey::new(0x545ac67a,0x005fdd0c,7); std::fs::write(client.join("Game.package"),own_package(trait_key,&own_trait_data())).unwrap();
        let cc=workspace.join("CC.package"); std::fs::write(&cc,own_package(ResourceKey::new(0x034aeecb,0,99),b"unrelated own CASP observation")).unwrap();
        let scope=external_cas_scene::GameInstallScope::discover(&game).unwrap(); let cancel=AtomicBool::new(false);
        let mut roots=scope.package_paths(); roots.push(cc.clone());
        let catalog=Catalog::scan_roots(&roots,&cancel,|_|{}).unwrap(); let policy=scope.prepare(&catalog).unwrap();
        assert!(!policy.coverage.configured_scope_complete()); assert!(policy.coverage.unindexed_paths.is_empty());
        let result=classify_scoped(Some(&[7]),&catalog,&policy,&cancel).unwrap(); assert_eq!(result.projection.unwrap().personality_ids,vec![7]);
        std::fs::write(&cc,own_package(trait_key,&own_trait_data())).unwrap();
        let catalog=Catalog::scan_roots(&roots,&cancel,|_|{}).unwrap(); let policy=scope.prepare(&catalog).unwrap();
        let result=classify_scoped(Some(&[7]),&catalog,&policy,&cancel).unwrap();
        assert!(result.projection.is_none()); assert_eq!(result.native_ids,Some(vec![7])); assert!(result.rows[0].issue.as_ref().unwrap().contains("UnconfiguredProvider"));
    }
}
