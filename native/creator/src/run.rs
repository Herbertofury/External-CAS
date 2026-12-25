//! Finite capture jobs shared by the CLI and native UI. At most one look and
//! two uncompressed render frames are held by the scheduler at a time.
use crate::{
    audio, media,
    store::read_json,
    timeline::{self, FrameSample},
    *,
};
use external_cas_tray::CaptureKind;
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    sync::atomic::{AtomicBool, Ordering},
};

pub trait Renderer {
    fn verify_plan(&self, plan: &CapturePlan) -> Result<()>;
    fn prepare(
        &mut self,
        look: &Look,
        previous: Option<&serde_json::Value>,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(String),
    ) -> Result<serde_json::Value>;
    fn render(
        &mut self,
        sample: FrameSample,
        size: Dimensions,
        transparent: bool,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>>;
    fn verify_sources(&self, cancel: &AtomicBool) -> Result<()>;
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Progress {
    pub phase: String,
    pub look_id: Option<String>,
    pub frame: Option<u32>,
    pub frames: Option<u32>,
    pub completed_artifacts: usize,
    pub message: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunSummary {
    pub complete: bool,
    pub canceled: bool,
    pub artifacts: usize,
    pub failures: std::collections::BTreeMap<String, String>,
}

fn canceled(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err("Capture canceled; verified completed outputs are retained for resume".into())
    } else {
        Ok(())
    }
}
fn emit(
    progress: &mut impl FnMut(Progress),
    store: &RunStore,
    phase: &str,
    look: Option<&Look>,
    frame: Option<(u32, u32)>,
    message: String,
) {
    progress(Progress {
        phase: phase.into(),
        look_id: look.map(|l| l.id.clone()),
        frame: frame.map(|f| f.0),
        frames: frame.map(|f| f.1),
        completed_artifacts: store.manifest.artifacts.len(),
        message,
    });
}

pub fn execute(
    store: &mut RunStore,
    renderer: &mut impl Renderer,
    cancel: &AtomicBool,
    mut progress: impl FnMut(Progress),
) -> Result<RunSummary> {
    renderer.verify_plan(&store.plan)?;
    store.verify()?;
    verify_masters(store)?;
    if let Some(music) = &store.plan.music {
        music.verify()?;
    }
    store.manifest.canceled = false;
    store.manifest.complete = false;
    store.save()?;
    for look in store.plan.looks.clone() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let result = prepare(store, renderer, &look, cancel, &mut progress)
            .and_then(|_| capture_look(store, renderer, &look, cancel, &mut progress));
        match result {
            Ok(()) => {
                store.clear_failure(&look.id)?;
            }
            Err(error) => {
                store.record_failure(&look.id, &error)?;
                emit(&mut progress, store, "failed", Some(&look), None, error);
            }
        }
    }
    for sim in store.plan.inventory.clone() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if !store
            .plan
            .looks
            .iter()
            .any(|look| look.sim_id == sim.sim_id)
        {
            store.record_failure(&format!("sim-{:016x}",sim.sim_id),"This selected Sim has no stored outfits to capture; its empty forms remain in the inventory")?;
            continue;
        }
        if store.plan.settings.stills {
            let key = format!("sim-{:016x}/contact-sheet.png", sim.sim_id);
            match contact_sheet(store, sim.sim_id, cancel) {
                Ok(()) => {
                    store.clear_failure(&key)?;
                }
                Err(error) => {
                    store.record_failure(&key, &error)?;
                }
            }
        }
        if store.plan.settings.combined_film {
            let key = format!("sim-{:016x}/complete-film.mp4", sim.sim_id);
            match combined_film(store, renderer, sim.sim_id, cancel, &mut progress) {
                Ok(()) => {
                    store.clear_failure(&key)?;
                }
                Err(error) => {
                    store.record_failure(&key, &error)?;
                }
            }
        }
    }
    store.manifest.canceled = cancel.load(Ordering::Relaxed);
    store.manifest.complete = !store.manifest.canceled && store.manifest.failures.is_empty();
    store.save()?;
    let summary = RunSummary {
        complete: store.manifest.complete,
        canceled: store.manifest.canceled,
        artifacts: store.manifest.artifacts.len(),
        failures: store.manifest.failures.clone(),
    };
    emit(
        &mut progress,
        store,
        if summary.complete {
            "complete"
        } else if summary.canceled {
            "canceled"
        } else {
            "incomplete"
        },
        None,
        None,
        format!(
            "{} verified artifacts; {} unresolved jobs",
            summary.artifacts,
            summary.failures.len()
        ),
    );
    Ok(summary)
}

fn prepare(
    store: &mut RunStore,
    renderer: &mut impl Renderer,
    look: &Look,
    cancel: &AtomicBool,
    progress: &mut impl FnMut(Progress),
) -> Result<()> {
    canceled(cancel)?;
    let old = store.manifest.look_receipts.get(&look.id).cloned();
    let receipt = renderer.prepare(look, old.as_ref(), cancel, &mut |message| {
        emit(progress, store, "preparing", Some(look), None, message)
    })?;
    let qualified = receipt
        .get("native_qualified")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    store
        .manifest
        .look_receipts
        .insert(look.id.clone(), receipt);
    store.save()?;
    if !qualified && !store.plan.settings.allow_unqualified {
        return Err("This source renderer still reports unqualified appearance gates. Inspect the look receipt; enable preview capture explicitly to export its current appearance.".into());
    }
    renderer.verify_sources(cancel)?;
    Ok(())
}

fn capture_look(
    store: &mut RunStore,
    renderer: &mut impl Renderer,
    look: &Look,
    cancel: &AtomicBool,
    progress: &mut impl FnMut(Progress),
) -> Result<()> {
    let settings = store.plan.settings.clone();
    if settings.stills {
        for kind in [
            CaptureKind::Hero,
            CaptureKind::Front,
            CaptureKind::ThreeQuarter,
            CaptureKind::Side,
            CaptureKind::Back,
            CaptureKind::Portrait,
            CaptureKind::Transparent,
        ] {
            canceled(cancel)?;
            let path = format!("{}/{}", look.id, kind.filename());
            if store.contains_verified(&path)? {
                continue;
            }
            emit(
                progress,
                store,
                "still",
                Some(look),
                None,
                kind.filename().into(),
            );
            let rgba = renderer.render(
                timeline::still_sample(kind)?,
                settings.still_size,
                kind == CaptureKind::Transparent,
                cancel,
            )?;
            let mut output = store.stage(&path)?;
            media::write_png(output.file(), settings.still_size, &rgba)?;
            renderer.verify_sources(cancel)?;
            store.commit(
                output,
                Some(look.id.clone()),
                "still",
                Some(settings.still_size),
                Some(1),
            )?;
        }
    }
    if settings.videos || settings.gifs || settings.keep_frame_masters {
        for motion in Motion::ALL {
            if motion == Motion::Cinematic && !settings.cinematic {
                continue;
            }
            capture_motion(store, renderer, look, motion, cancel, progress)?;
        }
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
pub struct MasterIndex {
    pub schema: u32,
    pub look_id: String,
    pub motion: Motion,
    pub fps: FrameRate,
    pub dimensions: Dimensions,
    pub frames: Vec<Artifact>,
}

fn master_path(look: &Look, motion: Motion, index: u32) -> String {
    format!("{}/masters/{}/{index:08}.png", look.id, motion.name())
}

fn master_frame(
    store: &RunStore,
    renderer: &mut impl Renderer,
    look: &Look,
    motion: Motion,
    index: u32,
    count: u32,
    cancel: &AtomicBool,
) -> Result<(Vec<u8>, Option<Artifact>)> {
    let settings = &store.plan.settings;
    if settings.keep_frame_masters {
        let path = master_path(look, motion, index);
        if let Some(receipt) = store.master_receipt(&path)? {
            if receipt.dimensions != Some(settings.video_size)
                || receipt.look_id.as_ref() != Some(&look.id)
            {
                return Err("Master frame identity differs from this run".into());
            }
            return Ok((
                decode_frame(&store.path(&path)?, settings.video_size)?,
                Some(receipt),
            ));
        }
    }
    let sample = timeline::motion_sample(motion, index, count, settings.fps, settings)?;
    let rgba = renderer.render(sample, settings.video_size, false, cancel)?;
    if rgba.len() != settings.video_size.rgba_len()? {
        return Err("Native renderer returned an invalid frame length".into());
    }
    let receipt = if settings.keep_frame_masters {
        let mut output = store.stage(&master_path(look, motion, index))?;
        media::write_png(output.file(), settings.video_size, &rgba)?;
        Some(store.commit_master(output, &look.id, settings.video_size)?)
    } else {
        None
    };
    Ok((rgba, receipt))
}

fn decode_frame(path: &std::path::Path, size: Dimensions) -> Result<Vec<u8>> {
    let mut reader = image::ImageReader::open(path).map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(size.width);
    limits.max_image_height = Some(size.height);
    limits.max_alloc = Some(size.rgba_len()? as u64 * 2);
    reader.limits(limits);
    let image = reader.decode().map_err(|e| e.to_string())?.into_rgba8();
    if image.dimensions() != (size.width, size.height) {
        return Err("Master frame dimensions changed".into());
    }
    Ok(image.into_raw())
}

fn soundtrack(
    store: &mut RunStore,
    frames: u32,
    cancel: &AtomicBool,
) -> Result<Option<media::AudioTrack>> {
    let Some(choice) = store.plan.music.clone() else {
        return Ok(None);
    };
    choice.verify()?;
    let rate = store.plan.settings.fps;
    let path = format!("audio/{frames}-video-frames/soundtrack.wav");
    let receipt_path = format!("audio/{frames}-video-frames/edit.json");
    let samples =
        audio::frames_for_video(u64::from(frames), rate.numerator, rate.denominator, 48000)?;
    let pcm_bytes = samples.checked_mul(8).ok_or("Soundtrack size overflow")?;
    if pcm_bytes > choice.memory_limit_bytes / 2 {
        return Err(format!(
            "Soundtrack needs {pcm_bytes} bytes plus encoding buffers; increase the music memory budget in a new capture plan"
        ));
    }
    if store.contains_verified(&path)? && store.contains_verified(&receipt_path)? {
        // Reuse the exact edited float PCM for equal-duration cuts. Fades and
        // sample counts are duration-specific; no whole source is decoded again.
        let pcm = audio::read_wave_master(
            &store.path(&path)?,
            &store.manifest.artifacts[&path].sha256,
            samples,
            choice.memory_limit_bytes,
            cancel,
        )?;
        return Ok(Some(media::AudioTrack {
            sample_rate: 48000,
            interleaved_stereo: pcm,
        }));
    }
    let audio = audio::render_edit(
        &audio::AudioEdit {
            source_path: choice.path.clone(),
            expected_source_sha256: Some(choice.sha256.clone()),
            trim_start_ms: choice.trim_start_ms,
            trim_end_ms: choice.trim_end_ms,
            memory_limit_bytes: choice.memory_limit_bytes,
            loop_source: choice.loop_source,
            gain_db: choice.gain_db,
            fade_in_ms: choice.fade_in_ms,
            fade_out_ms: choice.fade_out_ms,
            output_frames: samples,
            credit: audio::MusicCredit {
                title: choice.title.clone(),
                artist: choice.artist.clone(),
                source_url: Some(choice.source_url.clone()),
                license: Some(choice.license.clone()),
                attribution: choice.credit(),
            },
            ..Default::default()
        },
        cancel,
    )?;
    if store.contains_verified(&path)? {
        // A crash can publish the WAVE before its edit receipt. Never attach a
        // newly computed receipt to different preserved PCM, or encode a movie
        // with audio that disagrees with its review soundtrack after an upgrade.
        let preserved = audio::read_wave_master(
            &store.path(&path)?,
            &store.manifest.artifacts[&path].sha256,
            samples,
            choice.memory_limit_bytes,
            cancel,
        )?;
        if preserved != audio.interleaved_stereo {
            return Err("Preserved soundtrack differs from the recovered music edit; keep this capture and create a new run".into());
        }
    } else {
        let mut stage = store.stage(&path)?;
        {
            let mut writer = hound::WavWriter::new(
                stage.file(),
                hound::WavSpec {
                    channels: 2,
                    sample_rate: audio.sample_rate,
                    bits_per_sample: 32,
                    sample_format: hound::SampleFormat::Float,
                },
            )
            .map_err(|e| e.to_string())?;
            for (i, &sample) in audio.interleaved_stereo.iter().enumerate() {
                if i % 8192 == 0 {
                    canceled(cancel)?;
                }
                writer.write_sample(sample).map_err(|e| e.to_string())?;
            }
            writer.finalize().map_err(|e| e.to_string())?;
        }
        store.commit(stage, None, "music_master", None, Some(samples))?;
    }
    if !store.contains_verified(&receipt_path)? {
        let mut stage = store.stage(&receipt_path)?;
        serde_json::to_writer_pretty(stage.file(),&serde_json::json!({"receipt":audio.receipt,"waveform":audio.waveform,"onset_suggestions_seconds":audio.beats_seconds})).map_err(|e|e.to_string())?;
        store.commit(stage, None, "music_edit_receipt", None, Some(samples))?;
    }
    Ok(Some(media::AudioTrack {
        sample_rate: audio.sample_rate,
        interleaved_stereo: audio.interleaved_stereo,
    }))
}

fn capture_motion(
    store: &mut RunStore,
    renderer: &mut impl Renderer,
    look: &Look,
    motion: Motion,
    cancel: &AtomicBool,
    progress: &mut impl FnMut(Progress),
) -> Result<()> {
    let settings = store.plan.settings.clone();
    let count = settings.frame_count(motion)?;
    let video_path = format!("{}/{}.mp4", look.id, motion.name());
    let gif_path = format!("{}/{}.gif", look.id, motion.name());
    let index_path = format!("{}/masters/{}/index.json", look.id, motion.name());
    let video = settings.videos && !store.contains_verified(&video_path)?;
    let gif =
        settings.gifs && motion != Motion::Cinematic && !store.contains_verified(&gif_path)?;
    let masters = settings.keep_frame_masters && !store.contains_verified(&index_path)?;
    if !video && !gif && !masters {
        return Ok(());
    }
    let audio = if video {
        soundtrack(store, count, cancel)?
    } else {
        None
    };
    let mut video_stage = if video {
        Some(store.stage(&video_path)?)
    } else {
        None
    };
    let mut gif_stage = if gif {
        Some(store.stage(&gif_path)?)
    } else {
        None
    };
    let mut video_writer = video_stage
        .as_mut()
        .map(|stage| {
            media::Mp4Writer::new(
                stage.file(),
                settings.video_size,
                settings.fps,
                count,
                media::VideoOptions {
                    qp: settings.h264_qp,
                    ..Default::default()
                },
                audio,
            )
        })
        .transpose()?;
    let gif_count = if gif {
        settings.gif_frame_count(motion)?
    } else {
        0
    };
    let mut gif_writer = gif_stage
        .as_mut()
        .map(|stage| {
            media::GifWriter::new(
                stage.file(),
                settings.gif_size,
                settings.gif_fps,
                gif_count,
                settings.gif_quality,
            )
        })
        .transpose()?;
    let mut master_receipts = Vec::new();
    let (mut vi, mut gi) = (0, 0);
    let video_count = if video || masters { count } else { 0 };
    let reuse_video_for_gif = settings.gif_size.width <= settings.video_size.width
        && settings.gif_size.height <= settings.video_size.height
        && u64::from(settings.gif_size.width) * u64::from(settings.video_size.height)
            == u64::from(settings.video_size.width) * u64::from(settings.gif_size.height);
    // Merge exact rational sample times. Equal timestamps reuse one render;
    // other GIF frames use their own time instead of dropping/duplicating video frames.
    while vi < video_count || gi < gif_count {
        canceled(cancel)?;
        let vt = u128::from(vi)
            * u128::from(settings.fps.denominator)
            * u128::from(settings.gif_fps.numerator);
        let gt = u128::from(gi)
            * u128::from(settings.gif_fps.denominator)
            * u128::from(settings.fps.numerator);
        if vi < video_count && (gi >= gif_count || vt <= gt) {
            let (rgba, receipt) = master_frame(store, renderer, look, motion, vi, count, cancel)?;
            if let Some(receipt) = receipt {
                master_receipts.push(receipt);
            }
            if let Some(writer) = &mut video_writer {
                writer.push_frame(vi, &rgba)?;
            }
            let same_sample = reuse_video_for_gif
                && gi < gif_count
                && vt == gt
                && timeline::motion_sample(motion, vi, count, settings.fps, &settings)?
                    == timeline::motion_sample(motion, gi, gif_count, settings.gif_fps, &settings)?;
            if same_sample {
                let scaled = timeline::resize_rgba(&rgba, settings.video_size, settings.gif_size)?;
                gif_writer
                    .as_mut()
                    .ok_or("GIF writer missing")?
                    .push_frame(gi, &scaled)?;
                gi += 1;
            }
            vi += 1;
            emit(
                progress,
                store,
                "frames",
                Some(look),
                Some((vi, count)),
                motion.name().into(),
            );
        } else {
            let sample =
                timeline::motion_sample(motion, gi, gif_count, settings.gif_fps, &settings)?;
            // Different output compositions need their own camera projection.
            // Never stretch a landscape render into a portrait GIF or silently
            // upscale from a smaller video master.
            let render_size = if reuse_video_for_gif {
                settings.video_size
            } else {
                settings.gif_size
            };
            let rgba = renderer.render(sample, render_size, false, cancel)?;
            let scaled = timeline::resize_rgba(&rgba, render_size, settings.gif_size)?;
            gif_writer
                .as_mut()
                .ok_or("GIF writer missing")?
                .push_frame(gi, &scaled)?;
            gi += 1;
            emit(
                progress,
                store,
                "gif_frames",
                Some(look),
                Some((gi, gif_count)),
                format!("{} GIF", motion.name()),
            );
        }
    }
    if let Some(writer) = video_writer.take() {
        let _ = writer.finish()?;
    }
    if let Some(writer) = gif_writer.take() {
        let _ = writer.finish()?;
    }
    drop(video_writer);
    drop(gif_writer);
    renderer.verify_sources(cancel)?;
    if let Some(stage) = video_stage {
        store.commit(
            stage,
            Some(look.id.clone()),
            motion.name(),
            Some(settings.video_size),
            Some(count.into()),
        )?;
    }
    if let Some(stage) = gif_stage {
        store.commit(
            stage,
            Some(look.id.clone()),
            &format!("{}_gif", motion.name()),
            Some(settings.gif_size),
            Some(gif_count.into()),
        )?;
    }
    if masters {
        let index = MasterIndex {
            schema: SCHEMA_VERSION,
            look_id: look.id.clone(),
            motion,
            fps: settings.fps,
            dimensions: settings.video_size,
            frames: master_receipts,
        };
        let mut stage = store.stage(&index_path)?;
        serde_json::to_writer_pretty(stage.file(), &index).map_err(|e| e.to_string())?;
        store.commit(
            stage,
            Some(look.id.clone()),
            "master_index",
            Some(settings.video_size),
            Some(count.into()),
        )?;
    }
    Ok(())
}

fn contact_sheet(store: &mut RunStore, sim_id: u64, cancel: &AtomicBool) -> Result<()> {
    let path = format!("sim-{sim_id:016x}/contact-sheet.png");
    if store.contains_verified(&path)? {
        return Ok(());
    }
    let looks = store
        .plan
        .looks
        .iter()
        .filter(|l| l.sim_id == sim_id)
        .collect::<Vec<_>>();
    let columns = (looks.len() as u32).min(4);
    let rows = (looks.len() as u32).div_ceil(columns);
    let tile = Dimensions {
        width: 320,
        height: 568,
    };
    let height = rows
        .checked_mul(tile.height)
        .ok_or("Contact sheet height overflow")?;
    let size = Dimensions {
        width: columns * tile.width,
        height,
    };
    if size.rgba_len()? > 512 * 1024 * 1024 {
        return Err("Contact sheet exceeds the 512 MiB review-image budget; use the complete per-look gallery".into());
    }
    let mut canvas = image::RgbaImage::new(size.width, size.height);
    let mut layout = Vec::new();
    for (index, look) in looks.iter().enumerate() {
        canceled(cancel)?;
        let hero = format!("{}/hero.png", look.id);
        if !store.contains_verified(&hero)? {
            return Err(format!(
                "Contact sheet needs verified hero capture for {}",
                look.label()
            ));
        }
        let original_size = store.plan.settings.still_size;
        let rgba = decode_frame(&store.path(&hero)?, original_size)?;
        let image = image::RgbaImage::from_raw(original_size.width, original_size.height, rgba)
            .ok_or("Invalid review thumbnail")?;
        let thumbnail = image::DynamicImage::ImageRgba8(image)
            .thumbnail(tile.width, tile.height)
            .into_rgba8();
        let x = (index as u32 % columns) * tile.width;
        let y = (index as u32 / columns) * tile.height;
        image::imageops::replace(
            &mut canvas,
            &thumbnail,
            i64::from(x + (tile.width - thumbnail.width()) / 2),
            i64::from(y + (tile.height - thumbnail.height()) / 2),
        );
        layout.push(serde_json::json!({"look_id":look.id,"label":look.label(),"column":index as u32%columns,"row":index as u32/columns}));
    }
    let mut stage = store.stage(&path)?;
    media::write_png(stage.file(), size, canvas.as_raw())?;
    store.commit(stage, None, "contact_sheet", Some(size), Some(1))?;
    let layout_path = format!("sim-{sim_id:016x}/contact-sheet-layout.json");
    if !store.path(&layout_path)?.exists() {
        store.write_new_json(&layout_path, &layout)?;
    }
    Ok(())
}

fn combined_film(
    store: &mut RunStore,
    renderer: &mut impl Renderer,
    sim_id: u64,
    cancel: &AtomicBool,
    progress: &mut impl FnMut(Progress),
) -> Result<()> {
    let path = format!("sim-{sim_id:016x}/complete-film.mp4");
    if store.contains_verified(&path)? {
        return Ok(());
    }
    let looks = store
        .plan
        .looks
        .iter()
        .filter(|l| l.sim_id == sim_id)
        .cloned()
        .collect::<Vec<_>>();
    let settings = store.plan.settings.clone();
    let count = settings.frame_count(Motion::Cinematic)?;
    let total = u32::try_from(store.plan.combined_frames(sim_id)?)
        .map_err(|_| "Combined movie exceeds encoder frame count")?;
    let audio = soundtrack(store, total, cancel)?;
    let mut stage = store.stage(&path)?;
    let mut writer = media::Mp4Writer::new(
        stage.file(),
        settings.video_size,
        settings.fps,
        total,
        media::VideoOptions {
            qp: settings.h264_qp,
            ..Default::default()
        },
        audio,
    )?;
    // Only the transition tail is spooled. It is bounded by the chosen overlap,
    // not the complete movie, and avoids keeping dozens of 4K frames in RAM.
    let spool = tempfile::Builder::new()
        .prefix(".creator-transition-")
        .tempdir_in(store.root())
        .map_err(|e| e.to_string())?;
    let mut output_index = 0u32;
    for (look_index, look) in looks.iter().enumerate() {
        prepare(store, renderer, look, cancel, progress)?;
        let overlap = if look_index == 0 {
            0
        } else {
            settings.transition_frames
        };
        let tail = if look_index + 1 == looks.len() {
            0
        } else {
            settings.transition_frames
        };
        for index in 0..count {
            canceled(cancel)?;
            let (mut rgba, _) = master_frame(
                store,
                renderer,
                look,
                Motion::Cinematic,
                index,
                count,
                cancel,
            )?;
            if index < overlap {
                let old = decode_frame(
                    &spool.path().join(format!("{index}.png")),
                    settings.video_size,
                )?;
                let alpha = (index + 1) as f32 / (overlap + 1) as f32;
                rgba = timeline::dissolve_rgba(&old, &rgba, alpha)?;
            }
            if index >= count - tail {
                let target = spool.path().join(format!("{}.png", index - (count - tail)));
                media::write_png(
                    File::create(target).map_err(|e| e.to_string())?,
                    settings.video_size,
                    &rgba,
                )?;
            } else {
                writer.push_frame(output_index, &rgba)?;
                output_index += 1;
                emit(
                    progress,
                    store,
                    "film",
                    Some(look),
                    Some((output_index, total)),
                    "Complete Sim film".into(),
                );
            }
        }
        renderer.verify_sources(cancel)?;
    }
    if output_index != total {
        return Err("Combined film frame accounting differs from its plan".into());
    }
    let _ = writer.finish()?;
    store.commit(
        stage,
        None,
        "complete_film",
        Some(settings.video_size),
        Some(total.into()),
    )?;
    Ok(())
}

/// Validate every lossless frame named by a committed sequence index as well
/// as its index hash. Used by `creator verify` and before resuming captures.
pub fn verify_masters(store: &RunStore) -> Result<usize> {
    let mut count = 0;
    for artifact in store
        .manifest
        .artifacts
        .values()
        .filter(|a| a.kind == "master_index")
    {
        store.verify_artifact(artifact)?;
        let index: MasterIndex = read_json(&store.path(&artifact.path)?)?;
        if index.schema != SCHEMA_VERSION
            || artifact.frames != Some(index.frames.len() as u64)
            || artifact.look_id.as_ref() != Some(&index.look_id)
        {
            return Err("Master sequence identity mismatch".into());
        }
        let look = store
            .plan
            .looks
            .iter()
            .find(|l| l.id == index.look_id)
            .ok_or("Master sequence has no planned look")?;
        if index.frames.len() != store.plan.settings.frame_count(index.motion)? as usize
            || index.dimensions != store.plan.settings.video_size
            || index.fps != store.plan.settings.fps
        {
            return Err("Master sequence timing or dimensions differ from the plan".into());
        }
        for (i, frame) in index.frames.into_iter().enumerate() {
            if frame.path != master_path(look, index.motion, i as u32)
                || frame.look_id.as_ref() != Some(&look.id)
                || frame.dimensions != Some(index.dimensions)
                || frame.kind != "master_frame"
            {
                return Err("Master frame identity/order differs from the sequence".into());
            }
            store.verify_artifact(&frame)?;
            count += 1;
        }
    }
    Ok(count)
}
