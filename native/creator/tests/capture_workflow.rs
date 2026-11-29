mod common;
use common::{Fixture, fast_settings};
use external_cas_creator::{
    CapturePlan, Dimensions, Look, MusicChoice, Result, Review, RunStore, hex_sha256,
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
    requested_dimensions: Vec<Dimensions>,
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
            requested_dimensions: Vec::new(),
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
        self.requested_dimensions.push(size);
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

fn musical_plan(fixture: &Fixture) -> (CapturePlan, Vec<u8>) {
    let path = fixture.root.path().join("original-local-music.wav");
    let mut writer = hound::WavWriter::create(
        &path,
        hound::WavSpec {
            channels: 2,
            sample_rate: 44_100,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )
    .unwrap();
    for frame in 0..11_025 {
        let sample = (std::f32::consts::TAU * 440. * frame as f32 / 44_100.).sin() * 0.4;
        writer.write_sample(sample).unwrap();
        writer.write_sample(-sample * 0.75).unwrap();
    }
    writer.finalize().unwrap();
    let original = fs::read(&path).unwrap();
    let music = MusicChoice {
        path,
        sha256: hex_sha256(&original),
        trim_start_ms: 50,
        trim_end_ms: Some(150),
        memory_limit_bytes: 8 * 1024 * 1024,
        gain_db: -3.,
        fade_in_ms: 5,
        fade_out_ms: 10,
        loop_source: true,
        title: "Synthetic fixture tone".into(),
        artist: "Independent test fixture".into(),
        license: "CC0 test fixture".into(),
        source_url: String::new(),
    };
    let mut settings = fast_settings();
    settings.stills = false;
    settings.gifs = false;
    settings.standing_ms = 200;
    settings.turntable_ms = 200;
    settings.cinematic_ms = 300;
    (fixture.plan_with_music(settings, Some(music)), original)
}

#[test]
fn soundtrack_cache_is_shared_per_duration_and_resume_does_not_render() {
    let fixture = Fixture::new();
    let (plan, source_bytes) = musical_plan(&fixture);
    let source = plan.music.as_ref().unwrap().path.clone();
    let mut store = RunStore::create(&fixture.run_path(), plan).unwrap();
    let cancel = AtomicBool::new(false);
    let mut renderer = SyntheticFrames::new(&fixture.draft);
    let summary = run::execute(&mut store, &mut renderer, &cancel, |_| {}).unwrap();
    assert!(summary.complete, "{:?}", summary.failures);
    assert_eq!(renderer.renders, 3 * (2 + 2 + 3));
    assert_eq!(run::verify_masters(&store).unwrap(), 21);
    // Three looks share the two per-cut durations; the combined film has a
    // third duration. Cached PCM and edit receipts are private, unique outputs.
    for kind in ["music_master", "music_edit_receipt"] {
        assert_eq!(
            store
                .manifest
                .artifacts
                .values()
                .filter(|artifact| artifact.kind == kind)
                .count(),
            3,
            "{kind} must be published once for each distinct duration"
        );
    }
    assert_eq!(summary.artifacts, 9 + 9 + 1 + 6);
    let cached_receipts = serde_json::to_value(&store.manifest.artifacts).unwrap();
    for (video_frames, sample_frames) in [(2, 9_600), (3, 14_400), (9, 43_200)] {
        let prefix = format!("audio/{video_frames}-video-frames");
        let wave = format!("{prefix}/soundtrack.wav");
        let edit = format!("{prefix}/edit.json");
        assert!(store.contains_verified(&wave).unwrap());
        assert!(store.contains_verified(&edit).unwrap());
        assert_eq!(store.manifest.artifacts[&wave].frames, Some(sample_frames));
        assert_eq!(store.manifest.artifacts[&edit].frames, Some(sample_frames));
        let reader = hound::WavReader::open(store.path(&wave).unwrap()).unwrap();
        assert_eq!(reader.spec().sample_rate, 48_000);
        assert_eq!(reader.spec().channels, 2);
        assert_eq!(reader.spec().sample_format, hound::SampleFormat::Float);
        assert_eq!(u64::from(reader.duration()), sample_frames);
        let pcm = reader
            .into_samples::<f32>()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert!(pcm.iter().all(|value| value.is_finite()));
        assert!(pcm.iter().any(|value| value.abs() > 0.05));
        assert_eq!(&pcm[..2], &[0., 0.]);
        assert_eq!(&pcm[pcm.len() - 2..], &[0., 0.]);
        let edit: serde_json::Value =
            serde_json::from_slice(&fs::read(store.path(&edit).unwrap()).unwrap()).unwrap();
        assert_eq!(edit["receipt"]["source_sha256"], hex_sha256(&source_bytes));
        assert_eq!(edit["receipt"]["source_sample_rate"], 44_100);
        assert_eq!(edit["receipt"]["selected_source_frames"], 4_410);
        assert_eq!(edit["receipt"]["output_frames"], sample_frames);
        assert_eq!(edit["receipt"]["looped"], true);
        assert_eq!(edit["receipt"]["credit"]["title"], "Synthetic fixture tone");
        assert!(!edit["waveform"].as_array().unwrap().is_empty());
    }
    drop(store);
    let mut resumed = RunStore::open(&fixture.run_path()).unwrap();
    let mut renderer = SyntheticFrames::new(&fixture.draft);
    assert!(
        run::execute(&mut resumed, &mut renderer, &cancel, |_| {})
            .unwrap()
            .complete
    );
    assert_eq!(renderer.renders, 0);
    assert_eq!(
        serde_json::to_value(&resumed.manifest.artifacts).unwrap(),
        cached_receipts,
        "Resume must retain the original media and cache receipts"
    );
    assert_eq!(fs::read(&source).unwrap(), source_bytes);

    let cut = format!("{}/standing.mp4", resumed.plan.looks[0].id);
    let wave = "audio/2-video-frames/soundtrack.wav";
    let edit = "audio/2-video-frames/edit.json";
    let preserved_wave = fs::read(resumed.path(wave).unwrap()).unwrap();
    let preserved_sha = resumed.manifest.artifacts[wave].sha256.clone();
    resumed.invalidate(&[cut.clone()]).unwrap();
    // Independently reproduce a crash after WAVE publication but before its
    // edit receipt. Only fixture files/receipts are changed by this test.
    resumed.manifest.artifacts.remove(edit).unwrap();
    fs::remove_file(resumed.path(edit).unwrap()).unwrap();
    resumed.save().unwrap();
    let mut repaired = SyntheticFrames::new(&fixture.draft);
    let summary = run::execute(&mut resumed, &mut repaired, &cancel, |_| {}).unwrap();
    assert!(summary.complete, "{:?}", summary.failures);
    assert_eq!(
        repaired.renders, 0,
        "Recovery must reuse verified frame masters"
    );
    assert!(resumed.contains_verified(edit).unwrap());
    assert!(resumed.contains_verified(&cut).unwrap());
    assert_eq!(resumed.manifest.artifacts[wave].sha256, preserved_sha);
    assert_eq!(
        fs::read(resumed.path(wave).unwrap()).unwrap(),
        preserved_wave
    );

    resumed.invalidate(&[cut.clone()]).unwrap();
    resumed.manifest.artifacts.remove(edit).unwrap();
    fs::remove_file(resumed.path(edit).unwrap()).unwrap();
    let path = resumed.path(wave).unwrap();
    let reader = hound::WavReader::open(&path).unwrap();
    let spec = reader.spec();
    let mut pcm = reader
        .into_samples::<f32>()
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap();
    *pcm.iter_mut().find(|sample| sample.abs() > 0.05).unwrap() *= 0.5;
    let mut writer = hound::WavWriter::create(&path, spec).unwrap();
    for sample in pcm {
        writer.write_sample(sample).unwrap();
    }
    writer.finalize().unwrap();
    let changed = fs::read(&path).unwrap();
    let changed_sha = hex_sha256(&changed);
    assert_ne!(changed_sha, preserved_sha);
    // A valid, internally verified prior DSP result must not acquire a fresh
    // receipt if the current edit computes different PCM. This intentionally
    // updates the fixture receipt, so ordinary tamper detection is not the oracle.
    let artifact = resumed.manifest.artifacts.get_mut(wave).unwrap();
    artifact.sha256 = changed_sha.clone();
    artifact.bytes = changed.len() as u64;
    resumed.save().unwrap();
    resumed.verify().unwrap();
    let mut refused = SyntheticFrames::new(&fixture.draft);
    let summary = run::execute(&mut resumed, &mut refused, &cancel, |_| {}).unwrap();
    assert!(!summary.complete);
    assert!(
        summary
            .failures
            .values()
            .any(|error| error.contains("Preserved soundtrack differs")),
        "{:?}",
        summary.failures
    );
    assert_eq!(refused.renders, 0);
    assert!(!resumed.contains_verified(edit).unwrap());
    assert!(!resumed.contains_verified(&cut).unwrap());
    assert_eq!(resumed.manifest.artifacts[wave].sha256, changed_sha);
    assert_eq!(fs::read(path).unwrap(), changed);
    assert_eq!(fs::read(source).unwrap(), source_bytes);
}

#[test]
fn gif_projection_uses_its_own_dimensions_for_new_aspect_or_larger_output() {
    for gif_size in [
        Dimensions {
            width: 16,
            height: 32,
        },
        Dimensions {
            width: 64,
            height: 32,
        },
    ] {
        let fixture = Fixture::new();
        let mut settings = fast_settings();
        settings.video_size = Dimensions {
            width: 32,
            height: 16,
        };
        settings.gif_size = gif_size;
        settings.stills = false;
        settings.cinematic = false;
        settings.combined_film = false;
        let mut store = RunStore::create(&fixture.run_path(), fixture.plan(settings)).unwrap();
        let mut renderer = SyntheticFrames::new(&fixture.draft);
        let summary =
            run::execute(&mut store, &mut renderer, &AtomicBool::new(false), |_| {}).unwrap();
        assert!(summary.complete, "{:?}", summary.failures);
        assert_eq!(
            renderer
                .requested_dimensions
                .iter()
                .filter(|&&size| size == gif_size)
                .count(),
            3 * 2 * 2,
            "Every GIF sample requires its requested projection and resolution"
        );
        assert_eq!(renderer.renders, 3 * 2 * (4 + 2));
        for look in &store.plan.looks {
            for motion in ["standing", "turntable"] {
                let path = store.path(&format!("{}/{motion}.gif", look.id)).unwrap();
                let mut options = gif::DecodeOptions::new();
                options.set_color_output(gif::ColorOutput::RGBA);
                let mut reader = options.read_info(fs::File::open(path).unwrap()).unwrap();
                assert_eq!(u32::from(reader.width()), gif_size.width);
                assert_eq!(u32::from(reader.height()), gif_size.height);
                let first = reader.read_next_frame().unwrap().unwrap();
                assert_eq!(u32::from(first.width), gif_size.width);
                assert_eq!(u32::from(first.height), gif_size.height);
                let bottom = first
                    .buffer
                    .chunks_exact(4)
                    .skip((gif_size.width * (gif_size.height - 4)) as usize)
                    .map(|pixel| u64::from(pixel[1]))
                    .sum::<u64>();
                let average = bottom as f64 / f64::from(gif_size.width * 4);
                // The fixture's native y-gradient reaches 155 at height32.
                // Stretching/upscaling the height16 video can never exceed75,
                // even with GIF palette quantization and dithering.
                assert!(
                    average > 100.,
                    "GIF reused the smaller video projection: {average}"
                );
            }
        }
    }
}

#[test]
fn legacy_music_plan_defaults_reopen_without_fingerprint_drift() {
    let fixture = Fixture::new();
    let (mut plan, source_bytes) = musical_plan(&fixture);
    let music = plan.music.as_mut().unwrap();
    music.trim_end_ms = None;
    music.memory_limit_bytes = 512 * 1024 * 1024;
    let fingerprint = plan.fingerprint().unwrap();
    let store = RunStore::create(&fixture.run_path(), plan).unwrap();
    let bytes = fs::read(store.root().join("capture-plan.json")).unwrap();
    let legacy_json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(legacy_json["music"].get("trim_end_ms").is_none());
    assert!(legacy_json["music"].get("memory_limit_bytes").is_none());
    drop(store);
    let reopened = RunStore::open(&fixture.run_path()).unwrap();
    let music = reopened.plan.music.as_ref().unwrap();
    assert_eq!(music.trim_end_ms, None);
    assert_eq!(music.memory_limit_bytes, 512 * 1024 * 1024);
    assert_eq!(reopened.manifest.plan_sha256, fingerprint);
    assert_eq!(reopened.plan.fingerprint().unwrap(), fingerprint);
    assert_eq!(fs::read(&music.path).unwrap(), source_bytes);
}

#[test]
#[ignore = "requires an actual built console binary in EXTERNAL_CAS_CLI; synthetic capture and music only"]
fn native_cli_default_share_omits_private_audio_and_receipts() {
    let executable = std::env::var_os("EXTERNAL_CAS_CLI")
        .expect("Set EXTERNAL_CAS_CLI to the built native console executable");
    let fixture = Fixture::new();
    let (plan, source_bytes) = musical_plan(&fixture);
    let source = plan.music.as_ref().unwrap().path.clone();
    let mut store = RunStore::create(&fixture.run_path(), plan).unwrap();
    assert!(
        run::execute(
            &mut store,
            &mut SyntheticFrames::new(&fixture.draft),
            &AtomicBool::new(false),
            |_| {}
        )
        .unwrap()
        .complete
    );
    let all = store.manifest.artifacts.keys().cloned().collect::<Vec<_>>();
    // Even approving private caches explicitly must not make them default
    // public share selections. The console owns that selection policy.
    store
        .review(&all, Review::Approved, "Fixture review")
        .unwrap();
    drop(store);
    let destination = fixture.root.path().join("public-share");
    let output = std::process::Command::new(executable)
        .arg("share")
        .arg("--run")
        .arg(fixture.run_path())
        .args(["--platform", "tumblr", "--out"])
        .arg(&destination)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "Default share failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(receipt["status"], "prepared_not_published");
    let media = receipt["media"].as_array().unwrap();
    assert_eq!(media.len(), 10);
    assert!(
        media
            .iter()
            .all(|item| item["file"].as_str().unwrap().ends_with(".mp4"))
    );
    let public = fs::read_to_string(destination.join("share.json")).unwrap();
    assert!(public.contains("Synthetic fixture tone"));
    assert!(!public.contains("original-local-music.wav"));
    assert!(!public.contains("soundtrack.wav"));
    assert!(!public.contains("source_pins"));
    assert!(!destination.join("INCOMPLETE").exists());
    assert_eq!(fs::read(source).unwrap(), source_bytes);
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
