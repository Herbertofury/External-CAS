// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use sha2::{Digest, Sha256};
use std::io::Write;
#[cfg(windows)]
fn rewrite_payload_restore_time(path:&Path) {
    let modified=std::fs::metadata(path).unwrap().modified().unwrap();
    let mut bytes=std::fs::read(path).unwrap();bytes[96]^=1;std::fs::write(path,bytes).unwrap();
    std::fs::File::options().write(true).open(path).unwrap().set_times(std::fs::FileTimes::new().set_modified(modified)).unwrap();
}
#[test]
fn metadata_epoch_legacy_null_and_future_identity_reparse_without_erasing_rows() {
    let dir=tempfile::tempdir().unwrap();let (package,rows)=source(&dir.path().join("own.package"),1);let cancel=AtomicBool::new(false);
    let epoch=MetadataSourceEpoch::capture(&package,&cancel).unwrap();let mut cache=CatalogCache::open(dir.path().join("cache.sqlite")).unwrap();
    cache.store_package_bound_with_progress(&package,&rows,&[],&epoch,&cancel,|_|{}).unwrap();
    cache.bind_scope("original",&[package.fingerprint()],&cancel).unwrap();
    let before:String=cache.connection.query_row("SELECT casp_json FROM part",[],|row|row.get(0)).unwrap();
    cache.connection.execute("UPDATE package SET source_identity_json=NULL",[]).unwrap();
    assert!(cache.load_package(&package,&cancel).unwrap().is_none());
    assert!(cache.bind_scope("must-not-bind",&[package.fingerprint()],&cancel).is_err());
    assert!(cache.search_scoped("original","",None,0,10,&cancel).is_err());
    assert!(cache.search("",None,0,10,&cancel).unwrap().is_empty());
    assert_eq!(cache.connection.query_row("SELECT casp_json FROM part",[],|row|row.get::<_,String>(0)).unwrap(),before);
    cache.connection.execute("UPDATE package SET source_identity_json=?1",[r#"{"format":999,"token":null}"#]).unwrap();
    assert!(cache.load_package(&package,&cancel).unwrap().is_none());
    assert_eq!(cache.connection.query_row("SELECT casp_json FROM part",[],|row|row.get::<_,String>(0)).unwrap(),before);
    cache.store_package_bound_with_progress(&package,&rows,&[],&epoch,&cancel,|_|{}).unwrap();
    assert!(cache.load_package(&package,&cancel).unwrap().is_some());
}
#[cfg(windows)]
#[test]
fn metadata_epoch_rejects_restored_timestamp_rewrite_and_stale_legacy_payloads() {
    let dir=tempfile::tempdir().unwrap();let path=dir.path().join("own.package");let (package,rows)=source(&path,1);let cancel=AtomicBool::new(false);
    let epoch=MetadataSourceEpoch::capture(&package,&cancel).unwrap();assert!(epoch.has_change_token());
    let mut cache=CatalogCache::open(dir.path().join("cache.sqlite")).unwrap();
    cache.store_package_bound_with_progress(&package,&rows,&[],&epoch,&cancel,|_|{}).unwrap();
    let before:(String,String)=cache.connection.query_row("SELECT casp_json,source_identity_json FROM part JOIN package ON part.package_id=package.id",[],|row|Ok((row.get(0)?,row.get(1)?))).unwrap();
    rewrite_payload_restore_time(&path);
    let current=PackageIndex::open(&path).unwrap();
    assert_eq!(scope::fingerprint_signature(&package.fingerprint()),scope::fingerprint_signature(&current.fingerprint()),"legacy fingerprint alone cannot detect this rewrite");
    assert!(cache.load_package(&current,&cancel).unwrap().is_none());
    assert!(cache.store_package_bound_with_progress(&current,&rows,&[],&epoch,&cancel,|_|{}).is_err());
    assert!(cache.store_package(&current,&rows,&[],&cancel).is_err(),"legacy store cannot bind stale row SHA to a newer token");
    assert_eq!(cache.connection.query_row("SELECT casp_json,source_identity_json FROM part JOIN package ON part.package_id=package.id",[],|row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?))).unwrap(),before);
}
#[cfg(windows)]
#[test]
fn metadata_epoch_refuses_unflushed_writer_and_bound_commit_holds_lease() {
    let dir=tempfile::tempdir().unwrap();let (package,rows)=source(&dir.path().join("own.package"),1);let cancel=AtomicBool::new(false);
    let epoch=MetadataSourceEpoch::capture(&package,&cancel).unwrap();let mut cache=CatalogCache::open(dir.path().join("cache.sqlite")).unwrap();
    cache.store_package_bound_with_progress(&package,&rows,&[],&epoch,&cancel,|_|{assert!(OpenOptions::new().write(true).open(&package.path).is_err());}).unwrap();
    let writer=OpenOptions::new().write(true).open(&package.path).unwrap();
    assert!(MetadataSourceEpoch::capture(&package,&cancel).is_err());
    assert!(epoch.validate_source(&package,&cancel).is_err());
    assert!(cache.load_package(&package,&cancel).is_err());
    assert!(cache.store_package_bound_with_progress(&package,&rows,&[],&epoch,&cancel,|_|{}).is_err());
    drop(writer);
    assert!(cache.load_package(&package,&cancel).unwrap().is_some());
    assert!(matches!(cache.store_package_bound_with_progress(&package,&rows,&[],&epoch,&cancel,|_|cancel.store(true,Ordering::Relaxed)),Err(Error::Cancelled)));
    cancel.store(false,Ordering::Relaxed);assert!(cache.load_package(&package,&cancel).unwrap().is_some());
}
#[cfg(windows)]
#[test]
fn metadata_epoch_batch_keeps_every_original_source_identity() {
    let dir=tempfile::tempdir().unwrap();let (a,rows_a)=source(&dir.path().join("a.package"),1);let (b,rows_b)=source(&dir.path().join("b.package"),1);let cancel=AtomicBool::new(false);
    let ae=MetadataSourceEpoch::capture(&a,&cancel).unwrap();let be=MetadataSourceEpoch::capture(&b,&cancel).unwrap();let mut cache=CatalogCache::open(dir.path().join("cache.sqlite")).unwrap();
    let updates=[BoundCachePackageUpdate{package:&a,rows:&rows_a,unsupported:&[],epoch:&ae},BoundCachePackageUpdate{package:&b,rows:&rows_b,unsupported:&[],epoch:&be}];
    cache.store_packages_bound_with_progress(&updates,CacheBatchLimits::default(),&cancel,|_|{
        assert!(OpenOptions::new().write(true).open(&a.path).is_err());assert!(OpenOptions::new().write(true).open(&b.path).is_err());
    }).unwrap();
    let original_a:String=cache.connection.query_row("SELECT source_identity_json FROM package WHERE path_key=?1",[path_key(&a.path)],|row|row.get(0)).unwrap();
    rewrite_payload_restore_time(&b.path);
    assert!(cache.store_packages_bound_with_progress(&updates,CacheBatchLimits::default(),&cancel,|_|{}).is_err());
    assert_eq!(cache.connection.query_row("SELECT source_identity_json FROM package WHERE path_key=?1",[path_key(&a.path)],|row|row.get::<_,String>(0)).unwrap(),original_a);
    assert!(cache.load_package(&a,&cancel).unwrap().is_some());assert!(cache.load_package(&PackageIndex::open(&b.path).unwrap(),&cancel).unwrap().is_none());
}
fn part(name: &str, body_type: u32) -> CasPart {
    serde_json::from_value(serde_json::json!({
        "version":52,"name":name,"sort_priority":1.5,"swatch_order":7,"outfit_id":0x80000000u32,"material_hash":123,"flags1":255,"flags2":128,"layer_id":65535,"compatibility":{"exclude_part_flags":[1,0,0xffffffffu64],"exclude_modifier_region_flags":0xffffffffu64,"opposite_gender_part":0xfedcba9876543210u64,"fallback_part":0,"lod_count":1},"color_sliders":{"opacity":{"minimum":{"bits":0},"step":{"bits":1028443341}},"hue":{"minimum":{"bits":3204448256u32},"maximum":{"bits":1056964608},"step":{"bits":1028443341}},"saturation":{"minimum":{"bits":3204448256u32},"maximum":{"bits":1056964608},"step":{"bits":1028443341}},"brightness":{"minimum":{"bits":3204448256u32},"maximum":{"bits":1056964608},"step":{"bits":1028443341}}},
        "tags":[[65535,0xffffffffu32],[1,1],[1,1]],"price":0xffffffffu32,"title_key":13,"description_key":14,"create_description_key":15,"texture_space":2,"body_type":body_type,"body_sub_type":19,"shared_uv_space":0,
        "age":255,"gender":32,"age_gender_reserved":65535,"species":1,"pack_id":23,"pack_flags":128,"colors":[0xffffffffu32,0],"occult_mask":0xffffffffu32,"sort_layer":-5,"composition_method":3,
        "references":[{"type_id":CASP,"group_id":0x80000000u32,"instance_id":0xfedcba9876543210u64}],"roles":[{"role":"parent","table_index":0,"lod":null,"key":{"type_id":CASP,"group_id":0x80000000u32,"instance_id":0xfedcba9876543210u64}}],"diffuse":null,"normal":null,"specular":null,"lod0_meshes":[],"region_overrides":[]
    })).unwrap()
}
#[test]
fn formerly_rejected_unknown2_zero_reparses_only_eligible_cached_statuses() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("source.package");
    let (_, rows) = source(&path, 1);
    let mut bytes = std::fs::read(&path).unwrap();
    let index = u32::from_le_bytes(bytes[64..68].try_into().unwrap()) as usize;
    let size_at = index + 4 + 5 * 4;
    let size = u32::from_le_bytes(bytes[size_at..size_at + 4].try_into().unwrap());
    bytes[size_at..size_at + 4].copy_from_slice(&(size | 0x80000000).to_le_bytes());
    bytes.extend([0, 0, 0, 0]); // compression raw; Unknown2 zero.
    bytes[44..48].copy_from_slice(&36u32.to_le_bytes());
    std::fs::write(&path, bytes).unwrap();
    let package = PackageIndex::open(&path).unwrap();
    let mut cache = CatalogCache::open(temp.path().join("cache.sqlite")).unwrap();
    let cancel = AtomicBool::new(false);
    let old = CachedUnsupported {entry_index: 0, message: "Unsupported asset: storage marker 0x0000".into()};
    cache.store_package(&package, &[], &[old.clone()], &cancel).unwrap();
    assert!(cache.load_package(&package, &cancel).unwrap().is_none());
    let retained: String = cache.connection.query_row("SELECT message FROM unsupported", [], |r| r.get(0)).unwrap();
    assert_eq!(retained, old.message);
    let other = CachedUnsupported {entry_index: 0, message: "Unsupported asset: future CASP version".into()};
    cache.store_package(&package, &[], &[other.clone()], &cancel).unwrap();
    assert_eq!(cache.load_package(&package, &cancel).unwrap().unwrap().unsupported, vec![other]);
    cache.store_package(&package, &rows, &[], &cancel).unwrap();
    assert_eq!(cache.load_package(&package, &cancel).unwrap().unwrap().rows.len(), 1);
}

#[test]
fn old_generic_refpack_header_reparses_once_without_erasing_previous_status() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("source.package");
    let (raw_package, _) = source(&path, 1);
    let mut cache = CatalogCache::open(temp.path().join("cache.sqlite")).unwrap();
    let cancel = AtomicBool::new(false);
    let old = CachedUnsupported { entry_index: 0, message: "Unsupported asset: RefPack header".into() };
    cache.store_package(&raw_package, &[], &[old.clone()], &cancel).unwrap();
    assert!(cache.load_package(&raw_package, &cancel).unwrap().is_some());
    let mut bytes = std::fs::read(&path).unwrap();
    let index = u32::from_le_bytes(bytes[64..68].try_into().unwrap()) as usize;
    let size_at = index + 4 + 5 * 4;
    let size = u32::from_le_bytes(bytes[size_at..size_at + 4].try_into().unwrap());
    bytes[size_at..size_at + 4].copy_from_slice(&(size | 0x80000000).to_le_bytes());
    bytes.extend([0xff, 0xff, 1, 0]);
    bytes[44..48].copy_from_slice(&36u32.to_le_bytes());
    std::fs::write(&path, bytes).unwrap();
    let package = PackageIndex::open(&path).unwrap();
    cache.store_package(&package, &[], &[old.clone()], &cancel).unwrap();
    assert!(cache.load_package(&package, &cancel).unwrap().is_none());
    let retained: String = cache.connection.query_row("SELECT message FROM unsupported", [], |r| r.get(0)).unwrap();
    assert_eq!(retained, old.message);
    let still_unsupported = CachedUnsupported { entry_index: 0, message: "Unsupported asset: RefPack header 0x51fb".into() };
    cache.store_package(&package, &[], &[still_unsupported.clone()], &cancel).unwrap();
    assert_eq!(cache.load_package(&package, &cancel).unwrap().unwrap().unsupported, vec![still_unsupported]);
}

#[test]
fn older_metadata_missing_compatibility_is_a_miss_without_destroying_previous_cache() {
    let temp = tempfile::tempdir().unwrap();
    let (package, rows) = source(&temp.path().join("original.package"), 1);
    let mut cache = CatalogCache::open(temp.path().join("cache.sqlite")).unwrap();
    let cancel = AtomicBool::new(false);
    cache.store_package(&package, &rows, &[], &cancel).unwrap();
    let original: String = cache
        .connection
        .query_row("SELECT casp_json FROM part", [], |r| r.get(0))
        .unwrap();
    let mut older: serde_json::Value = serde_json::from_str(&original).unwrap();
    older.as_object_mut().unwrap().remove("compatibility");
    let older = serde_json::to_string(&older).unwrap();
    cache
        .connection
        .execute("UPDATE part SET casp_json=?1", [&older])
        .unwrap();
    assert!(cache.load_package(&package, &cancel).unwrap().is_none());
    let retained: String = cache
        .connection
        .query_row("SELECT casp_json FROM part", [], |r| r.get(0))
        .unwrap();
    assert_eq!(retained, older);
    cache.store_package(&package, &rows, &[], &cancel).unwrap();
    let current = cache.load_package(&package, &cancel).unwrap().unwrap();
    assert!(current.rows[0].casp.compatibility.is_some());
}
#[test]
fn older_slider_metadata_reparses_only_versions_with_a_source_color_block() {
    let temp = tempfile::tempdir().unwrap();
    let (package, mut rows) = source(&temp.path().join("original.package"), 1);
    let mut cache = CatalogCache::open(temp.path().join("cache.sqlite")).unwrap();
    let cancel = AtomicBool::new(false);
    cache.store_package(&package, &rows, &[], &cancel).unwrap();
    let original: String = cache
        .connection
        .query_row("SELECT casp_json FROM part", [], |r| r.get(0))
        .unwrap();
    let mut older: serde_json::Value = serde_json::from_str(&original).unwrap();
    older.as_object_mut().unwrap().remove("color_sliders");
    let older = serde_json::to_string(&older).unwrap();
    cache
        .connection
        .execute("UPDATE part SET casp_json=?1", [&older])
        .unwrap();
    assert!(cache.load_package(&package, &cancel).unwrap().is_none());
    rows[0].casp.version = 43;
    rows[0].casp.color_sliders = None;
    cache.store_package(&package, &rows, &[], &cancel).unwrap();
    assert!(cache.load_package(&package, &cancel).unwrap().is_some());
}
#[test]
fn older_shared_uv_metadata_reparses_only_v27_plus_and_keeps_complete_previous_cache() {
    let temp=tempfile::tempdir().unwrap();
    let (package,mut rows)=source(&temp.path().join("original.package"),1);
    let mut cache=CatalogCache::open(temp.path().join("cache.sqlite")).unwrap();
    let cancel=AtomicBool::new(false);
    rows[0].casp.version=27;rows[0].casp.shared_uv_space=Some(0);
    cache.store_package(&package,&rows,&[],&cancel).unwrap();
    assert!(cache.load_package(&package,&cancel).unwrap().is_some());
    let original:String=cache.connection.query_row("SELECT casp_json FROM part",[],|r|r.get(0)).unwrap();
    let mut older:serde_json::Value=serde_json::from_str(&original).unwrap();
    older.as_object_mut().unwrap().remove("shared_uv_space");
    let old_text=serde_json::to_string(&older).unwrap();
    cache.connection.execute("UPDATE part SET casp_json=?1",[&old_text]).unwrap();
    assert!(cache.load_package(&package,&cancel).unwrap().is_none());
    let retained:String=cache.connection.query_row("SELECT casp_json FROM part",[],|r|r.get(0)).unwrap();
    assert_eq!(retained,old_text);
    rows[0].casp.version=26;rows[0].casp.shared_uv_space=None;
    cache.store_package(&package,&rows,&[],&cancel).unwrap();
    let loaded=cache.load_package(&package,&cancel).unwrap().unwrap();
    assert_eq!(loaded.rows[0].casp.shared_uv_space,None);
    assert_eq!(loaded.rows[0].casp.effective_shared_uv_body_type(),Some(rows[0].casp.body_type));
}

#[test]
fn old_region_override_metadata_reparses_without_publishing_inferred_empty() {
    let temp=tempfile::tempdir().unwrap();
    let (package,rows)=source(&temp.path().join("original.package"),1);
    let mut cache=CatalogCache::open(temp.path().join("cache.sqlite")).unwrap();
    let cancel=AtomicBool::new(false);
    cache.store_package(&package,&rows,&[],&cancel).unwrap();
    assert!(cache.load_package(&package,&cancel).unwrap().is_some());
    let original:String=cache.connection.query_row("SELECT casp_json FROM part",[],|r|r.get(0)).unwrap();
    let mut old:serde_json::Value=serde_json::from_str(&original).unwrap();
    old.as_object_mut().unwrap().remove("region_overrides");let old_text=serde_json::to_string(&old).unwrap();
    cache.connection.execute("UPDATE part SET casp_json=?1",[&old_text]).unwrap();
    assert!(cache.load_package(&package,&cancel).unwrap().is_none());
    let retained:String=cache.connection.query_row("SELECT casp_json FROM part",[],|r|r.get(0)).unwrap();assert_eq!(retained,old_text);
    cache.store_package(&package,&rows,&[],&cancel).unwrap();
    assert_eq!(cache.load_package(&package,&cancel).unwrap().unwrap().rows[0].casp.region_overrides.as_ref().unwrap().len(),0);
}
#[test]
fn optional_page_cache_target_is_per_connection_and_preserves_full_durability_and_metadata() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("cache.sqlite");
    let (package, rows) = source(&temp.path().join("source.package"), 2);
    let mut cache = CatalogCache::open(&path).unwrap();
    assert_eq!(
        cache
            .connection
            .pragma_query_value(None, "cache_size", |r| r.get::<_, i64>(0))
            .unwrap(),
        -2000
    );
    cache.set_page_cache_budget_kib(65536).unwrap();
    assert!(cache.set_page_cache_budget_kib(0).is_err());
    assert_eq!(
        cache
            .connection
            .pragma_query_value(None, "cache_size", |r| r.get::<_, i64>(0))
            .unwrap(),
        -65536
    );
    assert_eq!(
        cache
            .connection
            .pragma_query_value(None, "synchronous", |r| r.get::<_, i32>(0))
            .unwrap(),
        2
    );
    assert_eq!(
        cache
            .connection
            .pragma_query_value(None, "journal_mode", |r| r.get::<_, String>(0))
            .unwrap(),
        "wal"
    );
    let cancel = AtomicBool::new(false);
    cache.store_package(&package, &rows, &[], &cancel).unwrap();
    let other = CatalogCache::open(&path).unwrap();
    assert_ne!(
        other
            .connection
            .pragma_query_value(None, "cache_size", |r| r.get::<_, i64>(0))
            .unwrap(),
        -65536
    );
    assert_eq!(
        other.load_package(&package, &cancel).unwrap().unwrap().rows[0].payload_sha256,
        rows[0].payload_sha256
    );
}

#[test]
fn large_gram_publication_preserves_every_posting_and_part_order() {
    let root = tempfile::tempdir().unwrap();
    let (package, mut rows) = source(&root.path().join("source.package"), 3);
    for (entry_index, row) in rows.iter_mut().enumerate() {
        let long_unicode = (0..512)
            .map(|offset| char::from_u32(0x4e00 + (entry_index * 512 + offset) as u32).unwrap())
            .collect::<String>();
        row.casp.name.push_str(&long_unicode);
    }
    let source_label = package
        .path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let expected_grams: usize = rows
        .iter()
        .map(|row| {
            let entry = &package.entries[row.entry_index];
            trigrams(&format!("{} {} {}", row.casp.name, source_label, entry.key).to_lowercase())
                .len()
        })
        .sum();
    assert!(expected_grams > 800, "fixture must cross multiple SQL batches");

    let cancel = AtomicBool::new(false);
    let mut cache = CatalogCache::open(root.path().join("cache.sqlite")).unwrap();
    cache.store_package(&package, &rows, &[], &cancel).unwrap();
    let actual_grams: i64 = cache
        .connection
        .query_row("SELECT count(*) FROM gram", [], |row| row.get(0))
        .unwrap();
    assert_eq!(actual_grams as usize, expected_grams);

    let loaded = cache.load_package(&package, &cancel).unwrap().unwrap();
    assert_eq!(loaded.rows.len(), rows.len());
    for (expected, actual) in rows.iter().zip(loaded.rows) {
        assert_eq!(actual.entry_index, expected.entry_index);
        assert_eq!(actual.payload_sha256, expected.payload_sha256);
        assert_eq!(
            serde_json::to_value(actual.casp).unwrap(),
            serde_json::to_value(&expected.casp).unwrap()
        );
    }
}

#[test]
fn bounded_batch_matches_individual_metadata_pins_statuses_duplicate_keys_and_search() {
    let root = tempfile::tempdir().unwrap();
    let (a, rows_a) = source(&root.path().join("first.package"), 3);
    let (b, mut rows_b) = source(&root.path().join("second.package"), 3);
    let status = CachedUnsupported {
        entry_index: rows_b.pop().unwrap().entry_index,
        message: "preserved unsupported fixture".into(),
    };
    let statuses = [status];
    let cancel = AtomicBool::new(false);
    let mut individual = CatalogCache::open(root.path().join("individual.sqlite")).unwrap();
    individual.store_package(&a, &rows_a, &[], &cancel).unwrap();
    individual
        .store_package(&b, &rows_b, &statuses, &cancel)
        .unwrap();
    let mut batch = CatalogCache::open(root.path().join("batch.sqlite")).unwrap();
    let timing = batch
        .store_packages_with_progress(
            &[
                CachePackageUpdate {
                    package: &a,
                    rows: &rows_a,
                    unsupported: &[],
                },
                CachePackageUpdate {
                    package: &b,
                    rows: &rows_b,
                    unsupported: &statuses,
                },
            ],
            CacheBatchLimits::default(),
            &cancel,
            |_| {},
        )
        .unwrap();
    assert_eq!(timing.packages, 2);
    assert_eq!(timing.parts, 6);
    for package in [&a, &b] {
        let expected = individual.load_package(package, &cancel).unwrap().unwrap();
        let actual = batch.load_package(package, &cancel).unwrap().unwrap();
        assert_eq!(actual.unsupported, expected.unsupported);
        for (actual, expected) in actual.rows.iter().zip(expected.rows) {
            assert_eq!(actual.entry_index, expected.entry_index);
            assert_eq!(actual.payload_sha256, expected.payload_sha256);
            assert_eq!(
                serde_json::to_value(&actual.casp).unwrap(),
                serde_json::to_value(&expected.casp).unwrap()
            );
        }
    }
    batch
        .bind_scope("both", &[a.fingerprint(), b.fingerprint()], &cancel)
        .unwrap();
    let hits = batch
        .search_scoped("both", "", None, 0, 100, &cancel)
        .unwrap();
    assert_eq!(hits.len(), 5);
    assert_eq!(hits.iter().filter(|h| h.key == a.entries[0].key).count(), 2);
}
#[test]
fn failed_cancelled_and_overbudget_batch_keep_every_previous_package_complete() {
    let root = tempfile::tempdir().unwrap();
    let (a, old_a) = source(&root.path().join("first.package"), 2);
    let (b, old_b) = source(&root.path().join("second.package"), 2);
    let cancel = AtomicBool::new(false);
    let mut cache = CatalogCache::open(root.path().join("batch.sqlite")).unwrap();
    cache.store_package(&a, &old_a, &[], &cancel).unwrap();
    cache.store_package(&b, &old_b, &[], &cancel).unwrap();
    let mut next_a = old_a.clone();
    next_a[0].casp.name = "new cache metadata".into();
    let mut next_b = old_b.clone();
    next_b[0].casp.name = "fail batch fixture".into();
    let updates = [
        CachePackageUpdate {
            package: &a,
            rows: &next_a,
            unsupported: &[],
        },
        CachePackageUpdate {
            package: &b,
            rows: &next_b,
            unsupported: &[],
        },
    ];
    assert!(
        cache
            .store_packages_with_progress(
                &updates,
                CacheBatchLimits {
                    max_packages: 1,
                    ..Default::default()
                },
                &cancel,
                |_| {}
            )
            .is_err()
    );
    let result =
        cache.store_packages_with_progress(&updates, CacheBatchLimits::default(), &cancel, |p| {
            if p.parts_done == 2 {
                cancel.store(true, Ordering::Relaxed);
            }
        });
    assert!(matches!(result, Err(Error::Cancelled)));
    cancel.store(false, Ordering::Relaxed);
    cache.connection.execute_batch("CREATE TRIGGER fail_batch BEFORE INSERT ON part WHEN NEW.name='fail batch fixture' BEGIN SELECT RAISE(ABORT,'intentional batch failure');END;").unwrap();
    assert!(
        cache
            .store_packages_with_progress(&updates, CacheBatchLimits::default(), &cancel, |_| {})
            .is_err()
    );
    for (package, old) in [(&a, &old_a), (&b, &old_b)] {
        let current = cache.load_package(package, &cancel).unwrap().unwrap();
        assert_eq!(current.rows.len(), old.len());
        assert_eq!(current.rows[0].casp.name, old[0].casp.name);
    }
}
#[test]
fn batch_reader_sees_previous_complete_packages_until_single_commit() {
    let root = tempfile::tempdir().unwrap();
    let (a, old_a) = source(&root.path().join("first.package"), 2);
    let (b, old_b) = source(&root.path().join("second.package"), 2);
    let cancel = AtomicBool::new(false);
    let path = root.path().join("batch.sqlite");
    let mut writer = CatalogCache::open(&path).unwrap();
    writer.store_package(&a, &old_a, &[], &cancel).unwrap();
    writer.store_package(&b, &old_b, &[], &cancel).unwrap();
    let reader = CatalogCache::open(&path).unwrap();
    let mut next_a = old_a.clone();
    next_a[0].casp.name = "updated first".into();
    let mut next_b = old_b.clone();
    next_b[0].casp.name = "updated second".into();
    let mut checked = false;
    writer
        .store_packages_with_progress(
            &[
                CachePackageUpdate {
                    package: &a,
                    rows: &next_a,
                    unsupported: &[],
                },
                CachePackageUpdate {
                    package: &b,
                    rows: &next_b,
                    unsupported: &[],
                },
            ],
            CacheBatchLimits::default(),
            &cancel,
            |p| {
                if p.parts_done == 2 {
                    assert_eq!(
                        reader.load_package(&a, &cancel).unwrap().unwrap().rows[0]
                            .casp
                            .name,
                        old_a[0].casp.name
                    );
                    assert_eq!(
                        reader.load_package(&b, &cancel).unwrap().unwrap().rows[0]
                            .casp
                            .name,
                        old_b[0].casp.name
                    );
                    checked = true;
                }
            },
        )
        .unwrap();
    assert!(checked);
    assert_eq!(
        reader.load_package(&b, &cancel).unwrap().unwrap().rows[0]
            .casp
            .name,
        "updated second"
    );
}
#[test]
#[cfg(windows)]
fn batch_holds_all_source_read_leases_until_publication() {
    use std::fs::OpenOptions;
    let root = tempfile::tempdir().unwrap();
    let (a, rows_a) = source(&root.path().join("first.package"), 1);
    let (b, rows_b) = source(&root.path().join("second.package"), 1);
    let cancel = AtomicBool::new(false);
    let mut cache = CatalogCache::open(root.path().join("batch.sqlite")).unwrap();
    let mut checked = false;
    cache
        .store_packages_with_progress(
            &[
                CachePackageUpdate {
                    package: &a,
                    rows: &rows_a,
                    unsupported: &[],
                },
                CachePackageUpdate {
                    package: &b,
                    rows: &rows_b,
                    unsupported: &[],
                },
            ],
            CacheBatchLimits::default(),
            &cancel,
            |p| {
                if p.parts_done == 1 {
                    assert!(OpenOptions::new().write(true).open(&b.path).is_err());
                    assert!(OpenOptions::new().write(true).open(&a.path).is_err());
                    checked = true;
                }
            },
        )
        .unwrap();
    assert!(checked);
    assert!(OpenOptions::new().write(true).open(&b.path).is_ok());
}
fn source(path: &Path, n: usize) -> (PackageIndex, Vec<CachedPart>) {
    let mut b = vec![0; 96];
    b[..4].copy_from_slice(b"DBPF");
    b[4..8].copy_from_slice(&2u32.to_le_bytes());
    b[8..12].copy_from_slice(&1u32.to_le_bytes());
    b[36..40].copy_from_slice(&(n as u32).to_le_bytes());
    let mut locators = Vec::new();
    let mut cached = Vec::new();
    for i in 0..n {
        let raw = format!("explicit synthetic cache boundary payload {i}").into_bytes();
        let at = b.len();
        b.extend(&raw);
        locators.push((at, raw.len()));
        cached.push(CachedPart {
            entry_index: i,
            payload_sha256: Sha256::digest(&raw).into(),
            casp: part(
                ["İSTANBUL Blue Hair", "Straße Dress", "ΣΙΓΜΑ gold accessory"][i % 3],
                if i % 2 == 0 { 2 } else { 5 },
            ),
        });
    }
    let index_at = b.len();
    let mut index = 0u32.to_le_bytes().to_vec();
    for (i, (offset, size)) in locators.iter().enumerate() {
        for x in [
            CASP,
            0x80000000,
            0xfedcba98,
            i as u32,
            *offset as u32,
            *size as u32,
            *size as u32,
        ] {
            index.extend(x.to_le_bytes());
        }
    }
    b[64..68].copy_from_slice(&(index_at as u32).to_le_bytes());
    b[44..48].copy_from_slice(&(index.len() as u32).to_le_bytes());
    b.extend(index);
    std::fs::write(path, b).unwrap();
    (PackageIndex::open(path).unwrap(), cached)
}
#[test]
fn cache_hit_roundtrip_unknown_fields_and_unsupported_statuses() {
    let root = tempfile::tempdir().unwrap();
    let (package, mut rows) = source(&root.path().join("CaseSensitive.package"), 3);
    let unsupported = vec![CachedUnsupported {
        entry_index: 2,
        message: "Unsupported future CASP v99\nRaw source retained".into(),
    }];
    rows.pop();
    let path = root.path().join("metadata.sqlite");
    let cancel = AtomicBool::new(false);
    let mut cache = CatalogCache::open(&path).unwrap();
    assert!(cache.load_package(&package, &cancel).unwrap().is_none());
    cache
        .store_package(&package, &rows, &unsupported, &cancel)
        .unwrap();
    drop(cache);
    let cache = CatalogCache::open(&path).unwrap();
    let loaded = cache.load_package(&package, &cancel).unwrap().unwrap();
    assert_eq!(loaded.unsupported, unsupported);
    assert_eq!(loaded.rows.len(), 2);
    for (a, b) in loaded.rows.iter().zip(&rows) {
        assert_eq!(a.entry_index, b.entry_index);
        assert_eq!(a.payload_sha256, b.payload_sha256);
        assert_eq!(
            serde_json::to_value(&a.casp).unwrap(),
            serde_json::to_value(&b.casp).unwrap()
        );
    }
}
#[test]
fn indexed_and_short_unicode_search_match_exact_rust_lowercase_substrings() {
    let root = tempfile::tempdir().unwrap();
    let (package, rows) = source(&root.path().join("Café_Source.package"), 9);
    let mut cache = CatalogCache::open(root.path().join("metadata.sqlite")).unwrap();
    let cancel = AtomicBool::new(false);
    cache.store_package(&package, &rows, &[], &cancel).unwrap();
    for query in [
        "",
        "i",
        "İS",
        "r",
        "ra",
        "straße",
        "STRASSE",
        "café",
        "i\u{307}",
        "blue hair",
        "blue dress", // both grams exist, but in different rows
        "blue nonexistent",
        "café café",
        "i blue",
        "ΣΙΓΜΑ",
        "gold accessory",
        "e.package",
        "FEDCBA98",
        "not present",
    ] {
        for body in [None, Some(2), Some(5)] {
            let lower = query.to_lowercase();
            let words = lower.split_whitespace().collect::<Vec<_>>();
            let source = package.path.file_name().unwrap().to_string_lossy();
            let expected = rows
                .iter()
                .filter(|r| body.is_none_or(|b| r.casp.body_type == b))
                .filter(|r| {
                    let text = format!(
                        "{} {} {}",
                        r.casp.name, source, package.entries[r.entry_index].key
                    )
                    .to_lowercase();
                    words.iter().all(|w| text.contains(w))
                })
                .count();
            let all = cache.search(query, body, 0, 100, &cancel).unwrap();
            assert_eq!(all.len(), expected, "query={query:?} body={body:?}");
            for hit in &all {
                assert_eq!(hit.key.instance_id >> 32, 0xfedcba98);
                assert_eq!(hit.package_path, package.path);
            }
            let page = cache.search(query, body, 1, 2, &cancel).unwrap();
            assert_eq!(
                page.iter().map(|r| r.entry_index).collect::<Vec<_>>(),
                all.iter()
                    .skip(1)
                    .take(2)
                    .map(|r| r.entry_index)
                    .collect::<Vec<_>>()
            );
        }
    }
}
#[test]
fn fingerprint_change_invalidates_without_deleting_previous_generation() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("source.package");
    let (old, rows) = source(&path, 2);
    let mut cache = CatalogCache::open(root.path().join("metadata.sqlite")).unwrap();
    let cancel = AtomicBool::new(false);
    cache.store_package(&old, &rows, &[], &cancel).unwrap();
    let mut file = OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(b"later extra source bytes").unwrap();
    drop(file);
    assert!(cache.load_package(&old, &cancel).is_err());
    let current = PackageIndex::open(&path).unwrap();
    assert!(cache.load_package(&current, &cancel).unwrap().is_none());
    assert!(cache.store_package(&old, &rows, &[], &cancel).is_err());
    assert_eq!(
        cache
            .connection
            .query_row("SELECT count(*) FROM part", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        2
    );
}
#[test]
fn cancellation_and_failed_writes_leave_previous_cache_intact() {
    let root = tempfile::tempdir().unwrap();
    let (package, rows) = source(&root.path().join("source.package"), 3);
    let mut cache = CatalogCache::open(root.path().join("metadata.sqlite")).unwrap();
    let cancel = AtomicBool::new(false);
    cache.store_package(&package, &rows, &[], &cancel).unwrap();
    let mut changed = rows.clone();
    changed[0].casp.name = "replacement snapshot".into();
    let result = cache.store_package_with_progress(&package, &changed, &[], &cancel, |done| {
        if done == 1 {
            cancel.store(true, Ordering::Relaxed);
        }
    });
    assert!(matches!(result, Err(Error::Cancelled)));
    cancel.store(false, Ordering::Relaxed);
    assert_eq!(
        cache.load_package(&package, &cancel).unwrap().unwrap().rows[0]
            .casp
            .name,
        rows[0].casp.name
    );
    cache.connection.execute_batch("CREATE TEMP TRIGGER injected_failure BEFORE INSERT ON part BEGIN SELECT RAISE(ABORT,'injected cache write failure'); END;").unwrap();
    assert!(
        cache
            .store_package(&package, &changed, &[], &cancel)
            .is_err()
    );
    assert_eq!(
        cache.load_package(&package, &cancel).unwrap().unwrap().rows[0]
            .casp
            .name,
        rows[0].casp.name
    );
    assert!(
        cache
            .store_package(&package, &rows[..1], &[], &cancel)
            .is_err()
    );
}
#[test]
fn another_connection_never_sees_partial_package_publication() {
    let root = tempfile::tempdir().unwrap();
    let (package, rows) = source(&root.path().join("source.package"), 3);
    let db = root.path().join("metadata.sqlite");
    let mut writer = CatalogCache::open(&db).unwrap();
    let cancel = AtomicBool::new(false);
    writer.store_package(&package, &rows, &[], &cancel).unwrap();
    let reader = CatalogCache::open(&db).unwrap();
    let mut changed = rows.clone();
    for row in &mut changed {
        row.casp.name = "new complete snapshot".into();
    }
    let mut observed = false;
    writer
        .store_package_with_progress(&package, &changed, &[], &cancel, |_| {
            let old = reader.load_package(&package, &cancel).unwrap().unwrap();
            assert_eq!(old.rows.len(), 3);
            assert_eq!(old.rows[0].casp.name, rows[0].casp.name);
            observed = true;
        })
        .unwrap();
    assert!(observed);
    let loaded = reader.load_package(&package, &cancel).unwrap().unwrap();
    assert!(
        loaded
            .rows
            .iter()
            .all(|r| r.casp.name == "new complete snapshot")
    );
}
#[test]
fn sqlite_long_work_is_interruptible_and_foreign_database_is_preserved() {
    let root = tempfile::tempdir().unwrap();
    let cache = CatalogCache::open(root.path().join("metadata.sqlite")).unwrap();
    let cancel = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(5));
            cancel.store(true, Ordering::Relaxed);
        });
        let _guard = ProgressGuard::new(&cache.connection, &cancel);
        let result=sql(cache.connection.query_row("WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<100000000) SELECT sum(x) FROM n",[],|r|r.get::<_,i64>(0)),&cancel);
        assert!(matches!(result, Err(Error::Cancelled)));
    });
    let other = root.path().join("unrelated.sqlite");
    let db = rusqlite::Connection::open(&other).unwrap();
    db.execute_batch(
        "CREATE TABLE user_data(value TEXT); INSERT INTO user_data VALUES('preserve me');",
    )
    .unwrap();
    drop(db);
    assert!(CatalogCache::open(&other).is_err());
    let db = rusqlite::Connection::open(&other).unwrap();
    assert_eq!(
        db.query_row("SELECT value FROM user_data", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "preserve me"
    );
}
#[test]
#[cfg(windows)]
fn source_write_handle_prevents_cache_publication() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("source.package");
    let (package, rows) = source(&path, 2);
    let mut cache = CatalogCache::open(root.path().join("metadata.sqlite")).unwrap();
    let cancel = AtomicBool::new(false);
    cache.store_package(&package, &rows, &[], &cancel).unwrap();
    let writer = OpenOptions::new().write(true).open(&path).unwrap();
    assert!(cache.store_package(&package, &rows, &[], &cancel).is_err());
    drop(writer);
    assert_eq!(
        cache
            .load_package(&package, &cancel)
            .unwrap()
            .unwrap()
            .rows
            .len(),
        2
    );
}

#[test]
fn scan_overlap_publishes_one_scoped_cc_hit_and_keeps_payload_pin() {
    let root = tempfile::tempdir().unwrap();
    let package_path = root.path().join("fixture.package");
    let (expected, metadata) = source(&package_path, 1);
    let cancel = AtomicBool::new(false);
    let catalog = external_cas_assets::scan::Catalog::scan_roots(
        &[root.path().to_path_buf(), package_path],
        &cancel,
        |_| {},
    )
    .unwrap();
    let updates: Vec<_> = catalog
        .packages
        .iter()
        .map(|package| CachePackageUpdate {
            package,
            rows: &metadata,
            unsupported: &[],
        })
        .collect();
    let cache_path = root.path().join("portable-catalog.sqlite");
    let mut cache = CatalogCache::open(&cache_path).unwrap();
    cache
        .store_packages_with_progress(&updates, CacheBatchLimits::default(), &cancel, |_| {})
        .unwrap();
    let pins: Vec<_> = catalog
        .packages
        .iter()
        .map(|package| package.fingerprint())
        .collect();
    cache.bind_scope("exact-discovery", &pins, &cancel).unwrap();
    drop(cache);
    let mut reopened = CatalogCache::open(cache_path).unwrap();
    let matches = reopened
        .search_scoped("exact-discovery", "", None, 0, 100, &cancel)
        .unwrap();
    assert_eq!(matches.len(), 1);
    assert_eq!(
        matches[0].package_path,
        expected.path.canonicalize().unwrap()
    );
    assert_eq!(matches[0].key, expected.entries[0].key);
    assert_eq!(matches[0].payload_sha256, metadata[0].payload_sha256);
}

#[test]
fn search_scope_preserves_duplicate_keys_and_excludes_other_sources() {
    let root = tempfile::tempdir().unwrap();
    let (first, a) = source(&root.path().join("first.package"), 3);
    let (second, b) = source(&root.path().join("second.package"), 3);
    let mut cache = CatalogCache::open(root.path().join("metadata.sqlite")).unwrap();
    let cancel = AtomicBool::new(false);
    cache.store_package(&first, &a, &[], &cancel).unwrap();
    cache.store_package(&second, &b, &[], &cancel).unwrap();
    cache
        .bind_scope("one", &[first.fingerprint()], &cancel)
        .unwrap();
    cache
        .bind_scope(
            "both",
            &[first.fingerprint(), second.fingerprint()],
            &cancel,
        )
        .unwrap();
    let one = cache
        .search_scoped("one", "", None, 0, 100, &cancel)
        .unwrap();
    let both = cache
        .search_scoped("both", "", None, 0, 100, &cancel)
        .unwrap();
    assert_eq!(one.len(), 3);
    assert_eq!(both.len(), 6);
    assert!(one.iter().all(|h| h.package_path == first.path));
    assert_eq!(
        both.iter()
            .filter(|h| h.key == first.entries[0].key)
            .count(),
        2
    );
    assert!(matches!(
        cache.search_scoped("unknown", "", None, 0, 10, &cancel),
        Err(Error::UnqualifiedScope(_))
    ));
    cache.bind_scope("empty", &[], &cancel).unwrap();
    assert!(
        cache
            .search_scoped("empty", "", None, 0, 10, &cancel)
            .unwrap()
            .is_empty()
    );
}
#[test]
fn failed_and_cancelled_scope_rebind_preserve_previous_membership() {
    let root = tempfile::tempdir().unwrap();
    let (first, a) = source(&root.path().join("first.package"), 2);
    let (second, b) = source(&root.path().join("second.package"), 2);
    let (missing, _) = source(&root.path().join("missing.package"), 2);
    let mut cache = CatalogCache::open(root.path().join("metadata.sqlite")).unwrap();
    let cancel = AtomicBool::new(false);
    cache.store_package(&first, &a, &[], &cancel).unwrap();
    cache.store_package(&second, &b, &[], &cancel).unwrap();
    cache
        .bind_scope("active", &[first.fingerprint()], &cancel)
        .unwrap();
    assert!(
        cache
            .bind_scope(
                "active",
                &[first.fingerprint(), missing.fingerprint()],
                &cancel
            )
            .is_err()
    );
    assert_eq!(
        cache
            .search_scoped("active", "", None, 0, 100, &cancel)
            .unwrap()
            .len(),
        2
    );
    let result = cache.bind_scope_with_progress(
        "active",
        &[first.fingerprint(), second.fingerprint()],
        &cancel,
        |done| {
            if done == 1 {
                cancel.store(true, Ordering::Relaxed);
            }
        },
    );
    assert!(matches!(result, Err(Error::Cancelled)));
    cancel.store(false, Ordering::Relaxed);
    assert_eq!(
        cache
            .search_scoped("active", "", None, 0, 100, &cancel)
            .unwrap()
            .len(),
        2
    );
    assert!(
        cache
            .bind_scope(
                "active",
                &[first.fingerprint(), first.fingerprint()],
                &cancel
            )
            .is_err()
    );
    assert_eq!(
        cache
            .search_scoped("active", "", None, 0, 100, &cancel)
            .unwrap()
            .len(),
        2
    );
}
#[test]
fn scope_query_rejects_stale_missing_or_partial_cached_packages() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("source.package");
    let (old, rows) = source(&path, 3);
    let mut cache = CatalogCache::open(root.path().join("metadata.sqlite")).unwrap();
    let cancel = AtomicBool::new(false);
    cache.store_package(&old, &rows, &[], &cancel).unwrap();
    cache
        .bind_scope("old", &[old.fingerprint()], &cancel)
        .unwrap();
    let mut file = OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(b"new source extent").unwrap();
    drop(file);
    let current = PackageIndex::open(&path).unwrap();
    cache.store_package(&current, &rows, &[], &cancel).unwrap();
    assert!(matches!(
        cache.search_scoped("old", "", None, 0, 100, &cancel),
        Err(Error::UnqualifiedScope(_))
    ));
    cache
        .bind_scope("new", &[current.fingerprint()], &cancel)
        .unwrap();
    cache
        .connection
        .execute("DELETE FROM part WHERE entry_index=0", [])
        .unwrap();
    assert!(matches!(
        cache.search_scoped("new", "", None, 0, 100, &cancel),
        Err(Error::UnqualifiedScope(_))
    ));
    assert!(
        cache
            .bind_scope("partial", &[current.fingerprint()], &cancel)
            .is_err()
    );
    cache.store_package(&current, &rows, &[], &cancel).unwrap();
    cache
        .bind_scope("restored", &[current.fingerprint()], &cancel)
        .unwrap();
    cache.invalidate_package(&current.path, &cancel).unwrap();
    assert!(matches!(
        cache.search_scoped("restored", "", None, 0, 100, &cancel),
        Err(Error::UnqualifiedScope(_))
    ));
}
#[test]
fn v1_upgrade_preserves_metadata_and_requires_fresh_source_qualification() {
    let root = tempfile::tempdir().unwrap();
    let (package, rows) = source(&root.path().join("source.package"), 3);
    let path = root.path().join("metadata.sqlite");
    let cancel = AtomicBool::new(false);
    let mut cache = CatalogCache::open(&path).unwrap();
    cache.store_package(&package, &rows, &[], &cancel).unwrap();
    cache.connection.execute_batch("DROP TRIGGER package_insert_revision; DROP TRIGGER package_update_revision; DROP TRIGGER package_delete_revision; DROP TRIGGER part_insert_revision; DROP TRIGGER part_update_revision; DROP TRIGGER part_delete_revision; DROP TRIGGER unsupported_insert_revision; DROP TRIGGER unsupported_update_revision; DROP TRIGGER unsupported_delete_revision; DROP TABLE scope_package; DROP TABLE scope; DROP TABLE cache_metadata; ALTER TABLE package DROP COLUMN fingerprint_sha; ALTER TABLE package DROP COLUMN expected_casp_count; ALTER TABLE package DROP COLUMN source_identity_json; PRAGMA user_version=1;").unwrap();
    drop(cache);
    let mut cache = CatalogCache::open(&path).unwrap();
    assert!(cache.load_package(&package,&cancel).unwrap().is_none());
    assert_eq!(cache.connection.query_row("SELECT count(*) FROM part",[],|row|row.get::<_,i64>(0)).unwrap(),3);
    assert!(cache.bind_scope("legacy-not-qualified",&[package.fingerprint()],&cancel).is_err());
    cache.store_package(&package,&rows,&[],&cancel).unwrap();
    let loaded = cache.load_package(&package, &cancel).unwrap().unwrap();
    assert_eq!(loaded.rows.len(), rows.len());
    assert_eq!(
        serde_json::to_value(&loaded.rows[0].casp).unwrap(),
        serde_json::to_value(&rows[0].casp).unwrap()
    );
    cache
        .bind_scope("upgraded", &[package.fingerprint()], &cancel)
        .unwrap();
    assert_eq!(
        cache
            .search_scoped("upgraded", "", None, 0, 100, &cancel)
            .unwrap()
            .len(),
        3
    );
}
#[test]
fn scope_membership_has_no_sql_parameter_list_cap() {
    // A correctness fixture above the historical999-variable threshold, not a
    // filesystem scan or performance result. Every insert uses constant arity.
    let root = tempfile::tempdir().unwrap();
    let (package, _) = source(&root.path().join("empty.package"), 0);
    let mut cache = CatalogCache::open(root.path().join("metadata.sqlite")).unwrap();
    let cancel = AtomicBool::new(false);
    let mut expected = Vec::new();
    {
        let tx = cache.connection.transaction().unwrap();
        // Explicit empty-row identity exercises SQL join cardinality only; no
        // source filesystem/token or real browse qualification is claimed.
        let mut insert=tx.prepare(r#"INSERT INTO package(path_key,path_label,source_label,file_size,index_sha,modified_ns,created_ns,fingerprint_sha,expected_casp_count,source_identity_json) VALUES(?1,?2,'fixture',?3,?4,?5,?6,?7,0,'{"format":1,"token":null}')"#).unwrap();
        for i in 0..1100 {
            let mut fp = package.fingerprint();
            fp.path = root
                .path()
                .join(format!("declared-scope-fixture-{i}.package"));
            let signature = super::scope::fingerprint_signature(&fp);
            insert
                .execute(params![
                    path_key(&fp.path),
                    fp.path.to_string_lossy(),
                    fp.file_size as i64,
                    fp.index_sha256.as_slice(),
                    time_key(fp.modified),
                    time_key(fp.created),
                    signature.as_slice()
                ])
                .unwrap();
            expected.push(fp);
        }
        drop(insert);
        tx.commit().unwrap();
    }
    cache.bind_scope("many", &expected, &cancel).unwrap();
    assert!(
        cache
            .search_scoped("many", "", None, 0, 100, &cancel)
            .unwrap()
            .is_empty()
    );
    cache.release_scope("many", &cancel).unwrap();
    assert!(
        cache
            .search_scoped("many", "", None, 0, 100, &cancel)
            .is_err()
    );
}

#[cfg(unix)]
#[test]
fn cache_refuses_existing_database_link_without_initializing_its_target() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("elsewhere.sqlite");
    std::fs::write(&target, []).unwrap();
    let db = root.path().join("catalog.sqlite");
    symlink(&target, &db).unwrap();
    let result = CatalogCache::open(&db);
    let accepted = result.is_ok();
    drop(result);
    let observed_bytes = std::fs::read(&target).unwrap().len();
    assert!(
        !accepted && observed_bytes == 0,
        "linked cache accepted={accepted}, outside database now {observed_bytes} bytes"
    );
    assert_eq!(std::fs::read_link(&db).unwrap(), target);
}

#[cfg(unix)]
#[test]
fn cache_refuses_linked_ancestor_before_creating_any_directories() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("elsewhere");
    std::fs::create_dir(&target).unwrap();
    let alias = root.path().join("portable");
    symlink(&target, &alias).unwrap();
    let result = CatalogCache::open(alias.join("nested").join("catalog.sqlite"));
    let accepted = result.is_ok();
    drop(result);
    let created = target.join("nested").exists();
    assert!(
        !accepted && !created,
        "linked directory accepted={accepted}, wrote outside chosen root={created}"
    );
    assert_eq!(std::fs::read_link(&alias).unwrap(), target);
    assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
}

#[cfg(windows)]
#[test]
fn cache_refuses_ntfs_junction_ancestor_before_creating_any_directories() {
    use std::{os::windows::fs::MetadataExt, process::Command};

    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("elsewhere");
    let junction = root.path().join("portable");
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("marker"), b"unaltered").unwrap();
    // Fixed relative names are scoped by current_dir, never by shell input.
    let output = Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/J", "portable", "elsewhere"])
        .current_dir(root.path())
        .output()
        .expect("run the built-in Windows junction command on the disposable fixture");
    assert!(
        output.status.success(),
        "NTFS junction fixture unavailable: {}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert_ne!(
        std::fs::symlink_metadata(&junction)
            .unwrap()
            .file_attributes()
            & 0x400,
        0,
        "fixture must be a reparse point, not an ordinary folder"
    );
    assert_eq!(std::fs::read(junction.join("marker")).unwrap(), b"unaltered");
    let result = CatalogCache::open(junction.join("nested").join("catalog.sqlite"));
    assert!(matches!(result, Err(Error::Invalid(ref why)) if why.contains("linked")));
    assert!(!target.join("nested").exists());
    assert_eq!(std::fs::read(target.join("marker")).unwrap(), b"unaltered");
    std::fs::remove_dir(&junction).unwrap();
}

#[cfg(unix)]
#[test]
fn cache_refuses_linked_sqlite_sidecars_before_open() {
    use std::os::unix::fs::symlink;
    for suffix in ["-journal", "-wal", "-shm"] {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("do-not-change");
        let marker = b"Outside cache storage";
        std::fs::write(&target, marker).unwrap();
        let db = root.path().join("catalog.sqlite");
        let sidecar = root.path().join(format!("catalog.sqlite{suffix}"));
        symlink(&target, &sidecar).unwrap();
        let result = CatalogCache::open(&db);
        let refused_before_open =
            matches!(result, Err(Error::Invalid(ref why)) if why.contains("linked"));
        drop(result);
        assert!(
            refused_before_open && !db.exists(),
            "linked sidecar {suffix} was not refused before opening the database"
        );
        assert_eq!(std::fs::read(&target).unwrap(), marker);
        assert_eq!(std::fs::read_link(&sidecar).unwrap(), target);
    }
}

#[test]
fn cache_creates_and_reopens_plain_nested_path_with_its_metadata() {
    let root = tempfile::tempdir().unwrap();
    let (package, rows) = source(&root.path().join("original.package"), 1);
    let db = root.path().join("portable").join("Catalog").join("metadata.sqlite");
    let cancel = AtomicBool::new(false);
    {
        let mut cache = CatalogCache::open(&db).unwrap();
        cache.store_package(&package, &rows, &[], &cancel).unwrap();
    }
    let cache = CatalogCache::open(&db).unwrap();
    let cached = cache.load_package(&package, &cancel).unwrap().unwrap();
    assert_eq!(cached.rows.len(), 1);
    assert_eq!(cached.rows[0].payload_sha256, rows[0].payload_sha256);
    assert!(db.is_file());
}

#[test]
#[ignore = "manual synthetic SQL publication benchmark; compare with Hyperfine"]
fn benchmark_sqlite_batch_publication_with_previous_page_cache_default() {
    benchmark_sqlite_batch_publication(Some(-2000));
}

fn benchmark_sqlite_batch_publication(previous_cache_pages: Option<i64>) {
    let scratch = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.local/sqlite-qualification");
    std::fs::create_dir_all(&scratch).unwrap();
    let root = tempfile::tempdir_in(scratch).unwrap();
    let mut packages = Vec::with_capacity(1232);
    for package_index in 0..1232 {
        let rows_in_package = 19 + usize::from(package_index < 574);
        let path = root.path().join(format!("synthetic-{package_index:04}.package"));
        let (package, mut rows) = source(&path, rows_in_package);
        let suffix = format!(
            " synthetic batch {package_index:03} {}",
            "variants accessories collection tones metadata".repeat(6)
        );
        for row in &mut rows {
            row.casp.name.push_str(&suffix);
        }
        packages.push((package, rows));
    }

    let mut cache = CatalogCache::open(root.path().join("metadata.sqlite")).unwrap();
    if let Some(pages) = previous_cache_pages {
        // SQLite's pre-change connection default is -2,000 KiB. Set it
        // explicitly so both Hyperfine commands use the same code and inputs.
        cache
            .connection
            .pragma_update(None, "cache_size", pages)
            .unwrap();
    }
    let updates = packages
        .iter()
        .map(|(package, rows)| CachePackageUpdate {
            package,
            rows,
            unsupported: &[],
        })
        .collect::<Vec<_>>();
    let cancel = AtomicBool::new(false);
    let limits = CacheBatchLimits::default();
    let mut timings = StoreBatchTimings::default();
    let mut batch_commits = 0;
    for batch in updates.chunks(limits.max_packages) {
        let current = cache
            .store_packages_with_progress(batch, limits, &cancel, |_| {})
            .unwrap();
        timings.total_ms += current.total_ms;
        timings.lease_and_source_before_ms += current.lease_and_source_before_ms;
        timings.begin_ms += current.begin_ms;
        timings.sql_rows_ms += current.sql_rows_ms;
        timings.source_after_ms += current.source_after_ms;
        timings.commit_ms += current.commit_ms;
        timings.packages += current.packages;
        timings.parts += current.parts;
        timings.grams += current.grams;
        batch_commits += 1;
    }
    let parts: i64 = cache
        .connection
        .query_row("SELECT count(*) FROM part", [], |row| row.get(0))
        .unwrap();
    let grams: i64 = cache
        .connection
        .query_row("SELECT count(*) FROM gram", [], |row| row.get(0))
        .unwrap();
    assert_eq!(parts, 23_982);
    assert_eq!(batch_commits, 39);
    assert!(grams > 0);
    println!(
        "{}",
        serde_json::to_string(&serde_json::json!({
            "privateEvidence": false,
            "kind": "synthetic catalog batch publication",
            "pageCacheMode": if previous_cache_pages.is_some() { "previous-2-MiB-default" } else { "bounded-16-MiB" },
            "batchCommits": batch_commits,
            "packages": timings.packages,
            "parts": timings.parts,
            "grams": timings.grams,
            "sqlRowsMs": timings.sql_rows_ms,
            "commitMs": timings.commit_ms,
            "totalMs": timings.total_ms,
            "databaseParts": parts,
            "databaseGrams": grams
        }))
        .unwrap()
    );
}

#[test]
#[ignore = "manual equivalent-work timing, not a latency threshold"]
fn benchmark_complete_indexed_unicode_and_broad_cache_reads() {
    use std::time::Instant;
    let root = tempfile::tempdir().unwrap();
    let (package, mut rows) = source(&root.path().join("Café_Source.package"), 24_000);
    let tail = " variant tones accessories collection synthetic".repeat(8);
    for row in &mut rows {
        row.casp.name.push_str(&tail);
    }
    let mut cache = CatalogCache::open(root.path().join("metadata.sqlite")).unwrap();
    let cancel = AtomicBool::new(false);
    cache.store_package(&package, &rows, &[], &cancel).unwrap();
    cache.bind_scope("fixture", &[package.fingerprint()], &cancel).unwrap();

    // Each probe retains full results or the exact original requested page.
    for (label, query, body, offset, limit, count) in [
        ("all", "", None, 0, usize::MAX, 24_000),
        ("filtered", "ΣΙΓΜΑ accessory", Some(2), 0, usize::MAX, 4_000),
        ("deep-page", "café collection", None, 16_000, 4_000, 4_000),
        ("no-match", "variant nonexistent", None, 0, usize::MAX, 0),
    ] {
        let run = || cache.search_scoped("fixture", query, body, offset, limit, &cancel).unwrap();
        let expected = run();
        assert_eq!(expected.len(), count);
        let mut identity = Sha256::new();
        for hit in &expected {
            identity.update(hit.name.as_bytes());
            identity.update(hit.entry_index.to_le_bytes());
            identity.update(hit.key.instance_id.to_le_bytes());
            identity.update(hit.payload_sha256);
        }
        let mut time = Vec::new();
        for _ in 0..14 {
            let start = Instant::now();
            let actual = run();
            time.push(start.elapsed().as_micros());
            assert_eq!(actual.len(), expected.len());
            for (current, prior) in actual.iter().zip(&expected) {
                assert_eq!(current.package_path, prior.package_path);
                assert_eq!(current.name, prior.name);
                assert_eq!(current.entry_index, prior.entry_index);
                assert_eq!(current.key, prior.key);
                assert_eq!(current.body_type, prior.body_type);
                assert_eq!(current.source_label, prior.source_label);
                assert_eq!(current.payload_sha256, prior.payload_sha256);
            }
        }
        time.sort_unstable();
        println!("{label}: rows={count}; sha256={:x}; p50={}us p95={}us",
            identity.finalize(), time[6], time[13]);
    }
}

#[test]
fn exact_budget_publication_keeps_the_last_complete_scoped_search() {
    let root = tempfile::tempdir().unwrap();
    let (package, mut rows) = source(&root.path().join("assets.package"), 2);
    rows[0].casp.name = "衣装 🧵 Ï \"quoted\" \n\t \\ tail".into();
    let skip = CachedUnsupported {
        entry_index: rows.pop().unwrap().entry_index,
        message: "利用不可 ⚠".into(),
    };
    let json = serde_json::to_string(&rows[0].casp).unwrap();
    assert_eq!(
        serialized_part_metadata_len(&rows[0].casp).unwrap(),
        json.len()
    );
    let mut cache = CatalogCache::open(root.path().join("cache.sqlite")).unwrap();
    let cancel = AtomicBool::new(false);
    let unsupported = [skip];
    let updates = [CachePackageUpdate {
        package: &package,
        rows: &rows,
        unsupported: &unsupported,
    }];
    let mut limits = CacheBatchLimits {
        max_serialized_metadata_bytes: json.len() + unsupported[0].message.len(),
        ..Default::default()
    };
    cache
        .store_packages_with_progress(&updates, limits, &cancel, |_| {})
        .unwrap();
    cache
        .bind_scope("wardrobe", &[package.fingerprint()], &cancel)
        .unwrap();
    let stored: String = cache
        .connection
        .query_row("SELECT casp_json FROM part", [], |r| r.get(0))
        .unwrap();
    assert_eq!(stored, json);
    let mut replacement = rows.clone();
    replacement[0].casp.name = rows[0].casp.name.replace("quoted", "unseen");
    assert_eq!(
        serialized_part_metadata_len(&replacement[0].casp).unwrap(),
        json.len()
    );
    let rejected = [CachePackageUpdate {
        rows: &replacement,
        ..updates[0]
    }];
    limits.max_serialized_metadata_bytes -= 1;
    assert!(
        cache
            .store_packages_with_progress(&rejected, limits, &cancel, |_| {})
            .is_err()
    );
    let expected = &rows[0];
    let body = Some(expected.casp.body_type);
    let result = cache
        .search_scoped("wardrobe", "衣装 QuOtEd tail", body, 0, usize::MAX, &cancel)
        .unwrap();
    assert_eq!(result.len(), 1);
    let hit = &result[0];
    assert_eq!(hit.package_path, package.path);
    assert_eq!(hit.entry_index, expected.entry_index);
    assert_eq!(hit.key, package.entries[expected.entry_index].key);
    assert_eq!(hit.payload_sha256, expected.payload_sha256);
    assert_eq!(hit.name, expected.casp.name);
    assert!(
        cache
            .search_scoped("wardrobe", "衣装 unseen tail", body, 0, usize::MAX, &cancel)
            .unwrap()
            .is_empty()
    );
    let loaded = cache.load_package(&package, &cancel).unwrap().unwrap();
    assert_eq!(loaded.unsupported, unsupported);
    assert_eq!(serde_json::to_string(&loaded.rows[0].casp).unwrap(), stored);
}
