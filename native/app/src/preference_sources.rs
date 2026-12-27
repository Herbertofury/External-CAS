// SPDX-License-Identifier: GPL-3.0-or-later
//! Resolve the exact source dependency closure for the original preference DTO.
//! The enclosing source worker performs its final complete scope/token guard.
use external_cas_assets::{Catalog,ReadLimits};
use external_cas_character::ResourceResolver;
use external_cas_scene::ScopePolicy;
use external_cas_source_ui::{preferences,static_data::TropesResource};
use std::{collections::{BTreeMap,BTreeSet},sync::atomic::{AtomicBool,Ordering},time::Instant};
pub(crate) struct Loaded {pub snapshot:preferences::PreferenceSnapshot,pub receipt:serde_json::Value}
pub(crate) fn load(catalog:&Catalog,policy:&ScopePolicy<'_>,cancel:&AtomicBool)->Result<Loaded,String>{
    if !policy.catalog_matches(catalog)||!policy.coverage.unindexed_paths.is_empty()||policy.coverage.unqualified_config_directives!=0 {
        return Err("Preference tuning source scope is incomplete or foreign".into());
    }
    let check=||if cancel.load(Ordering::Relaxed){Err("Preference tuning loading cancelled".to_owned())}else{Ok(())};
    check()?;let start=Instant::now();
    let identity=catalog.authenticated_source_identity_cancellable(cancel).map_err(|error|error.to_string())?;
    let choices=BTreeMap::new();
    let mut resolver=ResourceResolver::new(catalog,Some(policy),&choices,ReadLimits{max_resource_bytes:16*1024*1024},64*1024*1024,cancel);
    let mut resources=Vec::new();let mut seen=BTreeSet::new();let mut pins=Vec::new();let mut owned=16*1024*1024usize;
    loop {
        check()?;
        let required=preferences::required_keys(&resources)?;
        let missing=required.into_iter().filter(|key|!seen.contains(key)).collect::<Vec<_>>();
        if missing.is_empty(){break;}
        if seen.len().saturating_add(missing.len())>4096{return Err("Preference dependency closure exceeds bounded source count".into());}
        for key in missing {
            check()?;
            if key.type_id!=0x545ac67a || ![preferences::GLOBAL_KEY.group_id,preferences::GROUP_GROUP,preferences::CATEGORY_GROUP].contains(&key.group_id){
                return Err("Preference dependency has an unqualified resource type/group".into());
            }
            if catalog.provider_count(key,cancel).map_err(|error|error.to_string())?>4096{return Err("Preference provider evidence exceeds source budget".into());}
            let observation=resolver.get(key);check()?;
            let (Some(provider),Some(hash),Some(raw))=(observation.selected,observation.payload_sha256,observation.bytes.as_ref())else{
                return Err(observation.error.clone().unwrap_or_else(||format!("Preference source {key} is unresolved")));
            };
            for candidate in &observation.candidates {
                if let Some(hash)=candidate.payload_sha256 {
                    let (package,entry)=catalog.provider(candidate.provider).ok_or("Preference comparison locator disappeared")?;
                    if entry.key!=key||entry.deleted(){return Err("Preference comparison identity differs".into());}
                    owned=owned.checked_add(package.path.as_os_str().len().saturating_mul(8)+4096)
                        .filter(|value|*value<=256*1024*1024).ok_or("Preference source evidence heap budget exceeded")?;
                    if pins.len()>=65536{return Err("Preference source evidence count exceeds budget".into());}
                    pins.push(crate::library::SourcePin{key:key.to_string(),provider_path:package.path.clone(),ordinal:entry.ordinal,
                        index_sha256:crate::hash_string(&package.index_sha256),payload_sha256:crate::hash_string(&hash)});
                }
            }
            let (package,entry)=catalog.provider(provider).ok_or("Preference winning locator disappeared")?;
            if entry.key!=key||entry.deleted(){return Err("Preference winning identity differs".into());}
            // Include raw duplication and the actor's later independent
            // reconstruction before admitting source-declared allocations.
            let remaining=(256*1024*1024usize).checked_sub(owned).ok_or("Preference source heap budget")?/2;
            let (document,charge)=external_cas_room::parse_simdata_with_budget_and_usage(raw,cancel,remaining)?;
            owned=owned.checked_add(charge.saturating_mul(2)).and_then(|value|value.checked_add(raw.len().saturating_mul(3)+4096))
                .filter(|value|*value<=256*1024*1024).ok_or("Preference source heap budget exceeded")?;
            resources.push(TropesResource{pin:external_cas_fidelity::installed::SourcePin{key,provider_path:package.path.clone(),ordinal:entry.ordinal,
                index_sha256:crate::hash_string(&package.index_sha256),payload_sha256:crate::hash_string(&hash)},original_bytes:raw.to_vec(),document});
            seen.insert(key);
        }
    }
    drop(resolver);check()?;
    crate::library::verify_source_pins_in_catalog(&pins,catalog,cancel)?;
    if catalog.authenticated_source_identity_cancellable(cancel).map_err(|error|error.to_string())?!=identity{return Err("Preference source generation changed".into());}
    let snapshot=preferences::PreferenceSnapshot::from_resources(resources)?;check()?;
    let receipt=serde_json::json!({"resources":snapshot.resources.len(),"source_pins":snapshot.source_pins(),"comparison_pins":pins,
        "issues":snapshot.issues,"source_identity":identity.map(|value|crate::hash_string(&value)),"owned_heap_upper_bound":owned,
        "heap_budget":256*1024*1024usize,"elapsed_ms":start.elapsed().as_secs_f64()*1000.});
    Ok(Loaded{snapshot,receipt})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore="Requires explicit private schema5 catalog, installed game and new output directory"]
    fn actual_selected_preference_dependency_closure_exports_originals(){
        let db=std::path::PathBuf::from(std::env::var_os("EXTERNAL_CAS_TEST_PREFERENCES_CATALOG").expect("explicit private schema5 catalog"));
        let read=rusqlite::Connection::open_with_flags(&db,rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        assert_eq!(read.pragma_query_value(None,"user_version",|row|row.get::<_,i64>(0)).unwrap(),5,"never migrate original schema4 proof");drop(read);
        let game=std::path::PathBuf::from(std::env::var_os("EXTERNAL_CAS_TEST_PREFERENCES_GAME").expect("explicit authorized game root"));
        let output=std::path::PathBuf::from(std::env::var_os("EXTERNAL_CAS_TEST_PREFERENCES_OUTPUT").expect("new private output path"));
        assert!(output.is_absolute()&&!output.starts_with(&game));std::fs::create_dir(&output).unwrap();
        let cancel=AtomicBool::new(false);let scope=external_cas_scene::GameInstallScope::discover(&game).unwrap();
        let cache=external_cas_catalog_cache::CatalogCache::open(db).unwrap();
        let catalog=cache.try_load_resource_catalog(&scope.package_paths(),&cancel,|_|{}).unwrap().unwrap();
        let policy=scope.prepare(&catalog).unwrap();let loaded=load(&catalog,&policy,&cancel).unwrap();
        policy.revalidate_scope(&cancel).unwrap();
        let mut resources=Vec::new();
        for resource in &loaded.snapshot.resources {
            let file=format!("{}.bin",resource.pin.key.to_string().replace(':',"-"));
            std::fs::write(output.join(&file),&resource.original_bytes).unwrap();
            resources.push(serde_json::json!({"pin":resource.pin,"raw_file":file}));
        }
        std::fs::write(output.join("sources.json"),serde_json::to_vec_pretty(&serde_json::json!({"private":true,"resources":resources,"receipt":loaded.receipt,
            "packet":crate::sim_info_ui::json(&loaded.snapshot.payload),"game_contacted":false,"full_cas_accepted":false})).unwrap()).unwrap();
    }
}
