// SPDX-License-Identifier: GPL-3.0-or-later
//! Worker-only locale bank from complete full-TGI, configured-source winners.
//! Exact lookup retains StringBank's conflict/flags/UTF-8 refusal semantics.
use crate::library::SourcePin;
use external_cas_assets::{Catalog, ReadLimits, ResourceKey};
use external_cas_character::ResourceResolver;
use external_cas_fidelity::{installed, localization::{PinnedStringTable, StringBank, StringEntry, StringTable, STBL_TYPE}};
use external_cas_scene::{EffectiveState, ScopePolicy};
use std::{collections::{BTreeMap, BTreeSet}, sync::{Arc, atomic::{AtomicBool, Ordering}}, time::Instant};

const TABLE_BUDGET: usize = 128 * 1024 * 1024;
const BANK_BUDGET: usize = 512 * 1024 * 1024;
const MAX_KEYS: usize = 16384;
const MAX_PROVIDERS: usize = 1024;

pub(crate) struct ScopedStrings {
    pub bank: Arc<StringBank>,
    pub receipt: serde_json::Value,
}
pub(crate) struct Progress {
    pub phase: &'static str,
    pub completed: usize,
    pub keys: usize,
    pub elapsed_ms: f64,
}
fn check(cancel:&AtomicBool)->Result<(),String> {
    if cancel.load(Ordering::Relaxed) {Err("Scoped UI string loading cancelled".into())} else {Ok(())}
}
/// Preflight allocation and cancellation before the existing public decoder.
/// Reserve the raw copies, parsed entries and worst-case per-hash map nodes/
/// Vec allocations before a source-declared count can cause heap growth.
fn parse_charge(raw:&[u8],cancel:&AtomicBool)->Result<usize,String> {
    check(cancel)?;
    if raw.len()>TABLE_BUDGET {return Err("UI STBL exceeds128MiB table budget".into());}
    if raw.len()<21 || &raw[..4]!=b"STBL" || u16::from_le_bytes(raw[4..6].try_into().unwrap())!=5 || raw[6]!=0 {
        return Err("UI STBL header/version/compression is unsupported; source preserved".into());
    }
    let count=usize::try_from(u64::from_le_bytes(raw[7..15].try_into().unwrap())).map_err(|_|"UI STBL count overflow")?;
    if count>(raw.len()-21)/7 {return Err("UI STBL count exceeds source extent".into());}
    let mut at=21usize;
    for index in 0..count {
        if index%1024==0 {check(cancel)?;}
        let cell=raw.get(at..at.checked_add(7).ok_or("UI STBL cell overflow")?).ok_or("UI STBL entry truncated")?;
        let len=u16::from_le_bytes(cell[5..7].try_into().unwrap()) as usize;
        at=at.checked_add(7).and_then(|v|v.checked_add(len)).filter(|v|*v<=raw.len()).ok_or("UI STBL text truncated")?;
    }
    check(cancel)?;
    count.checked_mul(std::mem::size_of::<StringEntry>()+256)
        .and_then(|v|raw.len().checked_mul(2).and_then(|raw|v.checked_add(raw)))
        .and_then(|v|v.checked_add(4096)).ok_or_else(||"UI STBL heap estimate overflow".into())
}
fn pin(catalog:&Catalog,key:ResourceKey,provider:external_cas_assets::scan::Provider,hash:[u8;32])->Result<SourcePin,String> {
    let (package,entry)=catalog.provider(provider).ok_or("UI STBL provider disappeared")?;
    if entry.key!=key || entry.deleted() {return Err("UI STBL source locator differs or is deleted".into());}
    Ok(SourcePin {key:key.to_string(),provider_path:package.path.clone(),ordinal:entry.ordinal,index_sha256:crate::hash_string(&package.index_sha256),payload_sha256:crate::hash_string(&hash)})
}
pub(crate) fn load(catalog:&Catalog,policy:&ScopePolicy<'_>,locale:&str,cancel:&AtomicBool,progress:impl FnMut(&Progress))->Result<ScopedStrings,String>{
    load_inner(catalog,policy,locale,cancel,progress,true)
}
pub(crate) struct UnqualifiedStrings {pending:crate::ui_source_epoch::Candidate<ScopedStrings>}
impl UnqualifiedStrings {
    pub(crate) fn qualify(self,seal:&crate::ui_source_epoch::Seal,cancel:&AtomicBool)->Result<ScopedStrings,String>{
        let mut result=self.pending.qualify(seal,cancel)?;result.receipt["source_qualified"]=serde_json::json!(true);Ok(result)
    }
}
pub(crate) fn stage(preparation:&crate::ui_source_epoch::Preparation<'_>,locale:&str,cancel:&AtomicBool,progress:impl FnMut(&Progress))->Result<UnqualifiedStrings,String>{
    let value=load_inner(preparation.catalog(),preparation.policy(),locale,cancel,progress,false)?;
    Ok(UnqualifiedStrings{pending:preparation.bind_candidate(value)})
}
fn load_inner(catalog:&Catalog,policy:&ScopePolicy<'_>,locale:&str,cancel:&AtomicBool,
    mut progress:impl FnMut(&Progress),strict:bool)->Result<ScopedStrings,String> {
    let start=Instant::now();check(cancel)?;
    let locale_byte=external_cas_source_ui::localization::locale_byte(locale)?;
    if !policy.catalog_matches(catalog) || !policy.coverage.unindexed_paths.is_empty() || policy.coverage.unqualified_config_directives!=0 {
        return Err("UI string source scope is foreign or incomplete".into());
    }
    if strict {policy.revalidate_scope(cancel).map_err(|e|e.to_string())?;}
    let identity=catalog.authenticated_source_identity_cancellable(cancel).map_err(|e|e.to_string())?;
    let keys=catalog.keys_matching(STBL_TYPE,None,None).into_iter().filter(|key|(key.instance_id>>56) as u8==locale_byte).collect::<Vec<_>>();
    if let Some(error)=catalog.cached_error() {return Err(error);}
    if keys.is_empty() || keys.len()>MAX_KEYS {return Err("UI string locale has no qualified bounded source namespace".into());}
    progress(&Progress{phase:"reading",completed:0,keys:keys.len(),elapsed_ms:0.});
    let choices=BTreeMap::new();
    let mut resolver=ResourceResolver::new(catalog,Some(policy),&choices,ReadLimits{max_resource_bytes:TABLE_BUDGET as u64},BANK_BUDGET as u64,cancel);
    let mut tables=Vec::new();let mut pins=Vec::new();let mut touched=BTreeSet::new();let mut deleted=Vec::new();
    let mut charged=4096usize;let mut peak_owned=charged;let mut entries=0usize;let mut providers=0usize;let mut raw_bytes=0usize;
    for (position,key) in keys.iter().copied().enumerate() {
        check(cancel)?;
        let count=catalog.provider_count(key,cancel).map_err(|e|e.to_string())?;
        providers=providers.checked_add(count).ok_or("UI string provider count overflow")?;
        if count>MAX_PROVIDERS {return Err("UI STBL provider evidence exceeds bounded source budget".into());}
        let resolution=policy.resolve_key(key);
        touched.extend(resolution.candidates.iter().map(|c|c.provider.package_index));
        if resolution.state==EffectiveState::DeletedHighestPriority {deleted.push(key.to_string());}
        else {
            if matches!(resolution.state,EffectiveState::Missing|EffectiveState::InvalidProvider|EffectiveState::UnconfiguredProvider) {
                return Err(format!("UI STBL {key} source resolution is {:?}",resolution.state));
            }
            drop(resolution);
            charged=charged.checked_add(4096usize.saturating_add(count.saturating_mul(4096))).ok_or("UI STBL evidence budget overflow")?;
            // The resolver retains comparison payloads. Reserve their actual
            // cumulative bytes in addition to all parsed bank allocations.
            // The current read may temporarily hold compressed input or the
            // Vec being copied into Arc alongside its final payload buffer.
            resolver.max_bytes=BANK_BUDGET.saturating_sub(charged).saturating_sub(TABLE_BUDGET) as u64;
            let observation=resolver.get(key);check(cancel)?;
            peak_owned=peak_owned.max(charged.saturating_add(resolver.bytes as usize).saturating_add(TABLE_BUDGET));
            for candidate in &observation.candidates {
                if let Some(hash)=candidate.payload_sha256 {pins.push(pin(catalog,key,candidate.provider,hash)?);}
            }
            let (Some(provider),Some(hash),Some(raw))=(observation.selected,observation.payload_sha256,observation.bytes.as_ref()) else {
                return Err(observation.error.clone().unwrap_or_else(||format!("UI STBL {key} has no qualified winning payload")));
            };
            let charge=parse_charge(raw,cancel)?;
            if charged.checked_add(charge).and_then(|v|v.checked_add(resolver.bytes as usize)).is_none_or(|v|v>BANK_BUDGET) {
                return Err("UI string bank exceeds512MiB owned allocation/read budget".into());
            }
            charged+=charge;
            peak_owned=peak_owned.max(charged.saturating_add(resolver.bytes as usize));
            let source=pin(catalog,key,provider,hash)?;
            let table=StringTable::parse(raw.to_vec())?;check(cancel)?;
            entries=entries.checked_add(table.entries.len()).ok_or("UI STBL entry count overflow")?;
            raw_bytes=raw_bytes.checked_add(table.source_bytes.len()).ok_or("UI STBL aggregate byte overflow")?;
            tables.push(PinnedStringTable {pin:installed::SourcePin {provider_path:source.provider_path,key,ordinal:source.ordinal,index_sha256:source.index_sha256,payload_sha256:source.payload_sha256},table});
        }
        progress(&Progress{phase:"reading",completed:position+1,keys:keys.len(),elapsed_ms:start.elapsed().as_secs_f64()*1000.});
    }
    let compared_bytes=resolver.bytes;drop(resolver);check(cancel)?;
    if tables.is_empty() {return Err("UI string locale has no live scoped tables; empty bank is not fabricated".into());}
    progress(&Progress{phase:"indexing",completed:keys.len(),keys:keys.len(),elapsed_ms:start.elapsed().as_secs_f64()*1000.});
    let bank=Arc::new(StringBank::from_tables(tables));check(cancel)?;
    progress(&Progress{phase:"validating",completed:keys.len(),keys:keys.len(),elapsed_ms:start.elapsed().as_secs_f64()*1000.});
    if strict {for package in touched {catalog.packages.get(package).ok_or("UI string index disappeared")?.reader_cancellable(cancel).map_err(|e|e.to_string())?;check(cancel)?;}
    crate::library::verify_source_pins_in_catalog(&pins,catalog,cancel)?;
    policy.revalidate_scope(cancel).map_err(|e|e.to_string())?;}check(cancel)?;
    if catalog.authenticated_source_identity_cancellable(cancel).map_err(|e|e.to_string())?!=identity {return Err("UI string original source generation changed".into());}
    let receipt=serde_json::json!({"locale":locale,"locale_byte":locale_byte,"source_qualified":strict,"full_locale_namespace":true,
        "source_identity":identity.map(|v|crate::hash_string(&v)),"full_tgi_keys":keys.len(),"provider_locators":providers,"tables":bank.tables.len(),
        "entries":entries,"distinct_hashes":bank.distinct_hashes(),"raw_source_bytes":raw_bytes,"compared_payload_bytes":compared_bytes,
        "owned_allocation_upper_bound":peak_owned,"retained_allocation_upper_bound":charged.saturating_add(compared_bytes as usize),"transient_read_reserve":TABLE_BUDGET,"memory_budget":BANK_BUDGET,"per_table_budget":TABLE_BUDGET,
        "deleted_keys":deleted,"selected_pins":bank.source_pins(),"comparison_pins":pins,"conflict_policy":"strict source text/flag/UTF-8 lookup; no first-wins",
        "elapsed_ms":start.elapsed().as_secs_f64()*1000.});
    Ok(ScopedStrings{bank,receipt})
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest,Sha256};
    fn stbl(rows:&[(u32,&str)])->Vec<u8> {
        let mut raw=b"STBL\x05\0\0".to_vec();raw.extend((rows.len() as u64).to_le_bytes());raw.extend([0,0]);
        raw.extend(rows.iter().map(|(_,text)|text.len() as u32+1).sum::<u32>().to_le_bytes());
        for(hash,text)in rows {raw.extend(hash.to_le_bytes());raw.push(0);raw.extend((text.len() as u16).to_le_bytes());raw.extend(text.as_bytes());}raw
    }
    fn package(rows:&[(ResourceKey,Vec<u8>,bool)])->Vec<u8> {
        let mut raw=vec![0;96];raw[..4].copy_from_slice(b"DBPF");raw[4..8].copy_from_slice(&2u32.to_le_bytes());raw[8..12].copy_from_slice(&1u32.to_le_bytes());raw[36..40].copy_from_slice(&(rows.len() as u32).to_le_bytes());
        let mut index=0u32.to_le_bytes().to_vec();
        for(key,payload,deleted)in rows {
            let offset=raw.len() as u32;raw.extend(payload);
            for value in [key.type_id,key.group_id,(key.instance_id>>32) as u32,key.instance_id as u32,offset,0x80000000|payload.len() as u32,payload.len() as u32] {index.extend(value.to_le_bytes());}
            index.extend((if *deleted {0xffe0u16}else{0}).to_le_bytes());index.extend(1u16.to_le_bytes());
        }
        let offset=raw.len() as u32;raw[64..68].copy_from_slice(&offset.to_le_bytes());raw[44..48].copy_from_slice(&(index.len() as u32).to_le_bytes());raw.extend(index);raw
    }
    fn fixture()->(std::path::PathBuf,external_cas_scene::GameInstallScope,Catalog) {
        let root=std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.local/test-fixtures/ui-strings").join(format!("source-{}-{}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let client=root.join("Data/Client");std::fs::create_dir_all(&client).unwrap();let simulation=root.join("Data/Simulation");std::fs::create_dir_all(&simulation).unwrap();std::fs::write(simulation.join("Resource.cfg"),"").unwrap();
        std::fs::write(client.join("Resource.cfg"),"Priority 100\nPackedFile low.package\nPriority 200\nPackedFile high.package\n").unwrap();
        let k=|instance|ResourceKey::new(STBL_TYPE,0,instance);
        std::fs::write(client.join("low.package"),package(&[(k(1),stbl(&[(7,"outdated")]),false),(k(4),stbl(&[(9,"deleted source")]),false)])).unwrap();
        std::fs::write(client.join("high.package"),package(&[(k(1),stbl(&[(7,"Actual source é")]),false),(k(2),stbl(&[(8,"one")]),false),(k(3),stbl(&[(8,"two")]),false),(k(4),Vec::new(),true),(k((1u64<<56)|5),stbl(&[(7,"another locale")]),false)])).unwrap();
        let scope=external_cas_scene::GameInstallScope::discover(&root).unwrap();let catalog=Catalog::scan_roots(&scope.package_paths(),&AtomicBool::new(false),|_|{}).unwrap();(root,scope,catalog)
    }
    #[test]
    fn scoped_locale_winners_tombstones_raw_pins_and_conflicts_remain_exact() {
        let(_root,scope,catalog)=fixture();let policy=scope.prepare(&catalog).unwrap();let result=load(&catalog,&policy,"en_us",&AtomicBool::new(false),|_|{}).unwrap();
        assert_eq!(result.bank.lookup(7).unwrap(),"Actual source é");assert!(result.bank.lookup(8).is_err());assert!(result.bank.lookup(9).is_err());
        assert_eq!(result.bank.tables.len(),3);assert_eq!(result.receipt["full_tgi_keys"],4);assert_eq!(result.receipt["deleted_keys"].as_array().unwrap().len(),1);
        for table in &result.bank.tables {assert_eq!(crate::hash_string(&Sha256::digest(&table.table.source_bytes)),table.pin.payload_sha256);assert_eq!(table.pin.key.instance_id>>56,0);}
        assert!(load(&catalog,&policy,"unqualified_locale",&AtomicBool::new(false),|_|{}).is_err());
    }
    #[test]
    fn cancelled_foreign_and_late_mutated_sources_never_publish_a_bank() {
        let(root,scope,catalog)=fixture();let policy=scope.prepare(&catalog).unwrap();let cancel=AtomicBool::new(false);
        assert!(load(&catalog,&policy,"en_us",&AtomicBool::new(true),|_|{}).is_err());assert!(load(&Catalog::default(),&policy,"en_us",&cancel,|_|{}).is_err());
        let path=root.join("Data/Client/high.package");let mut changed=false;
        assert!(load(&catalog,&policy,"en_us",&cancel,|progress|{
            if progress.phase=="validating" && !changed {let time=std::fs::metadata(&path).unwrap().modified().unwrap();let mut raw=std::fs::read(&path).unwrap();raw[96+28]^=1;std::fs::write(&path,raw).unwrap();std::fs::File::options().write(true).open(&path).unwrap().set_times(std::fs::FileTimes::new().set_modified(time)).unwrap();changed=true;}
        }).is_err());
    }
    #[test]
    fn table_preflight_bounds_source_counts_extents_and_cancellation_before_decode() {
        let cancel=AtomicBool::new(false);let raw=stbl(&[(1,"text")]);assert!(parse_charge(&raw,&cancel).unwrap()>raw.len());
        let mut bad=raw.clone();bad[7..15].copy_from_slice(&u64::MAX.to_le_bytes());assert!(parse_charge(&bad,&cancel).is_err());
        assert!(parse_charge(&raw[..raw.len()-1],&cancel).is_err());assert!(parse_charge(&raw,&AtomicBool::new(true)).is_err());
    }
    #[test]
    #[ignore="Requires explicit copied schema5 catalog and private packet/output paths; reads only selected locale STBL"]
    fn actual_scoped_english_bank_covers_all_contextual_trait_titles() {
        let cancel=AtomicBool::new(false);let db=std::path::PathBuf::from(std::env::var_os("EXTERNAL_CAS_TEST_STRINGS_DB").expect("explicit private copied schema5DB"));
        let connection=rusqlite::Connection::open_with_flags(&db,rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();assert_eq!(connection.pragma_query_value(None,"user_version",|row|row.get::<_,i64>(0)).unwrap(),5,"do not migrate originalschema4proof");drop(connection);
        let game=std::path::PathBuf::from(std::env::var_os("EXTERNAL_CAS_TEST_STRINGS_GAME").expect("explicit game root"));
        let packet=std::path::PathBuf::from(std::env::var_os("EXTERNAL_CAS_TEST_STRINGS_PACKET").expect("actual source-native contextual packet"));
        let output=std::path::PathBuf::from(std::env::var_os("EXTERNAL_CAS_TEST_STRINGS_OUTPUT").expect("new private output"));std::fs::create_dir(&output).unwrap();
        let scope=external_cas_scene::GameInstallScope::discover(&game).unwrap();let cache=external_cas_catalog_cache::CatalogCache::open(db).unwrap();let catalog=cache.try_load_resource_catalog(&scope.package_paths(),&cancel,|_|{}).unwrap().unwrap();let policy=scope.prepare(&catalog).unwrap();
        let result=load(&catalog,&policy,"en_us",&cancel,|progress|{if progress.completed%10==0 {eprintln!("Strings {} {}/{} {:.1}ms",progress.phase,progress.completed,progress.keys,progress.elapsed_ms);}}).unwrap();
        let source:serde_json::Value=serde_json::from_slice(&std::fs::read(packet).unwrap()).unwrap();let groups=source["packet"]["groups"].as_object().unwrap();let mut coverage=Vec::new();let mut missing=Vec::new();
        for (group,records) in groups {let records=records.as_array().unwrap();let mut rows=Vec::new();for record in records {let hash=record["title"]["hash"].as_f64().unwrap() as u32;match external_cas_source_ui::localization::resolve_unformatted_text(&result.bank,hash,1,0) {Ok(text)=>{assert_eq!(text,result.bank.lookup(hash).unwrap());rows.push(serde_json::json!({"id":record["id"],"hash":hash,"text":text,"unused_token_count":1,"flags":0,"qualified_literal_formatter":true}));},Err(error)=>missing.push(serde_json::json!({"group":group,"id":record["id"],"hash":hash,"issue":error}))}}coverage.push(serde_json::json!({"group":group,"records":records.len(),"resolved":rows}));}
        std::fs::write(output.join("report.json"),serde_json::to_vec_pretty(&serde_json::json!({"private":true,"game_contacted":false,"receipt":result.receipt,"title_coverage":coverage,"missing_titles":missing})).unwrap()).unwrap();
        assert!(missing.is_empty(),"actual scoped bank failed strict title coverage; receipt preserved");
    }
}
