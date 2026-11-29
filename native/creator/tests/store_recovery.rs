mod common;
use common::{Fixture, fast_settings};
use external_cas_creator::{Artifact, Review, RunStore, hex_sha256};
use std::{fs, io::Write};

#[test]
fn auxiliary_exports_and_interrupted_commit_recovery_preserve_capture_completion() {
    let fixture = Fixture::new();
    let mut store = RunStore::create(&fixture.run_path(), fixture.plan(fast_settings())).unwrap();
    store.manifest.complete = true;
    store.save().unwrap();
    for (index, kind) in [
        "household_tray_archive",
        "household_tray_receipt",
        "delivery_still",
        "delivery_gif",
        "delivery_video",
        "delivery_receipt",
    ]
    .into_iter()
    .enumerate()
    {
        let mut stage = store.stage(&format!("auxiliary/{index}.fixture")).unwrap();
        stage
            .file()
            .write_all(b"independent storage transaction fixture")
            .unwrap();
        store.commit(stage, None, kind, None, None).unwrap();
        assert!(
            store.manifest.complete,
            "{kind} must not change capture completion"
        );
    }
    // Simulate interruption after the final auxiliary bytes reached disk but
    // before their pending transaction reached the run manifest.
    let bytes = b"independent interrupted auxiliary receipt";
    let relative = "auxiliary/recovered.json";
    fs::write(store.path(relative).unwrap(), bytes).unwrap();
    let artifact = Artifact {
        path: relative.into(),
        look_id: None,
        kind: "delivery_receipt".into(),
        sha256: hex_sha256(bytes),
        bytes: bytes.len() as u64,
        dimensions: None,
        frames: None,
        review: Review::Pending,
        note: String::new(),
    };
    fs::write(
        store.root().join("creator-pending.json"),
        serde_json::to_vec(&serde_json::json!({"operation":"commit","artifact":artifact})).unwrap(),
    )
    .unwrap();
    drop(store);
    let mut store = RunStore::open(&fixture.run_path()).unwrap();
    assert!(store.manifest.complete);
    assert!(store.manifest.artifacts.contains_key(relative));
    assert!(!store.root().join("creator-pending.json").exists());
    let mut stage = store.stage("new-native-capture.fixture").unwrap();
    stage
        .file()
        .write_all(b"new capture output must invalidate completion")
        .unwrap();
    store.commit(stage, None, "still", None, None).unwrap();
    assert!(
        !store.manifest.complete,
        "Actual capture output still requires full run finalization"
    );
}

#[test]
fn portable_source_project_survives_a_bundle_rename_without_rewriting_its_plan() {
    let fixture = Fixture::new();
    let original = fs::read(fixture.source.join(common::HOUSEHOLD)).unwrap();
    let bundle = fixture.root.path().join("capture-bundle");
    fs::create_dir(&bundle).unwrap();
    fs::rename(&fixture.project.directory, bundle.join("source-project")).unwrap();
    let mut plan = fixture.plan(fast_settings());
    plan.source.project = "../source-project".into();
    let store = RunStore::create(&bundle.join("capture"), plan).unwrap();
    assert_eq!(
        store.source_project().unwrap(),
        fs::canonicalize(bundle.join("source-project")).unwrap()
    );
    let plan_bytes = fs::read(store.root().join("capture-plan.json")).unwrap();
    drop(store);
    let moved = fixture.root.path().join("renamed-portable-bundle");
    fs::rename(&bundle, &moved).unwrap();
    let reopened = RunStore::open(&moved.join("capture")).unwrap();
    assert_eq!(
        reopened.source_project().unwrap(),
        fs::canonicalize(moved.join("source-project")).unwrap()
    );
    let project = external_cas_tray::reopen_project(&reopened.source_project().unwrap()).unwrap();
    let draft = external_cas_tray::ProjectDraft::from_project(&project).unwrap();
    reopened.plan.verify_draft(&draft).unwrap();
    assert!(project.check_source_conflicts().is_empty());
    assert_eq!(
        fs::read(reopened.root().join("capture-plan.json")).unwrap(),
        plan_bytes
    );
    assert_eq!(
        fs::read(fixture.source.join(common::HOUSEHOLD)).unwrap(),
        original
    );
}

#[test]
fn portable_source_project_rejects_unrecognized_relative_references() {
    let fixture = Fixture::new();
    let mut store = RunStore::create(&fixture.run_path(), fixture.plan(fast_settings())).unwrap();
    let absolute = fixture.project.directory.clone();
    assert_eq!(store.source_project().unwrap(), absolute);
    for unsafe_reference in [
        "",
        "source-project",
        "./source-project",
        "../other-project",
        "../../source-project",
        "../source-project/..",
        "../source-project/nested",
        "../source-project/../../outside",
        "..\\..\\source-project",
    ] {
        store.plan.source.project = unsafe_reference.into();
        assert!(
            store.source_project().is_err(),
            "Unexpectedly accepted {unsafe_reference:?}"
        );
    }
}

fn receipt(path: &str, bytes: &[u8]) -> Artifact {
    Artifact {
        path: path.into(),
        look_id: None,
        kind: "test_receipt".into(),
        sha256: hex_sha256(bytes),
        bytes: bytes.len() as u64,
        dimensions: None,
        frames: None,
        review: Review::Pending,
        note: String::new(),
    }
}

#[test]
fn parsed_native_inventory_keeps_all_outfits_unknown_category_and_empty_form() {
    let fixture = Fixture::new();
    let before = fs::read(fixture.source.join(common::HOUSEHOLD)).unwrap();
    let plan = fixture.plan(fast_settings());
    assert_eq!(plan.looks.len(), 3);
    assert_eq!(plan.inventory[0].empty_forms.len(), 1);
    assert_eq!(plan.looks[0].sim_id, common::SIM_ID);
    assert_eq!(plan.looks[0].category_index, 0);
    assert_eq!(plan.looks[1].category_index, 1);
    assert_eq!(plan.looks[2].form, Some(0));
    assert_eq!(plan.looks[2].category, Some(999));
    plan.verify_draft(&fixture.draft).unwrap();
    assert_eq!(
        fs::read(fixture.source.join(common::HOUSEHOLD)).unwrap(),
        before
    );
}

#[test]
fn interrupted_publication_recovers_only_matching_final_bytes() {
    let fixture = Fixture::new();
    let path = fixture.run_path();
    let store = RunStore::create(&path, fixture.plan(fast_settings())).unwrap();
    drop(store);
    let bytes = b"fully encoded test output";
    let artifact = receipt("frame.bin", bytes);
    // The process died after final-file publication, before manifest update.
    fs::write(path.join("frame.bin"), bytes).unwrap();
    fs::write(
        path.join("creator-pending.json"),
        serde_json::to_vec(&serde_json::json!({"operation":"commit","artifact":artifact})).unwrap(),
    )
    .unwrap();
    let store = RunStore::open(&path).unwrap();
    assert!(store.contains_verified("frame.bin").unwrap());
    assert!(!path.join("creator-pending.json").exists());
    drop(store);
    fs::write(path.join("frame.bin"), b"altered output bytes").unwrap();
    let store = RunStore::open(&path).unwrap();
    assert!(store.verify().is_err());
}

#[test]
fn interrupted_archival_recovers_history_without_losing_original_receipt() {
    let fixture = Fixture::new();
    let path = fixture.run_path();
    let mut store = RunStore::create(&path, fixture.plan(fast_settings())).unwrap();
    let mut stage = store.stage("hero.bin").unwrap();
    stage.file().write_all(b"retained old output").unwrap();
    let mut old = store.commit(stage, None, "still", None, Some(1)).unwrap();
    old.path = "history/revision-interrupted/hero.bin".into();
    old.kind = "history/still".into();
    fs::create_dir_all(path.join("history/revision-interrupted")).unwrap();
    fs::write(
        path.join("creator-pending.json"),
        serde_json::to_vec(
            &serde_json::json!({"operation":"archive","previous":"hero.bin","artifact":old}),
        )
        .unwrap(),
    )
    .unwrap();
    fs::rename(path.join("hero.bin"), path.join(&old.path)).unwrap();
    drop(store);
    let store = RunStore::open(&path).unwrap();
    assert!(!store.contains_verified("hero.bin").unwrap());
    assert!(store.contains_verified(&old.path).unwrap());
    assert_eq!(
        fs::read(path.join(&old.path)).unwrap(),
        b"retained old output"
    );
}

#[test]
fn interrupted_journal_is_preserved_if_the_final_file_changed() {
    let fixture = Fixture::new();
    let path = fixture.run_path();
    drop(RunStore::create(&path, fixture.plan(fast_settings())).unwrap());
    let artifact = receipt("frame.bin", b"expected");
    fs::write(path.join("frame.bin"), b"different").unwrap();
    fs::write(
        path.join("creator-pending.json"),
        serde_json::to_vec(&serde_json::json!({"operation":"commit","artifact":artifact})).unwrap(),
    )
    .unwrap();
    assert!(RunStore::open(&path).is_err());
    assert!(path.join("creator-pending.json").exists());
    assert_eq!(fs::read(path.join("frame.bin")).unwrap(), b"different");
}

#[test]
fn master_sidecar_before_file_is_resumable_and_content_checked() {
    let fixture = Fixture::new();
    let path = fixture.run_path();
    let store = RunStore::create(&path, fixture.plan(fast_settings())).unwrap();
    let mut stage = store.stage("masters/frame.png").unwrap();
    stage.file().write_all(b"test frame bytes").unwrap();
    let look = store.plan.looks[0].id.clone();
    let size = store.plan.settings.video_size;
    let master = Artifact {
        path: "masters/frame.png".into(),
        look_id: Some(look.clone()),
        kind: "master_frame".into(),
        sha256: hex_sha256(b"test frame bytes"),
        bytes: 16,
        dimensions: Some(size),
        frames: Some(1),
        review: Review::Pending,
        note: String::new(),
    };
    fs::write(
        path.join("masters/frame.png.json"),
        serde_json::to_vec(&master).unwrap(),
    )
    .unwrap();
    assert!(store.master_receipt("masters/frame.png").unwrap().is_none());
    store.commit_master(stage, &look, size).unwrap();
    assert!(store.master_receipt("masters/frame.png").unwrap().is_some());
}

#[test]
fn duplicate_regeneration_selection_never_panics_or_destroys_outputs() {
    let fixture = Fixture::new();
    let path = fixture.run_path();
    let mut store = RunStore::create(&path, fixture.plan(fast_settings())).unwrap();
    let mut stage = store.stage("hero.bin").unwrap();
    stage.file().write_all(b"old output").unwrap();
    store.commit(stage, None, "still", None, Some(1)).unwrap();
    let result = store.invalidate(&["hero.bin".into(), "hero.bin".into()]);
    // Duplicate requests may be refused or coalesced; no panic and no lost bytes.
    if result.is_ok() {
        assert!(!store.contains_verified("hero.bin").unwrap());
    }
    store.verify().unwrap();
    assert!(
        store
            .manifest
            .artifacts
            .values()
            .any(|a| a.sha256 == hex_sha256(b"old output"))
    );
}
