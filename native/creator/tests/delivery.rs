mod common;
use common::{Fixture, fast_settings};
use external_cas_creator::{
    Artifact, Dimensions, FrameRate, Motion, Review, RunStore,
    delivery::{prepare_for_platform, verify_current_delivery},
    hash_file,
    media::{self, AudioTrack, GifWriter, Mp4Writer, VideoOptions},
    preview::{PreviewLimits, PreviewReader},
    publish::{PublishDestination, PublishProfile, preview_from_run},
    run::MasterIndex,
    share::{Platform, ShareArtifact, ShareRequest, export_from_run},
};
use std::{
    fs::{self, File},
    io::{BufReader, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

fn cancel() -> AtomicBool {
    AtomicBool::new(false)
}
fn store(fixture: &Fixture, video_size: Dimensions) -> RunStore {
    let mut settings = fast_settings();
    settings.video_size = video_size;
    settings.standing_ms = 500;
    settings.turntable_ms = 500;
    settings.cinematic_ms = 500;
    settings.gif_fps = FrameRate {
        numerator: 30,
        denominator: 1,
    };
    RunStore::create(&fixture.run_path(), fixture.plan(settings)).unwrap()
}
fn pixels(size: Dimensions, index: u32) -> Vec<u8> {
    [
        30 + index as u8 * 20,
        90 + index as u8 * 10,
        180 - index as u8 * 10,
        255,
    ]
    .repeat((size.width * size.height) as usize)
}
fn noise(size: Dimensions) -> Vec<u8> {
    let mut state = 0xa51e_219bu32;
    let mut pixels = Vec::with_capacity(size.rgba_len().unwrap());
    for _ in 0..size.width * size.height {
        for _ in 0..3 {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            pixels.push(state as u8);
        }
        pixels.push(255);
    }
    pixels
}
fn still(store: &mut RunStore, path: &str, size: Dimensions, rgba: &[u8]) -> Artifact {
    let mut stage = store.stage(path).unwrap();
    media::write_png(stage.file(), size, rgba).unwrap();
    store
        .commit(stage, None, "still", Some(size), Some(1))
        .unwrap()
}
fn soundtrack(store: &mut RunStore, frames: u32) -> AudioTrack {
    let samples = media::audio_samples_for_video(frames, store.plan.settings.fps, 48_000).unwrap();
    let pcm = (0..samples)
        .flat_map(|n| {
            let value = (n as f32 * 440. * std::f32::consts::TAU / 48_000.).sin() * 0.3;
            [value, -value]
        })
        .collect::<Vec<_>>();
    let mut stage = store
        .stage(&format!("audio/{frames}-video-frames/soundtrack.wav"))
        .unwrap();
    {
        let mut writer = hound::WavWriter::new(
            stage.file(),
            hound::WavSpec {
                channels: 2,
                sample_rate: 48_000,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            },
        )
        .unwrap();
        for &sample in &pcm {
            writer.write_sample(sample).unwrap();
        }
        writer.finalize().unwrap();
    }
    store
        .commit(stage, None, "music_master", None, Some(samples))
        .unwrap();
    let mut stage = store
        .stage(&format!("audio/{frames}-video-frames/edit.json"))
        .unwrap();
    stage
        .file()
        .write_all(b"{\"independently_generated_fixture\":true}")
        .unwrap();
    store
        .commit(stage, None, "music_edit_receipt", None, Some(samples))
        .unwrap();
    AudioTrack {
        sample_rate: 48_000,
        interleaved_stereo: pcm,
    }
}
fn video(
    store: &mut RunStore,
    path: &str,
    size: Dimensions,
    frames: u32,
    audio: Option<AudioTrack>,
    look: Option<String>,
    masters: bool,
) -> Artifact {
    let mut stage = store.stage(path).unwrap();
    let mut writer = Mp4Writer::new(
        stage.file(),
        size,
        store.plan.settings.fps,
        frames,
        VideoOptions {
            qp: store.plan.settings.h264_qp,
            ..Default::default()
        },
        audio,
    )
    .unwrap();
    let mut frame_receipts = Vec::new();
    for index in 0..frames {
        let rgba = pixels(size, index);
        writer.push_frame(index, &rgba).unwrap();
        if masters {
            let look = look.as_ref().unwrap();
            let mut frame = store
                .stage(&format!("{look}/masters/standing/{index:08}.png"))
                .unwrap();
            media::write_png(frame.file(), size, &rgba).unwrap();
            frame_receipts.push(store.commit_master(frame, look, size).unwrap());
        }
    }
    writer.finish().unwrap();
    let artifact = store
        .commit(
            stage,
            look.clone(),
            "standing",
            Some(size),
            Some(frames.into()),
        )
        .unwrap();
    if masters {
        let look = look.unwrap();
        let index = MasterIndex {
            schema: 1,
            look_id: look.clone(),
            motion: Motion::Standing,
            fps: store.plan.settings.fps,
            dimensions: size,
            frames: frame_receipts,
        };
        let mut stage = store
            .stage(&format!("{look}/masters/standing/index.json"))
            .unwrap();
        serde_json::to_writer(stage.file(), &index).unwrap();
        store
            .commit(
                stage,
                Some(look),
                "master_index",
                Some(size),
                Some(frames.into()),
            )
            .unwrap();
    }
    artifact
}
fn approve(store: &mut RunStore, path: &str) {
    store
        .review(
            &[path.into()],
            Review::Approved,
            "Independent fixture reviewed",
        )
        .unwrap();
}
fn request(artifact: &Artifact) -> ShareRequest {
    ShareRequest {
        platform: Platform::X,
        title: "Fixture".into(),
        caption: "Explicit test derivative".into(),
        tags: vec![],
        credits: vec![],
        artifacts: vec![ShareArtifact {
            relative_path: artifact.path.clone(),
            expected_sha256: artifact.sha256.clone(),
            approved: true,
            look_label: "Fixture".into(),
            alt_text: "Native codec fixture".into(),
        }],
    }
}
fn audio_packets(path: &Path) -> Vec<Vec<u8>> {
    let file = File::open(path).unwrap();
    let size = file.metadata().unwrap().len();
    let mut reader = mp4::Mp4Reader::read_header(BufReader::new(file), size).unwrap();
    let track = reader
        .moov
        .traks
        .iter()
        .find(|t| t.mdia.minf.stbl.stsd.mp4a.is_some())
        .unwrap();
    let id = track.tkhd.track_id;
    let count = track.mdia.minf.stbl.stsz.sample_count;
    (1..=count)
        .map(|i| reader.read_sample(id, i).unwrap().unwrap().bytes.to_vec())
        .collect()
}

#[test]
fn oversized_png_is_pending_lossless_encoded_copy_and_regeneration_retires_its_approval() {
    let fixture = Fixture::new();
    let mut store = store(
        &fixture,
        Dimensions {
            width: 16,
            height: 16,
        },
    );
    let size = Dimensions {
        width: 1280,
        height: 1536,
    };
    let original = still(&mut store, "images/premium.png", size, &noise(size));
    assert!(
        original.bytes > 5_000_000,
        "Fixture must exercise actual byte-budget reduction"
    );
    approve(&mut store, &original.path);
    store.manifest.complete = true;
    store.save().unwrap();
    let original_bytes = fs::read(store.path(&original.path).unwrap()).unwrap();
    let mut progress = Vec::new();
    let summary = prepare_for_platform(
        &mut store,
        Platform::X,
        &[original.path.clone()],
        &cancel(),
        &mut |s| progress.push(s),
    )
    .unwrap();
    assert_eq!(summary.artifacts.len(), 1);
    let output = &summary.artifacts[0];
    assert_eq!(output.kind, "delivery_still");
    assert_eq!(output.review, Review::Pending);
    assert!(
        output
            .path
            .starts_with(&format!("delivery/x/{}/", original.sha256))
    );
    assert!(output.bytes <= 5_000_000);
    let actual = image::open(store.path(&output.path).unwrap()).unwrap();
    assert_eq!(
        (actual.width(), actual.height()),
        (
            output.dimensions.unwrap().width,
            output.dimensions.unwrap().height
        )
    );
    assert!(actual.width() < size.width && actual.height() < size.height);
    assert_eq!(
        fs::read(store.path(&original.path).unwrap()).unwrap(),
        original_bytes
    );
    assert!(store.manifest.complete);
    let receipt = verify_current_delivery(&store, output, &cancel()).unwrap();
    assert!(receipt.attempts >= 2);
    assert_eq!(receipt.byte_limit, 5_000_000);
    assert_eq!(receipt.source.sha256, original.sha256);
    let blocked = fixture.root.path().join("pending-share");
    assert!(export_from_run(&store, &blocked, &request(output), &cancel()).is_err());
    assert!(!blocked.exists());
    approve(&mut store, &output.path);
    let revision = store.manifest.revision;
    progress.clear();
    let cached = prepare_for_platform(
        &mut store,
        Platform::X,
        &[original.path.clone()],
        &cancel(),
        &mut |s| progress.push(s),
    )
    .unwrap();
    assert_eq!(cached.artifacts[0].sha256, output.sha256);
    assert_eq!(cached.artifacts[0].review, Review::Approved);
    assert_eq!(store.manifest.revision, revision);
    assert!(progress.iter().all(|s| !s.starts_with("Preparing")));
    let pack = fixture.root.path().join("approved-share");
    export_from_run(&store, &pack, &request(output), &cancel()).unwrap();
    let mut profile = PublishProfile::defaults(Platform::X).unwrap();
    profile.destination = PublishDestination::X {
        user_id: "42".into(),
    };
    preview_from_run(&store, &pack, &profile, &cancel()).unwrap();
    // Current parent bytes are a real lineage boundary, even when the delivery
    // itself still hashes correctly.
    fs::write(store.path(&original.path).unwrap(), b"changed original").unwrap();
    assert!(verify_current_delivery(&store, output, &cancel()).is_err());
    fs::write(store.path(&original.path).unwrap(), &original_bytes).unwrap();
    store.invalidate(&[original.path.clone()]).unwrap();
    assert!(!store.manifest.artifacts.contains_key(&output.path));
    assert!(
        store
            .manifest
            .artifacts
            .values()
            .any(|a| a.path.starts_with("history/")
                && a.path.ends_with(&output.path)
                && a.review == Review::Approved)
    );
    assert!(preview_from_run(&store, &pack, &profile, &cancel()).is_err());
    let mut stage = store.stage(&original.path).unwrap();
    stage.file().write_all(&original_bytes).unwrap();
    store
        .commit(stage, None, "still", Some(size), Some(1))
        .unwrap();
    let regenerated = prepare_for_platform(
        &mut store,
        Platform::X,
        &[original.path.clone()],
        &cancel(),
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(regenerated.artifacts[0].path, output.path);
    assert_eq!(regenerated.artifacts[0].review, Review::Pending);
    assert!(
        export_from_run(
            &store,
            &fixture.root.path().join("stale-approval"),
            &request(output),
            &cancel()
        )
        .is_err()
    );
}

#[test]
fn fitting_sources_and_non_transforming_sites_keep_original_bytes_and_review() {
    let fixture = Fixture::new();
    let mut store = store(
        &fixture,
        Dimensions {
            width: 16,
            height: 16,
        },
    );
    let size = Dimensions {
        width: 16,
        height: 32,
    };
    let original = still(&mut store, "images/fits.png", size, &pixels(size, 0));
    approve(&mut store, &original.path);
    let revision = store.manifest.revision;
    let hash = hash_file(&store.path(&original.path).unwrap()).unwrap();
    for platform in [
        Platform::X,
        Platform::Tumblr,
        Platform::CurseForge,
        Platform::LoversLab,
        Platform::ModTheSims,
    ] {
        let summary = prepare_for_platform(
            &mut store,
            platform,
            &[original.path.clone()],
            &cancel(),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(summary.artifacts[0].path, original.path);
        assert_eq!(summary.artifacts[0].review, Review::Approved);
        assert!(!summary.notices.is_empty());
    }
    assert_eq!(store.manifest.revision, revision);
    assert_eq!(
        hash_file(&store.path(&original.path).unwrap()).unwrap(),
        hash
    );
    assert!(!store.root().join("delivery").exists());
    assert!(prepare_for_platform(&mut store, Platform::X, &[], &cancel(), &mut |_| {}).is_err());
    assert!(
        prepare_for_platform(
            &mut store,
            Platform::X,
            &[original.path.clone(), original.path],
            &cancel(),
            &mut |_| {}
        )
        .is_err()
    );
}

#[test]
fn portrait_gif_keeps_every_exact_centisecond_delay_and_binary_transparency() {
    let fixture = Fixture::new();
    let mut store = store(
        &fixture,
        Dimensions {
            width: 16,
            height: 16,
        },
    );
    let size = Dimensions {
        width: 64,
        height: 1282,
    };
    let mut stage = store.stage("looks/portrait.gif").unwrap();
    let mut writer =
        GifWriter::new(stage.file(), size, store.plan.settings.gif_fps, 3, 100).unwrap();
    for index in 0..3 {
        let mut rgba = pixels(size, index);
        for row in 0..size.height {
            rgba[(row * size.width * 4) as usize..(row * size.width * 4 + 4) as usize]
                .copy_from_slice(&[255, 0, 0, 0]);
        }
        writer.push_frame(index, &rgba).unwrap();
    }
    writer.finish().unwrap();
    let original = store
        .commit(stage, None, "standing_gif", Some(size), Some(3))
        .unwrap();
    let bytes = fs::read(store.path(&original.path).unwrap()).unwrap();
    let summary = prepare_for_platform(
        &mut store,
        Platform::X,
        &[original.path.clone()],
        &cancel(),
        &mut |_| {},
    )
    .unwrap();
    let output = &summary.artifacts[0];
    assert_eq!(output.kind, "delivery_gif");
    assert_eq!(output.frames, Some(3));
    assert_eq!(output.review, Review::Pending);
    let mut before = PreviewReader::open(
        &store.path(&original.path).unwrap(),
        PreviewLimits::default(),
    )
    .unwrap();
    let mut after =
        PreviewReader::open(&store.path(&output.path).unwrap(), PreviewLimits::default()).unwrap();
    assert_eq!(after.info().frame_count, 3);
    assert!(after.info().width <= 1280 && after.info().height <= 1080);
    assert_eq!(
        after.info().duration_seconds,
        before.info().duration_seconds
    );
    let mut green = Vec::new();
    for index in 0..3 {
        assert_eq!(
            before.frame_timing(index).unwrap(),
            after.frame_timing(index).unwrap()
        );
        let decoded = after.frame_by_index_with_cancel(index, &cancel()).unwrap();
        assert_eq!(decoded.frame_index, index);
        assert!(
            decoded
                .rgba
                .chunks_exact(4)
                .all(|p| p[3] == 0 || p[3] == 255)
        );
        let at = ((decoded.height / 2 * decoded.width + decoded.width / 2) * 4) as usize;
        green.push(decoded.rgba[at + 1]);
        before.frame_by_index_with_cancel(index, &cancel()).unwrap();
    }
    assert!(
        green.windows(2).all(|w| w[0] < w[1]),
        "Every distinct source frame must survive"
    );
    assert_eq!(
        fs::read(store.path(&original.path).unwrap()).unwrap(),
        bytes
    );
    assert!(after.frame_by_index_with_cancel(3, &cancel()).is_err());
    assert!(after.frame_timing(3).is_err());
}

#[test]
fn video_decoder_copy_retains_fps_frames_exact_audio_packets_and_baked_cache_independence() {
    let fixture = Fixture::new();
    let size = Dimensions {
        width: 16,
        height: 16,
    };
    let mut store = store(&fixture, size);
    let audio = soundtrack(&mut store, 5);
    let wave = store.path("audio/5-video-frames/soundtrack.wav").unwrap();
    let original_wave = fs::read(&wave).unwrap();
    let original = video(
        &mut store,
        "looks/standing.mp4",
        size,
        5,
        Some(audio),
        None,
        false,
    );
    let original_bytes = fs::read(store.path(&original.path).unwrap()).unwrap();
    let summary = prepare_for_platform(
        &mut store,
        Platform::X,
        &[original.path.clone()],
        &cancel(),
        &mut |_| {},
    )
    .unwrap();
    let output = &summary.artifacts[0];
    assert_eq!(output.kind, "delivery_video");
    assert_eq!(output.frames, Some(5));
    assert_eq!(
        output.dimensions,
        Some(Dimensions {
            width: 32,
            height: 32
        })
    );
    let receipt = verify_current_delivery(&store, output, &cancel()).unwrap();
    assert_eq!(receipt.fps, Some(store.plan.settings.fps));
    assert_eq!(receipt.h264_qp, Some(store.plan.settings.h264_qp));
    assert_eq!(receipt.audio_samples_per_channel, 24_000);
    assert!(receipt.audio_master.is_some());
    assert!(receipt.master_indexes.is_empty());
    assert_eq!(
        audio_packets(&store.path(&output.path).unwrap()),
        audio_packets(&store.path(&original.path).unwrap()),
        "Identical verified PCM and AAC settings must preserve every audio packet"
    );
    let mut reader =
        PreviewReader::open(&store.path(&output.path).unwrap(), PreviewLimits::default()).unwrap();
    assert!(reader.info().has_audio);
    assert_eq!(reader.info().duration_seconds, 0.5);
    for index in 0..5 {
        let frame = reader.frame_by_index_with_cancel(index, &cancel()).unwrap();
        assert_eq!(frame.frame_index, index);
        let center = (16 * 32 + 16) * 4;
        assert!(frame.rgba[center].abs_diff(30 + index as u8 * 20) < 12);
        assert!(
            frame.rgba[0] < 8,
            "Black padding must preserve the complete original, not stretch it"
        );
    }
    assert_eq!(fs::read(&wave).unwrap(), original_wave);
    assert_eq!(
        fs::read(store.path(&original.path).unwrap()).unwrap(),
        original_bytes
    );
    approve(&mut store, &output.path);
    fs::remove_file(&wave).unwrap();
    fs::remove_file(store.path("audio/5-video-frames/edit.json").unwrap()).unwrap();
    verify_current_delivery(&store, &store.manifest.artifacts[&output.path], &cancel()).unwrap();
    let cached = prepare_for_platform(
        &mut store,
        Platform::X,
        &[original.path],
        &cancel(),
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(cached.artifacts[0].review, Review::Approved);
    export_from_run(
        &store,
        &fixture.root.path().join("baked-audio-share"),
        &request(output),
        &cancel(),
    )
    .unwrap();
}

#[test]
fn missing_soundtrack_and_temporally_invalid_sources_never_silently_mute_or_drop_frames() {
    let fixture = Fixture::new();
    let size = Dimensions {
        width: 16,
        height: 16,
    };
    let mut store = store(&fixture, size);
    let samples = media::audio_samples_for_video(5, store.plan.settings.fps, 48_000).unwrap();
    let original = video(
        &mut store,
        "looks/audio.mp4",
        size,
        5,
        Some(AudioTrack {
            sample_rate: 48_000,
            interleaved_stereo: vec![0.05; samples as usize * 2],
        }),
        None,
        false,
    );
    let count = store.manifest.artifacts.len();
    let error = prepare_for_platform(
        &mut store,
        Platform::X,
        &[original.path],
        &cancel(),
        &mut |_| {},
    )
    .unwrap_err();
    assert!(error.contains("soundtrack cache is missing"), "{error}");
    assert_eq!(store.manifest.artifacts.len(), count);
    let short = video(&mut store, "looks/short.mp4", size, 2, None, None, false);
    let error = prepare_for_platform(
        &mut store,
        Platform::X,
        &[short.path],
        &cancel(),
        &mut |_| {},
    )
    .unwrap_err();
    assert!(error.contains("0.5 seconds"), "{error}");
    let gif_size = Dimensions {
        width: 1,
        height: 1,
    };
    let mut stage = store.stage("looks/long.gif").unwrap();
    let mut writer = GifWriter::new(
        stage.file(),
        gif_size,
        store.plan.settings.gif_fps,
        351,
        100,
    )
    .unwrap();
    for index in 0..351 {
        writer.push_frame(index, &[20, 40, 60, 255]).unwrap();
    }
    writer.finish().unwrap();
    let gif = store
        .commit(stage, None, "standing_gif", Some(gif_size), Some(351))
        .unwrap();
    let error = prepare_for_platform(&mut store, Platform::X, &[gif.path], &cancel(), &mut |_| {})
        .unwrap_err();
    assert!(error.contains("350 frames"), "{error}");
    assert!(!store.root().join("delivery").exists());
}

#[test]
fn native_lossless_sequence_is_preferred_and_remains_optional_after_completed_copy() {
    let fixture = Fixture::new();
    let size = Dimensions {
        width: 16,
        height: 16,
    };
    let mut store = store(&fixture, size);
    let look = store.plan.looks[0].id.clone();
    let path = format!("{look}/standing.mp4");
    let original = video(&mut store, &path, size, 5, None, Some(look.clone()), true);
    let first_frame = store
        .path(&format!("{look}/masters/standing/00000000.png"))
        .unwrap();
    let good = fs::read(&first_frame).unwrap();
    fs::write(&first_frame, b"bad cached master").unwrap();
    assert!(
        prepare_for_platform(
            &mut store,
            Platform::X,
            &[path.clone()],
            &cancel(),
            &mut |_| {}
        )
        .is_err()
    );
    fs::write(&first_frame, &good).unwrap();
    let summary = prepare_for_platform(
        &mut store,
        Platform::X,
        &[path.clone()],
        &cancel(),
        &mut |_| {},
    )
    .unwrap();
    let output = &summary.artifacts[0];
    let receipt = verify_current_delivery(&store, output, &cancel()).unwrap();
    assert_eq!(receipt.master_indexes.len(), 1);
    assert_eq!(receipt.source.sha256, original.sha256);
    assert!(
        summary
            .notices
            .iter()
            .any(|n| n.contains("Verified lossless"))
    );
    approve(&mut store, &output.path);
    fs::remove_dir_all(store.root().join(format!("{look}/masters"))).unwrap();
    let before = store.manifest.revision;
    let cached =
        prepare_for_platform(&mut store, Platform::X, &[path], &cancel(), &mut |_| {}).unwrap();
    assert_eq!(cached.artifacts[0].review, Review::Approved);
    assert_eq!(store.manifest.revision, before);
    export_from_run(
        &store,
        &fixture.root.path().join("baked-master-share"),
        &request(output),
        &cancel(),
    )
    .unwrap();
}

#[test]
fn oversized_portrait_video_is_letterboxed_without_crop_and_cancel_never_publishes_partial_media() {
    let fixture = Fixture::new();
    let size = Dimensions {
        width: 32,
        height: 1296,
    };
    let mut store = store(&fixture, size);
    let original = video(&mut store, "looks/tall.mp4", size, 5, None, None, false);
    let hash = hash_file(&store.path(&original.path).unwrap()).unwrap();
    let stop = AtomicBool::new(false);
    let error = prepare_for_platform(
        &mut store,
        Platform::X,
        &[original.path.clone()],
        &stop,
        &mut |message| {
            if message.contains("frame 1/") {
                stop.store(true, Ordering::Relaxed);
            }
        },
    )
    .unwrap_err();
    assert!(error.contains("canceled"));
    assert!(
        store
            .manifest
            .artifacts
            .values()
            .all(|a| !a.kind.starts_with("delivery_"))
    );
    assert_eq!(
        hash_file(&store.path(&original.path).unwrap()).unwrap(),
        hash
    );
    let summary = prepare_for_platform(
        &mut store,
        Platform::X,
        &[original.path.clone()],
        &cancel(),
        &mut |_| {},
    )
    .unwrap();
    let output = &summary.artifacts[0];
    let size = output.dimensions.unwrap();
    assert!(size.width >= 32 && size.height <= 1280 && size.height <= 3 * size.width);
    assert_eq!(output.frames, Some(5));
    let receipt = verify_current_delivery(&store, output, &cancel()).unwrap();
    assert_eq!(
        receipt.source_dimensions,
        Dimensions {
            width: 32,
            height: 1296
        }
    );
    assert!(receipt.content_dimensions.width <= 32);
    let mut reader =
        PreviewReader::open(&store.path(&output.path).unwrap(), PreviewLimits::default()).unwrap();
    let frame = reader.frame_by_index_with_cancel(4, &cancel()).unwrap();
    let center = ((frame.height / 2 * frame.width + frame.width / 2) * 4) as usize;
    assert!(frame.rgba[center] > 70);
    assert!(frame.rgba[0] < 10);
    assert_eq!(
        hash_file(&store.path(&original.path).unwrap()).unwrap(),
        hash
    );
}
