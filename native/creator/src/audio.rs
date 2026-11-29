//! Local, deterministic music preparation. No device clock or external process
//! participates in an export. Errors never turn undecodable packets into silence.
use audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Indexing, Resampler};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use symphonia::core::{
    codecs::audio::AudioDecoderOptions,
    formats::{FormatOptions, TrackType, probe::Hint},
    io::MediaSourceStream,
    meta::MetadataOptions,
};

type Result<T> = std::result::Result<T, String>;

/// Creator-authored public attribution. This is separate from the private file
/// path and never infers permission from an audio file's tags or download URL.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MusicCredit {
    pub title: String,
    pub artist: String,
    pub source_url: Option<String>,
    pub license: Option<String>,
    pub attribution: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AudioEdit {
    pub source_path: PathBuf,
    pub expected_source_sha256: Option<String>,
    pub trim_start_ms: u64,
    pub trim_end_ms: Option<u64>,
    pub loop_source: bool,
    pub loop_crossfade_ms: u64,
    pub gain_db: f32,
    pub fade_in_ms: u64,
    pub fade_out_ms: u64,
    /// A sample-peak ceiling. This is not a LUFS or true-peak claim.
    pub peak_ceiling_dbfs: f32,
    pub output_sample_rate: u32,
    /// Exact stereo frames, not interleaved sample count.
    pub output_frames: u64,
    /// Explicit resource budget. Oversize input/output is rejected, never cut.
    pub memory_limit_bytes: u64,
    pub waveform_bins: usize,
    /// When present these replace onset suggestions; positions are output frames.
    pub manual_beat_frames: Vec<u64>,
    pub credit: MusicCredit,
}

impl Default for AudioEdit {
    fn default() -> Self {
        Self {
            source_path: PathBuf::new(),
            expected_source_sha256: None,
            trim_start_ms: 0,
            trim_end_ms: None,
            loop_source: false,
            loop_crossfade_ms: 20,
            gain_db: 0.0,
            fade_in_ms: 300,
            fade_out_ms: 800,
            peak_ceiling_dbfs: -1.0,
            output_sample_rate: 48_000,
            output_frames: 0,
            memory_limit_bytes: 512 * 1024 * 1024,
            waveform_bins: 1024,
            manual_beat_frames: Vec::new(),
            credit: MusicCredit::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WaveformBin {
    pub first_frame: u64,
    pub frames: u64,
    pub minimum: f32,
    pub maximum: f32,
    pub rms: f32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AudioReceipt {
    pub source_sha256: String,
    pub source_sample_rate: u32,
    pub source_channels: usize,
    pub selected_source_frames: u64,
    pub output_frames: u64,
    pub output_sample_rate: u32,
    pub looped: bool,
    pub silence_padding_frames: u64,
    pub peak_before_guard: f32,
    pub peak_after_guard: f32,
    pub peak_guard_scale: f32,
    pub beat_source: String,
    pub credit: MusicCredit,
}

#[derive(Debug)]
pub struct RenderedAudio {
    pub sample_rate: u32,
    pub interleaved_stereo: Vec<f32>,
    pub waveform: Vec<WaveformBin>,
    /// Onset suggestions or exact manual markers, never a promised beat grid.
    pub beats_seconds: Vec<f64>,
    pub receipt: AudioReceipt,
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err("Music operation canceled".into())
    } else {
        Ok(())
    }
}

fn digest(path: &Path, cancel: &AtomicBool) -> Result<String> {
    let mut file = File::open(path).map_err(|e| format!("Cannot open music: {e}"))?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("Music source must be a regular file".into());
    }
    let mut hasher = Sha256::new();
    let mut bytes = [0u8; 64 * 1024];
    loop {
        check_cancel(cancel)?;
        let read = file.read(&mut bytes).map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        hasher.update(&bytes[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// Round the exact rational video duration to the nearest audio sample. Arithmetic
/// is integer-only and independent of how frames happened to be scheduled.
pub fn frames_for_video(
    video_frames: u64,
    fps_num: u32,
    fps_den: u32,
    sample_rate: u32,
) -> Result<u64> {
    if fps_num == 0 || fps_den == 0 || sample_rate == 0 {
        return Err("Video frame rate and audio sample rate must be nonzero".into());
    }
    let numerator = u128::from(video_frames) * u128::from(fps_den) * u128::from(sample_rate);
    u64::try_from((numerator + u128::from(fps_num) / 2) / u128::from(fps_num))
        .map_err(|_| "Audio duration exceeds the supported sample count".into())
}

fn ms_frames(ms: u64, rate: u32) -> Result<u64> {
    u64::try_from(u128::from(ms) * u128::from(rate) / 1000)
        .map_err(|_| "Music trim duration overflow".into())
}

fn validate(edit: &AudioEdit) -> Result<()> {
    if edit.source_path.as_os_str().is_empty() {
        return Err("Choose a local music file".into());
    }
    if !(8_000..=192_000).contains(&edit.output_sample_rate) {
        return Err("Music output sample rate must be between 8000 and 192000 Hz".into());
    }
    if edit.output_frames == 0 {
        return Err("Music output must have a positive duration".into());
    }
    if edit
        .trim_end_ms
        .is_some_and(|end| end <= edit.trim_start_ms)
    {
        return Err("Music trim end must follow trim start".into());
    }
    if !edit.gain_db.is_finite() || !(-96.0..=36.0).contains(&edit.gain_db) {
        return Err("Music gain must be finite and between -96 and +36 dB".into());
    }
    if !edit.peak_ceiling_dbfs.is_finite() || !(-96.0..=0.0).contains(&edit.peak_ceiling_dbfs) {
        return Err("Music sample-peak ceiling must be between -96 and 0 dBFS".into());
    }
    if edit.waveform_bins == 0 || edit.waveform_bins > 65_536 {
        return Err("Waveform resolution must be between 1 and 65536 bins".into());
    }
    if edit.manual_beat_frames.windows(2).any(|w| w[0] >= w[1])
        || edit
            .manual_beat_frames
            .iter()
            .any(|f| *f >= edit.output_frames)
    {
        return Err("Manual beat markers must be sorted, unique and within the output".into());
    }
    let output_bytes = edit
        .output_frames
        .checked_mul(8)
        .ok_or("Music output size overflow")?;
    if output_bytes > edit.memory_limit_bytes / 2 {
        return Err(format!(
            "Music output requires {output_bytes} bytes plus source/resampling buffers; increase the explicit {} byte music memory budget",
            edit.memory_limit_bytes
        ));
    }
    Ok(())
}

struct DecodedMusic {
    samples: Vec<f32>,
    rate: u32,
    channels: usize,
}

fn decode(edit: &AudioEdit, cancel: &AtomicBool) -> Result<DecodedMusic> {
    let file = File::open(&edit.source_path).map_err(|e| e.to_string())?;
    let mut hint = Hint::new();
    if let Some(extension) = edit.source_path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(extension);
    }
    let mut format = symphonia::default::get_probe()
        .probe(
            &hint,
            MediaSourceStream::new(Box::new(file), Default::default()),
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| format!("Cannot read music format: {e}"))?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or("Music contains no audio track")?;
    let parameters = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or("Music track has no audio parameters")?;
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(parameters, &AudioDecoderOptions::default())
        .map_err(|e| format!("Unsupported music codec: {e}"))?;
    let track_id = track.id;
    let mut result = Vec::new();
    let mut scratch: Vec<f32> = Vec::new();
    let mut rate = 0;
    let mut channels = 0;
    let mut seen = 0u64;
    loop {
        check_cancel(cancel)?;
        let Some(packet) = format
            .next_packet()
            .map_err(|e| format!("Music packet read failed: {e}"))?
        else {
            break;
        };
        if packet.track_id != track_id {
            continue;
        }
        let buffer = decoder
            .decode(&packet)
            .map_err(|e| format!("Music decode failed; no packet was silently skipped: {e}"))?;
        let current_rate = buffer.spec().rate();
        let current_channels = buffer.spec().channels().count();
        if current_rate == 0 || !(1..=2).contains(&current_channels) {
            return Err(format!(
                "Music has {current_channels} channels at {current_rate} Hz; select a mono or stereo mix (no channels were discarded)"
            ));
        }
        if rate != 0 && (rate != current_rate || channels != current_channels) {
            return Err("Music changes its sample rate or channel layout midstream; choose a single-format mix".into());
        }
        rate = current_rate;
        channels = current_channels;
        let start = ms_frames(edit.trim_start_ms, rate)?;
        let end = edit.trim_end_ms.map(|v| ms_frames(v, rate)).transpose()?;
        let frames = buffer.frames() as u64;
        let packet_end = seen
            .checked_add(frames)
            .ok_or("Music frame count overflow")?;
        let take_start = start.saturating_sub(seen).min(frames) as usize;
        let take_end = end.unwrap_or(u64::MAX).saturating_sub(seen).min(frames) as usize;
        let additional = take_end
            .saturating_sub(take_start)
            .checked_mul(2)
            .ok_or("Music size overflow")?;
        // Reserve room for output and a second source-sized resampling buffer.
        let source_budget = edit
            .memory_limit_bytes
            .saturating_sub(edit.output_frames * 8)
            / 3;
        let wanted = result
            .len()
            .checked_add(additional)
            .and_then(|n| n.checked_mul(4))
            .ok_or("Music size overflow")?;
        let packet_bytes = buffer
            .samples_interleaved()
            .checked_mul(4)
            .ok_or("Music packet size overflow")?;
        if wanted as u64 > source_budget || packet_bytes as u64 > source_budget {
            return Err(format!(
                "Selected music exceeds the explicit {} byte memory budget; set a shorter trim range or raise the budget (nothing was truncated)",
                edit.memory_limit_bytes
            ));
        }
        if additional != 0 {
            scratch.resize(buffer.samples_interleaved(), 0.0);
            buffer.copy_to_slice_interleaved(&mut scratch);
            result
                .try_reserve(additional)
                .map_err(|e| format!("Cannot reserve music memory: {e}"))?;
            for frame in scratch[take_start * channels..take_end * channels].chunks_exact(channels)
            {
                let left = frame[0];
                let right = frame[channels - 1];
                if !left.is_finite() || !right.is_finite() {
                    return Err("Music contains non-finite samples".into());
                }
                result.extend_from_slice(&[left, right]);
            }
        }
        seen = packet_end;
        if end.is_some_and(|end| seen >= end) {
            break;
        }
    }
    if result.is_empty() {
        return Err("Music trim range contains no decoded samples".into());
    }
    if let Some(end_ms) = edit.trim_end_ms {
        if seen < ms_frames(end_ms, rate)? {
            return Err("Music trim end is beyond the end of the source".into());
        }
    }
    Ok(DecodedMusic {
        samples: result,
        rate,
        channels,
    })
}

pub fn render_edit(edit: &AudioEdit, cancel: &AtomicBool) -> Result<RenderedAudio> {
    validate(edit)?;
    check_cancel(cancel)?;
    let source_sha256 = digest(&edit.source_path, cancel)?;
    if edit
        .expected_source_sha256
        .as_ref()
        .is_some_and(|expected| expected != &source_sha256)
    {
        return Err(
            "Music source changed after selection; review the new file before exporting".into(),
        );
    }
    let decoded = decode(edit, cancel)?;
    if digest(&edit.source_path, cancel)? != source_sha256 {
        return Err("Music source changed during decoding".into());
    }
    let selected_source_frames = (decoded.samples.len() / 2) as u64;
    let source_rate = decoded.rate;
    let source_channels = decoded.channels;
    let samples = if source_rate == edit.output_sample_rate {
        decoded.samples
    } else {
        let frames = decoded.samples.len() / 2;
        let expected_frames = (u128::from(frames as u64) * u128::from(edit.output_sample_rate))
            .div_ceil(u128::from(source_rate));
        let total_bytes =
            (expected_frames + u128::from(edit.output_frames) + u128::from(frames as u64)) * 8;
        if total_bytes > u128::from(edit.memory_limit_bytes) {
            return Err("Resampled music exceeds the explicit memory budget; shorten the trim or raise the budget".into());
        }
        let mut resampler = Fft::<f32>::new(
            source_rate as usize,
            edit.output_sample_rate as usize,
            1024,
            2,
            FixedSync::Both,
        )
        .map_err(|e| format!("Cannot prepare high-quality music resampling: {e}"))?;
        // Use Rubato's chunk interface so cancellation is checked after every
        // FFT block, including the flush. Remove its documented startup delay
        // exactly once after all source samples have been consumed.
        let expected =
            usize::try_from(expected_frames).map_err(|_| "Resampled music is too long")?;
        let delay = resampler.output_delay();
        let capacity = expected
            .checked_add(delay)
            .and_then(|n| n.checked_add(resampler.output_frames_max()))
            .ok_or("Music resampling size overflow")?;
        let buffer_bytes = (capacity as u128 + u128::from(edit.output_frames) + frames as u128) * 8;
        if buffer_bytes > u128::from(edit.memory_limit_bytes) {
            return Err("Music FFT buffers exceed the explicit memory budget".into());
        }
        let mut output = Vec::new();
        output
            .try_reserve_exact(
                capacity
                    .checked_mul(2)
                    .ok_or("Music resampling size overflow")?,
            )
            .map_err(|e| e.to_string())?;
        output.resize(capacity * 2, 0.0);
        let input =
            InterleavedSlice::new(&decoded.samples, 2, frames).map_err(|e| e.to_string())?;
        {
            let mut target =
                InterleavedSlice::new_mut(&mut output, 2, capacity).map_err(|e| e.to_string())?;
            let mut consumed = 0usize;
            let mut produced = 0usize;
            while consumed < frames || produced < expected + delay {
                check_cancel(cancel)?;
                let remaining = frames - consumed;
                let block = resampler.input_frames_next();
                let indexing = Indexing {
                    input_offset: consumed,
                    output_offset: produced,
                    partial_len: (remaining < block).then_some(remaining),
                    active_channels_mask: None,
                };
                let (read, written) = resampler
                    .process_into_buffer(&input, &mut target, Some(&indexing))
                    .map_err(|e| format!("Music resampling failed: {e}"))?;
                if written == 0 {
                    return Err("Music resampler made no progress".into());
                }
                consumed += read.min(remaining);
                produced += written;
            }
        }
        output.copy_within(delay * 2..(delay + expected) * 2, 0);
        output.truncate(expected * 2);
        output
    };
    finish_edit(
        edit,
        samples,
        source_sha256,
        source_rate,
        source_channels,
        selected_source_frames,
        cancel,
    )
}

fn finish_edit(
    edit: &AudioEdit,
    samples: Vec<f32>,
    source_sha256: String,
    source_rate: u32,
    source_channels: usize,
    selected_source_frames: u64,
    cancel: &AtomicBool,
) -> Result<RenderedAudio> {
    let source_frames = samples.len() / 2;
    if source_frames == 0 {
        return Err("Resampled music is empty".into());
    }
    let output_frames =
        usize::try_from(edit.output_frames).map_err(|_| "Music is too long for this host")?;
    let fade_in =
        ms_frames(edit.fade_in_ms, edit.output_sample_rate)?.min(edit.output_frames) as usize;
    let fade_out =
        ms_frames(edit.fade_out_ms, edit.output_sample_rate)?.min(edit.output_frames) as usize;
    let crossfade = usize::try_from(ms_frames(edit.loop_crossfade_ms, edit.output_sample_rate)?)
        .map_err(|_| "Loop crossfade is too long")?;
    if edit.loop_source && crossfade >= source_frames / 2 && crossfade > 0 {
        return Err("Music loop crossfade must be shorter than half of the selected music".into());
    }
    let period = source_frames - if edit.loop_source { crossfade } else { 0 };
    let gain = 10.0f32.powf(edit.gain_db / 20.0);
    let mut result = Vec::new();
    result
        .try_reserve_exact(
            output_frames
                .checked_mul(2)
                .ok_or("Music output length overflow")?,
        )
        .map_err(|e| e.to_string())?;
    let mut peak = 0.0f32;
    for frame in 0..output_frames {
        if frame % 4096 == 0 {
            check_cancel(cancel)?;
        }
        let mut pair = [0.0f32; 2];
        if frame < source_frames && (!edit.loop_source || frame < period) {
            pair.copy_from_slice(&samples[frame * 2..frame * 2 + 2]);
        } else if edit.loop_source {
            let position = (frame - period) % period;
            if position < crossfade {
                let t = (position as f32 + 0.5) / crossfade as f32;
                for channel in 0..2 {
                    pair[channel] = samples[(period + position) * 2 + channel] * (1.0 - t)
                        + samples[position * 2 + channel] * t;
                }
            } else {
                pair.copy_from_slice(&samples[position * 2..position * 2 + 2]);
            }
        }
        let in_gain = if fade_in > 0 && frame < fade_in {
            if fade_in == 1 {
                0.0
            } else {
                frame as f32 / (fade_in - 1) as f32
            }
        } else {
            1.0
        };
        let from_end = output_frames - 1 - frame;
        let out_gain = if fade_out > 0 && from_end < fade_out {
            if fade_out == 1 {
                0.0
            } else {
                from_end as f32 / (fade_out - 1) as f32
            }
        } else {
            1.0
        };
        for value in &mut pair {
            *value *= gain * in_gain * out_gain;
            if !value.is_finite() {
                return Err("Music processing produced non-finite samples".into());
            }
            peak = peak.max(value.abs());
        }
        result.extend_from_slice(&pair);
    }
    let ceiling = 10.0f32.powf(edit.peak_ceiling_dbfs / 20.0);
    let scale = if peak > ceiling { ceiling / peak } else { 1.0 };
    if scale != 1.0 {
        for value in &mut result {
            *value *= scale;
        }
    }
    let waveform = waveform(&result, edit.waveform_bins)?;
    let manual = !edit.manual_beat_frames.is_empty();
    let beats_seconds = if manual {
        edit.manual_beat_frames
            .iter()
            .map(|f| *f as f64 / f64::from(edit.output_sample_rate))
            .collect()
    } else {
        onset_suggestions(&result, edit.output_sample_rate)
    };
    Ok(RenderedAudio {
        sample_rate: edit.output_sample_rate,
        interleaved_stereo: result,
        waveform,
        beats_seconds,
        receipt: AudioReceipt {
            source_sha256,
            source_sample_rate: source_rate,
            source_channels,
            selected_source_frames,
            output_frames: edit.output_frames,
            output_sample_rate: edit.output_sample_rate,
            looped: edit.loop_source && output_frames > period,
            silence_padding_frames: if edit.loop_source {
                0
            } else {
                output_frames.saturating_sub(source_frames) as u64
            },
            peak_before_guard: peak,
            peak_after_guard: peak * scale,
            peak_guard_scale: scale,
            beat_source: if manual {
                "manual"
            } else {
                "energy-onset suggestions; review before beat snapping"
            }
            .into(),
            credit: edit.credit.clone(),
        },
    })
}

pub fn waveform(samples: &[f32], requested_bins: usize) -> Result<Vec<WaveformBin>> {
    if samples.len() % 2 != 0 || requested_bins == 0 || requested_bins > 65_536 {
        return Err("Waveform requires stereo frames and 1–65536 bins".into());
    }
    let frames = samples.len() / 2;
    let count = requested_bins.min(frames);
    let mut bins = Vec::with_capacity(count);
    for bin in 0..count {
        let start = bin * frames / count;
        let end = (bin + 1) * frames / count;
        let mut minimum = f32::INFINITY;
        let mut maximum = f32::NEG_INFINITY;
        let mut energy = 0.0f64;
        for &sample in &samples[start * 2..end * 2] {
            if !sample.is_finite() {
                return Err("Waveform contains non-finite samples".into());
            }
            minimum = minimum.min(sample);
            maximum = maximum.max(sample);
            energy += f64::from(sample) * f64::from(sample);
        }
        bins.push(WaveformBin {
            first_frame: start as u64,
            frames: (end - start) as u64,
            minimum,
            maximum,
            rms: (energy / ((end - start) * 2) as f64).sqrt() as f32,
        });
    }
    Ok(bins)
}

fn onset_suggestions(samples: &[f32], rate: u32) -> Vec<f64> {
    let hop = (rate as usize / 100).max(1);
    let energies: Vec<f64> = samples
        .chunks(hop * 2)
        .map(|chunk| chunk.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / chunk.len() as f64)
        .collect();
    let mut peaks = Vec::new();
    for i in 1..energies.len().saturating_sub(1) {
        let baseline = energies[i.saturating_sub(20)..i].iter().sum::<f64>() / i.min(20) as f64;
        if energies[i] > 0.00001
            && energies[i] > baseline * 1.8
            && energies[i] > energies[i - 1] * 1.15
            && energies[i] >= energies[i + 1]
            && peaks.last().is_none_or(|last: &usize| i - last >= 15)
        {
            peaks.push(i);
        }
    }
    peaks
        .into_iter()
        .map(|i| (i * hop) as f64 / f64::from(rate))
        .collect()
}

/// Read the already edited soundtrack without applying any editing, padding or
/// resampling. One exact-sized PCM allocation is charged to the caller's budget.
/// The file must remain identical to its receipt before and after the read.
pub fn read_wave_master(
    path: &Path,
    expected_sha256: &str,
    expected_frames: u64,
    memory_limit_bytes: u64,
    cancel: &AtomicBool,
) -> Result<Vec<f32>> {
    check_cancel(cancel)?;
    if expected_frames == 0 {
        return Err("Soundtrack receipt must specify a positive sample count".into());
    }
    let bytes = expected_frames
        .checked_mul(8)
        .ok_or("Soundtrack size overflows")?;
    if bytes > memory_limit_bytes {
        return Err(format!(
            "Soundtrack requires {bytes} bytes of PCM, exceeding the explicit {memory_limit_bytes} byte music budget"
        ));
    }
    if digest(path, cancel)? != expected_sha256 {
        return Err("Soundtrack changed since its capture receipt".into());
    }
    let mut reader =
        hound::WavReader::open(path).map_err(|e| format!("Cannot read soundtrack master: {e}"))?;
    let spec = reader.spec();
    if spec.channels != 2
        || spec.sample_rate != 48_000
        || spec.sample_format != hound::SampleFormat::Float
        || spec.bits_per_sample != 32
        || u64::from(reader.duration()) != expected_frames
    {
        return Err("Soundtrack master must be stereo 48 kHz float32 PCM with the exact recorded sample count".into());
    }
    let count = usize::try_from(
        expected_frames
            .checked_mul(2)
            .ok_or("Soundtrack sample count overflows")?,
    )
    .map_err(|_| "Soundtrack exceeds this host's address space")?;
    let mut samples = Vec::new();
    samples
        .try_reserve_exact(count)
        .map_err(|e| format!("Cannot reserve soundtrack memory: {e}"))?;
    for sample in reader.samples::<f32>() {
        if samples.len() % 8192 == 0 {
            check_cancel(cancel)?;
        }
        if samples.len() == count {
            return Err("Soundtrack contains more samples than its receipt".into());
        }
        let sample = sample.map_err(|e| format!("Soundtrack PCM read failed: {e}"))?;
        if !sample.is_finite() || sample.abs() > 1.0 {
            return Err("Soundtrack contains invalid or clipped PCM".into());
        }
        samples.push(sample);
    }
    if samples.len() != count {
        return Err("Soundtrack ended before its recorded sample count".into());
    }
    if digest(path, cancel)? != expected_sha256 {
        return Err("Soundtrack changed while it was read".into());
    }
    Ok(samples)
}

/// Write an independent 32-bit float WAVE master, preserving all processed
/// samples. Refuses overwrite; only a finalized, synced file is published.
pub fn write_wave(path: &Path, audio: &RenderedAudio, cancel: &AtomicBool) -> Result<()> {
    if audio.interleaved_stereo.len() % 2 != 0 {
        return Err("Music samples are not complete stereo frames".into());
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if !parent.is_dir() {
        return Err("Music output parent directory does not exist".into());
    }
    if fs::symlink_metadata(path).is_ok() {
        return Err("Music output already exists".into());
    }
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    {
        let mut writer = hound::WavWriter::new(
            temporary.as_file_mut(),
            hound::WavSpec {
                channels: 2,
                sample_rate: audio.sample_rate,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            },
        )
        .map_err(|e| e.to_string())?;
        for (index, &sample) in audio.interleaved_stereo.iter().enumerate() {
            if index % 8192 == 0 {
                check_cancel(cancel)?;
            }
            writer.write_sample(sample).map_err(|e| e.to_string())?;
        }
        writer.finalize().map_err(|e| e.to_string())?;
    }
    temporary.as_file_mut().flush().map_err(|e| e.to_string())?;
    temporary.as_file().sync_all().map_err(|e| e.to_string())?;
    check_cancel(cancel)?;
    temporary
        .persist_noclobber(path)
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(path: &Path, rate: u32, frames: usize) {
        let mut writer = hound::WavWriter::create(
            path,
            hound::WavSpec {
                channels: 2,
                sample_rate: rate,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            },
        )
        .unwrap();
        for i in 0..frames {
            let value = (std::f32::consts::TAU * 440.0 * i as f32 / rate as f32).sin() * 0.5;
            writer.write_sample(value).unwrap();
            writer.write_sample(-value).unwrap();
        }
        writer.finalize().unwrap();
    }
    #[test]
    fn rational_duration_does_not_accumulate_frame_rounding() {
        assert_eq!(frames_for_video(3600, 60, 1, 48000).unwrap(), 2_880_000);
        assert_eq!(
            frames_for_video(30000, 30000, 1001, 48000).unwrap(),
            48_048_000
        );
        assert!(frames_for_video(1, 0, 1, 48000).is_err());
    }
    #[test]
    fn decode_resample_edit_and_lossless_wave_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("source.wav");
        fixture(&input, 44100, 44100);
        let edit = AudioEdit {
            source_path: input,
            output_frames: 24000,
            trim_start_ms: 200,
            trim_end_ms: Some(800),
            gain_db: 12.0,
            fade_in_ms: 50,
            fade_out_ms: 50,
            ..AudioEdit::default()
        };
        let cancel = AtomicBool::new(false);
        let audio = render_edit(&edit, &cancel).unwrap();
        assert_eq!(audio.interleaved_stereo.len(), 48000);
        assert_eq!(audio.receipt.source_sample_rate, 44100);
        assert_eq!(audio.receipt.selected_source_frames, 26460);
        assert_eq!(&audio.interleaved_stereo[..2], &[0.0, 0.0]);
        assert_eq!(&audio.interleaved_stereo[47998..], &[0.0, 0.0]);
        assert!(audio.receipt.peak_after_guard <= 10.0f32.powf(-1.0 / 20.0) + 0.00001);
        let output = dir.path().join("edited.wav");
        write_wave(&output, &audio, &cancel).unwrap();
        let reader = hound::WavReader::open(&output).unwrap();
        assert_eq!(reader.spec().sample_rate, 48000);
        assert_eq!(
            reader
                .into_samples::<f32>()
                .map(|s| s.unwrap())
                .collect::<Vec<_>>(),
            audio.interleaved_stereo
        );
        assert!(write_wave(&output, &audio, &cancel).is_err());
        let hash = digest(&output, &cancel).unwrap();
        let bytes = audio.interleaved_stereo.len() as u64 * 4;
        assert_eq!(
            read_wave_master(&output, &hash, 24000, bytes, &cancel).unwrap(),
            audio.interleaved_stereo
        );
        assert!(
            read_wave_master(&output, &hash, 24000, bytes - 1, &cancel)
                .unwrap_err()
                .contains("budget")
        );
        assert!(
            read_wave_master(&output, &hash, 23999, bytes, &cancel)
                .unwrap_err()
                .contains("exact recorded sample count")
        );
        assert!(
            read_wave_master(&output, &"0".repeat(64), 24000, bytes, &cancel)
                .unwrap_err()
                .contains("changed")
        );
        assert!(
            read_wave_master(&output, &hash, 24000, bytes, &AtomicBool::new(true))
                .unwrap_err()
                .contains("canceled")
        );
    }
    #[test]
    fn source_changes_cancellation_and_budget_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("source.wav");
        fixture(&input, 48000, 4800);
        let mut edit = AudioEdit {
            source_path: input,
            output_frames: 4800,
            ..AudioEdit::default()
        };
        assert!(
            render_edit(&edit, &AtomicBool::new(true))
                .unwrap_err()
                .contains("canceled")
        );
        edit.expected_source_sha256 = Some("0".repeat(64));
        assert!(
            render_edit(&edit, &AtomicBool::new(false))
                .unwrap_err()
                .contains("changed")
        );
        edit.expected_source_sha256 = None;
        edit.memory_limit_bytes = 100;
        assert!(
            render_edit(&edit, &AtomicBool::new(false))
                .unwrap_err()
                .contains("budget")
        );
    }
    #[test]
    fn loop_and_manual_markers_preserve_exact_duration() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("source.wav");
        fixture(&input, 48000, 4800);
        let edit = AudioEdit {
            source_path: input,
            output_frames: 19200,
            loop_source: true,
            manual_beat_frames: vec![0, 4800, 9600],
            ..AudioEdit::default()
        };
        let audio = render_edit(&edit, &AtomicBool::new(false)).unwrap();
        assert_eq!(audio.interleaved_stereo.len(), 38400);
        assert!(audio.receipt.looped);
        assert_eq!(audio.beats_seconds, vec![0.0, 0.1, 0.2]);
        assert_eq!(audio.waveform.iter().map(|b| b.frames).sum::<u64>(), 19200);
    }
    #[test]
    fn resampling_preserves_an_impulses_timeline_and_the_short_tail() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("impulse.wav");
        let mut writer = hound::WavWriter::create(
            &input,
            hound::WavSpec {
                channels: 1,
                sample_rate: 44100,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            },
        )
        .unwrap();
        for frame in 0..2205 {
            writer
                .write_sample(if frame == 882 { 0.25f32 } else { 0.0 })
                .unwrap();
        }
        writer.finalize().unwrap();
        let edit = AudioEdit {
            source_path: input,
            output_frames: 2400,
            fade_in_ms: 0,
            fade_out_ms: 0,
            ..AudioEdit::default()
        };
        let audio = render_edit(&edit, &AtomicBool::new(false)).unwrap();
        let peak_frame = audio
            .interleaved_stereo
            .chunks_exact(2)
            .enumerate()
            .max_by(|(_, a), (_, b)| a[0].abs().total_cmp(&b[0].abs()))
            .unwrap()
            .0;
        // The FFT filter has a fractional-sample group delay; its integer
        // output_delay convention can place the maximum in the adjacent sample.
        // Compare the complete wrapper output to Rubato's independent whole-
        // clip path, as well as bounding the physical event time to one sample.
        assert!(
            peak_frame.abs_diff(960) <= 1,
            "FFT latency must not shift the music by more than one output sample"
        );
        let input_stereo: Vec<f32> = (0..2205)
            .flat_map(|frame| [if frame == 882 { 0.25 } else { 0.0 }; 2])
            .collect();
        let input_adapter = InterleavedSlice::new(&input_stereo, 2, 2205).unwrap();
        let mut reference = Fft::<f32>::new(44100, 48000, 1024, 2, FixedSync::Both).unwrap();
        let expected = reference
            .process_all(&input_adapter, 2205, None)
            .unwrap()
            .take_data();
        assert_eq!(audio.interleaved_stereo, expected);
        assert_eq!(audio.interleaved_stereo.len(), 4800);
        assert!(
            audio
                .interleaved_stereo
                .chunks_exact(2)
                .all(|pair| pair[0] == pair[1])
        );
        assert_eq!(audio.receipt.source_channels, 1);
        assert_eq!(audio.receipt.silence_padding_frames, 0);
    }
}
