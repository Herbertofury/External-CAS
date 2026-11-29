mod common;
use common::{Fixture, fast_settings};
use external_cas_creator::{
    CapturePlan, Dimensions, Look, Result, Review, RunStore,
    run::{self, Renderer},
    share::{self, Platform, ShareArtifact, ShareRequest},
    timeline::FrameSample,
};
use external_cas_tray::ProjectDraft;
use std::{
    collections::BTreeSet,
    fs,
    sync::atomic::{AtomicBool, Ordering},
};

/// Independent, source-labelled deterministic pixels exercise the real
/// scheduler, encoders, filesystem transactions, review and share boundary.
/// They never establish native appearance or hardware rendering acceptance.
struct SyntheticFrames<'a> {
    draft: &'a ProjectDraft,
    qualified: bool,
    renders: usize,
    seen: BTreeSet<String>,
    seed: u8,
    cancel_after: Option<usize>,
}
impl<'a> SyntheticFrames<'a> {
    fn new(draft: &'a ProjectDraft) -> Self {
        Self {
            draft,
            qualified: false,
            renders: 0,
            seen: BTreeSet::new(),
            seed: 0,
            cancel_after: None,
        }
    }
}
impl Renderer for SyntheticFrames<'_> {
    fn verify_plan(&self, plan: &CapturePlan) -> Result<()> {
        plan.verify_draft(self.draft)
    }
    fn prepare(
        &mut self,
        look: &Look,
        previous: Option<&serde_json::Value>,
        cancel: &AtomicBool,
        _: &mut dyn FnMut(String),
    ) -> Result<serde_json::Value> {
        self.verify_sources(cancel)?;
        if let Some(previous) = previous {
            if previous.get("look_id").and_then(|v| v.as_str()) != Some(look.id.as_str()) {
                return Err("Synthetic receipt was bound to a different native look".into());
            }
        }
        self.seed = look.outfit_id as u8;
        self.seen.insert(look.id.clone());
        Ok(
            serde_json::json!({"native_qualified":self.qualified,"synthetic":true,"look_id":look.id,"source_pins":[]}),
        )
    }
    fn render(
        &mut self,
        sample: FrameSample,
        size: Dimensions,
        transparent: bool,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>> {
        self.verify_sources(cancel)?;
        self.renders += 1;
        let mut rgba = vec![0; size.rgba_len()?];
        let angle = (sample.yaw_turns.rem_euclid(1.) * 120.) as u8;
        for (index, pixel) in rgba.chunks_exact_mut(4).enumerate() {
            let x = index as u32 % size.width;
            let y = index as u32 / size.width;
            pixel.copy_from_slice(&[
                (x as u8).wrapping_mul(11).wrapping_add(self.seed),
                (y as u8).wrapping_mul(5),
                angle.wrapping_add(self.seed),
                if transparent && (x == 0 || y == 0) {
                    0
                } else {
                    255
                },
            ]);
        }
        if self.cancel_after == Some(self.renders) {
            cancel.store(true, Ordering::Relaxed);
        }
        Ok(rgba)
    }
    fn verify_sources(&self, cancel: &AtomicBool) -> Result<()> {
        if cancel.load(Ordering::Relaxed) {
            Err("Synthetic capture canceled".into())
        } else {
            Ok(())
        }
    }
}

#[test]
fn every_native_look_exports_real_media_and_completed_resume_does_not_render() {
    let fixture = Fixture::new();
    let mut settings = fast_settings();
    settings.transition_frames = 1;
    let mut store = RunStore::create(&fixture.run_path(), fixture.plan(settings)).unwrap();
    let original = fs::read(fixture.source.join(common::HOUSEHOLD)).unwrap();
    let cancel = AtomicBool::new(false);
    let mut renderer = SyntheticFrames::new(&fixture.draft);
    let summary = run::execute(&mut store, &mut renderer, &cancel, |_| {}).unwrap();
    assert!(summary.complete, "{:?}", summary.failures);
    assert_eq!(renderer.seen.len(), 3);
    // 12 per-look media + 3 per-look master indices, then contact sheet + film.
    assert_eq!(summary.artifacts, 47);
    assert_eq!(run::verify_masters(&store).unwrap(), 36);
    assert_eq!(renderer.renders, 3 * (7 + 3 * 4));
    for look in &store.plan.looks {
        for filename in [
            "hero.png",
            "front.png",
            "three-quarter.png",
            "side.png",
            "back.png",
            "portrait.png",
            "transparent.png",
            "standing.gif",
            "standing.mp4",
            "turntable.gif",
            "turntable.mp4",
            "cinematic.mp4",
        ] {
            assert!(
                store
                    .contains_verified(&format!("{}/{filename}", look.id))
                    .unwrap(),
                "{filename}"
            );
        }
    }
    let film = format!("sim-{:016x}/complete-film.mp4", common::SIM_ID);
    assert_eq!(store.manifest.artifacts[&film].frames, Some(10));
    assert!(
        store
            .manifest
            .look_receipts
            .values()
            .all(|r| r["synthetic"] == true && r["native_qualified"] == false)
    );
    drop(store);
    let mut resumed = RunStore::open(&fixture.run_path()).unwrap();
    let mut fresh = SyntheticFrames::new(&fixture.draft);
    assert!(
        run::execute(&mut resumed, &mut fresh, &cancel, |_| {})
            .unwrap()
            .complete
    );
    assert_eq!(
        fresh.renders, 0,
        "Finished outputs must not render again during resume"
    );
    assert_eq!(
        fs::read(fixture.source.join(common::HOUSEHOLD)).unwrap(),
        original
    );
}

#[test]
fn source_qualification_is_required_unless_preview_was_explicitly_planned() {
    let fixture = Fixture::new();
    let mut settings = fast_settings();
    settings.allow_unqualified = false;
    let mut store = RunStore::create(&fixture.run_path(), fixture.plan(settings)).unwrap();
    let mut renderer = SyntheticFrames::new(&fixture.draft);
    let result = run::execute(&mut store, &mut renderer, &AtomicBool::new(false), |_| {}).unwrap();
    assert!(!result.complete);
    assert_eq!(result.artifacts, 0);
    assert_eq!(renderer.renders, 0);
    assert!(
        result
            .failures
            .values()
            .any(|error| error.contains("unqualified appearance"))
    );
}

#[test]
fn cancellation_retains_verified_masters_and_resume_renders_only_missing_frames() {
    let fixture = Fixture::new();
    let mut settings = fast_settings();
    settings.stills = false;
    settings.combined_film = false;
    let mut store = RunStore::create(&fixture.run_path(), fixture.plan(settings)).unwrap();
    let cancel = AtomicBool::new(false);
    let mut interrupted = SyntheticFrames::new(&fixture.draft);
    interrupted.cancel_after = Some(2);
    let summary = run::execute(&mut store, &mut interrupted, &cancel, |_| {}).unwrap();
    assert!(summary.canceled && !summary.complete);
    let first = format!("{}/masters/standing/00000000.png", store.plan.looks[0].id);
    assert!(store.master_receipt(&first).unwrap().is_some());
    drop(store);
    cancel.store(false, Ordering::Relaxed);
    let mut resumed = RunStore::open(&fixture.run_path()).unwrap();
    let mut renderer = SyntheticFrames::new(&fixture.draft);
    let summary = run::execute(&mut resumed, &mut renderer, &cancel, |_| {}).unwrap();
    assert!(summary.complete, "{:?}", summary.failures);
    assert_eq!(
        interrupted.renders + renderer.renders,
        36,
        "Resume should reuse both completed source frames"
    );
    assert_eq!(run::verify_masters(&resumed).unwrap(), 36);
}

#[test]
fn corrupt_master_prevents_a_false_complete_resume() {
    let fixture = Fixture::new();
    let mut settings = fast_settings();
    settings.stills = false;
    settings.combined_film = false;
    let mut store = RunStore::create(&fixture.run_path(), fixture.plan(settings)).unwrap();
    let cancel = AtomicBool::new(false);
    assert!(
        run::execute(
            &mut store,
            &mut SyntheticFrames::new(&fixture.draft),
            &cancel,
            |_| {}
        )
        .unwrap()
        .complete
    );
    let first = format!("{}/masters/standing/00000000.png", store.plan.looks[0].id);
    let path = store.path(&first).unwrap();
    let mut bytes = fs::read(&path).unwrap();
    bytes[12] ^= 1;
    fs::write(path, bytes).unwrap();
    let mut resumed = SyntheticFrames::new(&fixture.draft);
    assert!(run::execute(&mut store, &mut resumed, &cancel, |_| {}).is_err());
    assert_eq!(resumed.renders, 0);
}

#[test]
fn only_a_reviewed_current_artifact_enters_the_share_pack() {
    let fixture = Fixture::new();
    let mut settings = fast_settings();
    settings.videos = false;
    settings.gifs = false;
    settings.keep_frame_masters = false;
    settings.combined_film = false;
    let mut store = RunStore::create(&fixture.run_path(), fixture.plan(settings)).unwrap();
    let cancel = AtomicBool::new(false);
    assert!(
        run::execute(
            &mut store,
            &mut SyntheticFrames::new(&fixture.draft),
            &cancel,
            |_| {}
        )
        .unwrap()
        .complete
    );
    let path = format!("{}/hero.png", store.plan.looks[0].id);
    let artifact = store.manifest.artifacts[&path].clone();
    let request = ShareRequest {
        platform: Platform::Tumblr,
        title: "Fixture showcase".into(),
        caption: "Synthetic test media".into(),
        tags: vec!["fixture".into()],
        credits: vec![],
        artifacts: vec![ShareArtifact {
            relative_path: path.clone(),
            expected_sha256: artifact.sha256,
            approved: true,
            look_label: "Fixture look".into(),
            alt_text: "Independently authored test image".into(),
        }],
    };
    let target = fixture.root.path().join("share-pack");
    assert!(share::export_from_run(&store, &target, &request, &cancel).is_err());
    assert!(!target.exists());
    store
        .review(&[path.clone()], Review::Approved, "Fixture review")
        .unwrap();
    let shared = share::export_from_run(&store, &target, &request, &cancel).unwrap();
    assert_eq!(shared.status, "prepared_not_published");
    assert_eq!(shared.media.len(), 1);
    let public = fs::read_to_string(target.join("share.json")).unwrap();
    assert!(
        !public.contains("project-copy")
            && !public.contains("original-tray")
            && !public.contains("source_pins")
    );
    // Regeneration archives both the selected hero and its dependent contact
    // sheet. Even byte-identical replacement media require fresh approval.
    store.invalidate(&[path.clone()]).unwrap();
    let sheet = format!("sim-{:016x}/contact-sheet.png", common::SIM_ID);
    assert!(!store.contains_verified(&path).unwrap());
    assert!(!store.contains_verified(&sheet).unwrap());
    let mut regenerated = SyntheticFrames::new(&fixture.draft);
    assert!(
        run::execute(&mut store, &mut regenerated, &cancel, |_| {})
            .unwrap()
            .complete
    );
    assert_eq!(regenerated.renders, 1);
    assert_eq!(store.manifest.artifacts[&path].review, Review::Pending);
    assert!(
        share::export_from_run(
            &store,
            &fixture.root.path().join("second-pack"),
            &request,
            &cancel
        )
        .is_err()
    );
}

#[test]
#[ignore = "requires an actual built console binary in EXTERNAL_CAS_CLI; no game assets are used"]
fn native_cli_inventory_plan_inspect_and_verify_use_real_project_files() {
    use std::process::Command;
    let executable = std::env::var_os("EXTERNAL_CAS_CLI")
        .expect("Set EXTERNAL_CAS_CLI to the built native console executable");
    let fixture = Fixture::new();
    let before = fs::read(fixture.source.join(common::HOUSEHOLD)).unwrap();
    let invoke = |arguments: &[&std::ffi::OsStr]| {
        let output = Command::new(&executable)
            .args(arguments)
            .current_dir(fixture.root.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "CLI failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap_or_else(|e| {
            panic!(
                "Invalid CLI JSON: {e}: {}",
                String::from_utf8_lossy(&output.stdout)
            )
        })
    };
    let inventory = invoke(&[
        "inventory".as_ref(),
        "--project".as_ref(),
        fixture.project.directory.as_os_str(),
    ]);
    assert_eq!(inventory["sims"].as_array().unwrap().len(), 1);
    assert_eq!(inventory["sims"][0]["looks"].as_array().unwrap().len(), 3);
    assert_eq!(
        inventory["sims"][0]["empty_forms"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let defaults = invoke(&["defaults".as_ref()]);
    assert_eq!(defaults["fps"]["numerator"], 60);
    assert_eq!(defaults["allow_unqualified"], false);
    let config = fixture.root.path().join("settings.json");
    fs::write(&config, serde_json::to_vec(&fast_settings()).unwrap()).unwrap();
    let game_scope = fixture.root.path().join("synthetic-game-scope");
    fs::create_dir(&game_scope).unwrap();
    let run_path = fixture.run_path();
    let planned = invoke(&[
        "plan".as_ref(),
        "--project".as_ref(),
        fixture.project.directory.as_os_str(),
        "--game-root".as_ref(),
        game_scope.as_os_str(),
        "--run".as_ref(),
        run_path.as_os_str(),
        "--config".as_ref(),
        config.as_os_str(),
    ]);
    assert_eq!(planned["status"], "planned");
    assert_eq!(planned["estimate"]["looks"], 3);
    let inspected = invoke(&["inspect".as_ref(), "--run".as_ref(), run_path.as_os_str()]);
    assert_eq!(inspected["plan"]["looks"].as_array().unwrap().len(), 3);
    assert_eq!(inspected["manifest"]["complete"], false);
    let verified = invoke(&["verify".as_ref(), "--run".as_ref(), run_path.as_os_str()]);
    assert_eq!(verified["status"], "verified");
    assert_eq!(verified["artifacts"], 0);
    assert_eq!(
        fs::read(fixture.source.join(common::HOUSEHOLD)).unwrap(),
        before
    );
}
