//! Explicit platform copies. Masters and source media are read-only; every new
//! delivery remains Pending until reviewed. Spatial reductions are recorded,
//! while frame order, container timing, soundtrack and encoder quality remain.
use crate::{
    Artifact, Dimensions, FrameRate, Motion, Result, RunStore, audio, hex_sha256,
    media::{self, AudioTrack, ColorRange, GifWriter, Mp4Writer, VideoOptions},
    preview::{PreviewLimits, PreviewReader},
    run::MasterIndex,
    share::{self, Platform},
};
use image::GenericImageView;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::File,
    io::{BufReader, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

const PROFILE_VERSION: u32 = 1;
const MAX_ATTEMPTS: u8 = 8;
const MAX_SOURCE_PIXELS: u64 = 40_000_000;
const MAX_RECEIPT_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeliverySummary {
    pub platform: Platform,
    pub artifacts: Vec<Artifact>,
    pub notices: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliverySource {
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
    pub kind: String,
    pub dimensions: Option<Dimensions>,
    pub frames: Option<u64>,
}
impl From<&Artifact> for DeliverySource {
    fn from(a: &Artifact) -> Self {
        Self {
            path: a.path.clone(),
            sha256: a.sha256.clone(),
            bytes: a.bytes,
            kind: a.kind.clone(),
            dimensions: a.dimensions,
            frames: a.frames,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliveryReceipt {
    pub schema: u32,
    pub profile_version: u32,
    pub platform: Platform,
    pub source: DeliverySource,
    pub output: DeliverySource,
    pub source_dimensions: Dimensions,
    pub content_dimensions: Dimensions,
    pub frames: u32,
    pub fps: Option<FrameRate>,
    pub timeline_sha256: String,
    pub duration_ticks: u64,
    pub ticks_per_second: u32,
    pub audio_samples_per_channel: u64,
    pub audio_master: Option<DeliverySource>,
    pub audio_edit_receipt: Option<DeliverySource>,
    pub master_indexes: Vec<DeliverySource>,
    pub h264_qp: Option<u8>,
    pub gif_quality: Option<u8>,
    pub attempts: u8,
    pub byte_limit: u64,
    pub notices: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Still,
    Gif,
    Video,
}
impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Still => "delivery_still",
            Self::Gif => "delivery_gif",
            Self::Video => "delivery_video",
        }
    }
    fn filename(self) -> &'static str {
        match self {
            Self::Still => "still.png",
            Self::Gif => "animation.gif",
            Self::Video => "video.mp4",
        }
    }
}
#[derive(Clone, Copy, Serialize)]
struct Timing {
    start: u64,
    duration: u32,
}
struct Input {
    source: Artifact,
    kind: Kind,
    size: Dimensions,
    frames: u32,
    fps: Option<FrameRate>,
    timing: Vec<Timing>,
    ticks_per_second: u32,
    duration_ticks: u64,
    has_audio: bool,
    color_range: ColorRange,
    decoder: Option<PreviewReader>,
}
struct Masters {
    indexes: Vec<Artifact>,
    sequences: Vec<MasterIndex>,
    frames: Vec<MasterFrame>,
}
struct MasterFrame {
    sequence: usize,
    frame: u32,
    previous: Option<(usize, u32, f32)>,
}
#[derive(Clone, Copy)]
struct Placement {
    canvas: Dimensions,
    content: Dimensions,
}

fn canceled(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err("Platform preparation canceled; originals and completed versions are preserved".into())
    } else {
        Ok(())
    }
}
fn extent(size: Dimensions) -> Result<()> {
    size.rgba_len()?;
    if u64::from(size.width) * u64::from(size.height) > MAX_SOURCE_PIXELS {
        return Err(
            "Delivery input exceeds the explicit 40-million-source-pixel memory budget".into(),
        );
    }
    Ok(())
}
fn json_bytes(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    if bytes.len() as u64 > MAX_RECEIPT_BYTES {
        return Err("Delivery receipt exceeds its explicit memory budget".into());
    }
    Ok(bytes)
}
fn read_json<T: for<'de> Deserialize<'de>>(store: &RunStore, path: &str) -> Result<T> {
    let path = store.path(path)?;
    let file = File::open(path).map_err(|e| e.to_string())?;
    if file.metadata().map_err(|e| e.to_string())?.len() > MAX_RECEIPT_BYTES {
        return Err("Delivery input receipt exceeds its explicit memory budget".into());
    }
    serde_json::from_reader(BufReader::new(file)).map_err(|e| e.to_string())
}
fn image_dimensions(path: &Path) -> Result<Dimensions> {
    let (width, height) = image::ImageReader::open(path)
        .map_err(|e| e.to_string())?
        .with_guessed_format()
        .map_err(|e| e.to_string())?
        .into_dimensions()
        .map_err(|e| e.to_string())?;
    let size = Dimensions { width, height };
    extent(size)?;
    Ok(size)
}
fn decode_image(path: &Path, size: Dimensions) -> Result<Vec<u8>> {
    extent(size)?;
    let mut reader = image::ImageReader::open(path)
        .map_err(|e| e.to_string())?
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(size.width);
    limits.max_image_height = Some(size.height);
    limits.max_alloc = Some(size.rgba_len()? as u64 * 2);
    reader.limits(limits);
    let image = reader.decode().map_err(|e| e.to_string())?.into_rgba8();
    if image.dimensions() != (size.width, size.height) {
        return Err("Delivery image dimensions changed".into());
    }
    Ok(image.into_raw())
}
fn inspect(store: &RunStore, source: &Artifact, cancel: &AtomicBool) -> Result<Input> {
    canceled(cancel)?;
    store.verify_artifact(source)?;
    if !share::is_shareable_artifact(source) {
        return Err("Select current still, GIF or MP4 outputs for platform preparation".into());
    }
    let path = store.path(&source.path)?;
    let extension = path
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let kind=match extension.as_str() {"png"|"jpg"|"jpeg"|"webp"=>Kind::Still,"gif"=>Kind::Gif,"mp4"=>Kind::Video,_=>return Err("Native platform preparation supports PNG/JPEG stills, Creator Studio GIF and H.264 MP4".into())};
    if kind == Kind::Still {
        let size = image_dimensions(&path)?;
        if source.dimensions.is_some_and(|old| old != size) {
            return Err("Still dimensions differ from its run receipt".into());
        }
        return Ok(Input {
            source: source.clone(),
            kind,
            size,
            frames: 1,
            fps: None,
            timing: vec![],
            ticks_per_second: 1,
            duration_ticks: 0,
            has_audio: false,
            color_range: ColorRange::Limited,
            decoder: None,
        });
    }
    let reader = PreviewReader::open(
        &path,
        PreviewLimits {
            max_width: u32::MAX,
            max_height: u32::MAX,
            ..Default::default()
        },
    )?;
    let info = reader.info();
    let size = Dimensions {
        width: info.width,
        height: info.height,
    };
    extent(size)?;
    if source.dimensions.is_some_and(|old| old != size)
        || source
            .frames
            .is_some_and(|n| n != u64::from(info.frame_count))
    {
        return Err("Motion geometry or frame count differs from its run receipt".into());
    }
    let fps = if kind == Kind::Gif {
        store.plan.settings.gif_fps
    } else {
        store.plan.settings.fps
    };
    fps.validate()?;
    let mut timing = Vec::with_capacity(info.frame_count as usize);
    let mut total = 0u64;
    let mut timescale = 0u32;
    for index in 0..info.frame_count {
        canceled(cancel)?;
        let (start, duration, scale) = reader.frame_timing(index)?;
        if start != total || (index != 0 && scale != timescale) {
            return Err("Media timeline is not continuous".into());
        }
        if kind == Kind::Video
            && u128::from(duration) * u128::from(fps.numerator)
                != u128::from(scale) * u128::from(fps.denominator)
        {
            return Err("Video frame rate differs from the immutable capture plan; no frames will be dropped or retimed".into());
        }
        timing.push(Timing { start, duration });
        timescale = scale;
        total = total
            .checked_add(u64::from(duration))
            .ok_or("Delivery timeline overflow")?;
    }
    if kind == Kind::Gif {
        let expected = (u128::from(info.frame_count) * 100 * u128::from(fps.denominator)
            + u128::from(fps.numerator) / 2)
            / u128::from(fps.numerator);
        if timescale != 100 || u128::from(total) != expected {
            return Err("GIF duration differs from the capture plan; prepare a new explicit timing plan instead of retiming it".into());
        }
    }
    if kind == Kind::Video {
        let file = File::open(&path).map_err(|e| e.to_string())?;
        let mp4 = mp4::Mp4Reader::read_header(BufReader::new(file), source.bytes)
            .map_err(|e| e.to_string())?;
        let audio = mp4
            .moov
            .traks
            .iter()
            .filter(|t| t.mdia.minf.stbl.stsd.mp4a.is_some())
            .collect::<Vec<_>>();
        if audio.len() > 1 || mp4.moov.traks.len() != 1 + audio.len() {
            return Err("Delivery refuses to omit additional media tracks".into());
        }
        if let Some(track) = audio.first() {
            let codec = track.mdia.minf.stbl.stsd.mp4a.as_ref().unwrap();
            let samples = media::audio_samples_for_video(info.frame_count, fps, 48_000)?;
            let edit = track.edts.as_ref().and_then(|edts| edts.elst.as_ref());
            let movie = &mp4.moov.mvhd;
            if codec.channelcount != 2
                || codec.samplerate.value() != 48_000
                || track.mdia.mdhd.timescale != 48_000
                // The native AAC encoder has one 1024-sample priming frame.
                // Its exact edit removes priming from the presentation without
                // deleting it from the underlying media sample timeline.
                || track.mdia.mdhd.duration != samples.checked_add(1024).ok_or("AAC duration overflow")?
                || movie.timescale == 0
                || u128::from(movie.duration) * u128::from(timescale)
                    != u128::from(total) * u128::from(movie.timescale)
                || track.tkhd.duration != movie.duration
                || edit.is_none_or(|edit| edit.entries.len() != 1
                    || edit.entries[0].media_time != 1024
                    || edit.entries[0].media_rate != 1
                    || edit.entries[0].media_rate_fraction != 0
                    || edit.entries[0].segment_duration != movie.duration)
            {
                return Err("Video audio differs from the exact stereo 48 kHz Creator Studio soundtrack profile; it will not be replaced or muted".into());
            }
        }
    }
    let input = Input {
        source: source.clone(),
        kind,
        size,
        frames: info.frame_count,
        fps: Some(fps),
        timing,
        ticks_per_second: timescale,
        duration_ticks: total,
        has_audio: info.has_audio,
        color_range: reader.video_color_range().unwrap_or(ColorRange::Limited),
        decoder: Some(reader),
    };
    Ok(input)
}

fn byte_limit(platform: Platform, kind: Kind) -> u64 {
    match (platform, kind) {
        (Platform::X, Kind::Still) => 5_000_000,
        (Platform::X, Kind::Gif) => 15_000_000,
        (Platform::X, Kind::Video) => 2_000_000_000,
        (Platform::Tumblr, Kind::Still) => 20_000_000,
        (Platform::Tumblr, Kind::Gif) => 10_000_000,
        (Platform::Tumblr, Kind::Video) => 500_000_000,
        _ => u64::MAX,
    }
}
fn temporal_profile(platform: Platform, input: &Input) -> Result<()> {
    if platform == Platform::X && input.kind == Kind::Gif && input.frames > 350 {
        return Err("X GIF allows at most 350 frames. Choose an MP4 source; this operation never drops or merges animation frames".into());
    }
    if input.kind == Kind::Video {
        let rate = input.fps.unwrap();
        if platform == Platform::X && u64::from(rate.numerator) > 60 * u64::from(rate.denominator) {
            return Err("X video allows at most 60 fps. This source is preserved; no frame-rate conversion or frame dropping is performed".into());
        }
        let ticks = u128::from(input.duration_ticks);
        let scale = u128::from(input.ticks_per_second);
        if platform == Platform::X && (ticks * 2 < scale || ticks > scale * 1200) {
            return Err("X video requires 0.5 seconds–20 minutes. This operation does not trim or extend the source".into());
        }
        if platform == Platform::Tumblr && ticks > scale * 600 {
            return Err(
                "Tumblr video requires at most 10 minutes. This operation does not trim the source"
                    .into(),
            );
        }
    }
    Ok(())
}
fn fit_size(source: Dimensions, max_width: u32, max_height: u32) -> Dimensions {
    let scale = (f64::from(max_width) / f64::from(source.width))
        .min(f64::from(max_height) / f64::from(source.height))
        .min(1.0);
    Dimensions {
        width: (f64::from(source.width) * scale).floor().max(1.0) as u32,
        height: (f64::from(source.height) * scale).floor().max(1.0) as u32,
    }
}
fn placement(platform: Platform, input: &Input, scale: f64) -> Result<Placement> {
    let mut size = input.size;
    if platform == Platform::X && input.kind == Kind::Video {
        // A narrow/wide source is letterboxed, never cropped or stretched.
        size.width = size.width.max(size.height.div_ceil(3)).max(32);
        size.height = size.height.max(size.width.div_ceil(3)).max(32);
        let (max_width, max_height) = if size.width >= size.height {
            (1280, 1024)
        } else {
            (1024, 1280)
        };
        size = fit_size(size, max_width, max_height);
    } else if platform == Platform::X && input.kind == Kind::Gif {
        size = fit_size(size, 1280, 1080);
        let pixels = u128::from(size.width) * u128::from(size.height) * u128::from(input.frames);
        if pixels > 300_000_000 {
            let shrink = (300_000_000.0 / pixels as f64).sqrt();
            size = fit_size(
                size,
                (f64::from(size.width) * shrink).floor().max(1.0) as u32,
                (f64::from(size.height) * shrink).floor().max(1.0) as u32,
            );
        }
    } else if platform == Platform::Tumblr && input.kind != Kind::Video {
        size = fit_size(size, 9999, 9999);
    }
    size.width = (f64::from(size.width) * scale).floor().max(1.0) as u32;
    size.height = (f64::from(size.height) * scale).floor().max(1.0) as u32;
    if input.kind == Kind::Video {
        size.width = (size.width / 2 * 2).max(if platform == Platform::X { 32 } else { 2 });
        size.height = (size.height / 2 * 2).max(if platform == Platform::X { 32 } else { 2 });
        if platform == Platform::X {
            // Even rounding must not push a boundary aspect outside 1:3–3:1.
            size.width = size.width.max(size.height.div_ceil(3).div_ceil(2) * 2);
            size.height = size.height.max(size.width.div_ceil(3).div_ceil(2) * 2);
        }
    }
    extent(size)?;
    let content = if input.kind == Kind::Video {
        fit_size(input.size, size.width, size.height)
    } else {
        size
    };
    Ok(Placement {
        canvas: size,
        content,
    })
}

// Decode source RGB lazily into linear premultiplied floats. This avoids a
// full-resolution float copy of an 8K still; the separable filter only stores
// its reduced intermediate and output. No transparent-edge dark halos.
struct LinearView<'a> {
    bytes: &'a [u8],
    size: Dimensions,
    table: [f32; 256],
}
impl GenericImageView for LinearView<'_> {
    type Pixel = image::Rgba<f32>;
    fn dimensions(&self) -> (u32, u32) {
        (self.size.width, self.size.height)
    }
    fn get_pixel(&self, x: u32, y: u32) -> Self::Pixel {
        let at = ((u64::from(y) * u64::from(self.size.width) + u64::from(x)) * 4) as usize;
        let p = &self.bytes[at..at + 4];
        let a = f32::from(p[3]) / 255.;
        image::Rgba([
            self.table[p[0] as usize] * a,
            self.table[p[1] as usize] * a,
            self.table[p[2] as usize] * a,
            a,
        ])
    }
}
fn resize(bytes: &[u8], from: Dimensions, to: Placement, binary_alpha: bool) -> Result<Vec<u8>> {
    if bytes.len() != from.rgba_len()? {
        return Err("Delivery source frame has the wrong extent".into());
    }
    let content = if from == to.content {
        bytes.to_vec()
    } else {
        let view = LinearView {
            bytes,
            size: from,
            table: std::array::from_fn(|v| {
                let s = v as f32 / 255.;
                if s <= 0.04045 {
                    s / 12.92
                } else {
                    ((s + 0.055) / 1.055).powf(2.4)
                }
            }),
        };
        let scaled = image::imageops::resize(
            &view,
            to.content.width,
            to.content.height,
            image::imageops::FilterType::Lanczos3,
        );
        let mut rgba = Vec::with_capacity(to.content.rgba_len()?);
        let srgb = |l: f32| {
            let l = l.clamp(0., 1.);
            let s = if l <= 0.0031308 {
                12.92 * l
            } else {
                1.055 * l.powf(1. / 2.4) - 0.055
            };
            (s * 255.).round().clamp(0., 255.) as u8
        };
        for (x, y, p) in scaled.enumerate_pixels() {
            let alpha = p[3].clamp(0., 1.);
            let mut out = if alpha > 0.000001 {
                [
                    srgb(p[0] / alpha),
                    srgb(p[1] / alpha),
                    srgb(p[2] / alpha),
                    (alpha * 255.).round() as u8,
                ]
            } else {
                [0; 4]
            };
            if binary_alpha {
                let sx = ((u64::from(x) * 2 + 1) * u64::from(from.width)
                    / (2 * u64::from(to.content.width)))
                .min(u64::from(from.width - 1));
                let sy = ((u64::from(y) * 2 + 1) * u64::from(from.height)
                    / (2 * u64::from(to.content.height)))
                .min(u64::from(from.height - 1));
                out[3] = bytes[((sy * u64::from(from.width) + sx) * 4 + 3) as usize];
                if out[3] == 0 {
                    out = [0; 4];
                }
            }
            rgba.extend_from_slice(&out);
        }
        rgba
    };
    if to.content == to.canvas {
        return Ok(content);
    }
    let mut canvas =
        [0, 0, 0, 255].repeat((u64::from(to.canvas.width) * u64::from(to.canvas.height)) as usize);
    let x = (to.canvas.width - to.content.width) / 2;
    let y = (to.canvas.height - to.content.height) / 2;
    for row in 0..to.content.height {
        let start = ((u64::from(row + y) * u64::from(to.canvas.width) + u64::from(x)) * 4) as usize;
        let from = (u64::from(row) * u64::from(to.content.width) * 4) as usize;
        canvas[start..start + to.content.width as usize * 4]
            .copy_from_slice(&content[from..from + to.content.width as usize * 4]);
    }
    Ok(canvas)
}

fn verify_pin(store: &RunStore, pin: &DeliverySource) -> Result<()> {
    let artifact = store
        .manifest
        .artifacts
        .get(&pin.path)
        .ok_or("Delivery source is no longer current; prepare a new version")?;
    if DeliverySource::from(artifact) != *pin {
        return Err("Delivery source identity changed; prepare a new version".into());
    }
    store.verify_artifact(artifact)
}
fn master_sequence(
    store: &RunStore,
    path: &str,
    look_id: &str,
    motion: Motion,
    cancel: &AtomicBool,
) -> Result<Option<(Artifact, MasterIndex)>> {
    let Some(artifact) = store.manifest.artifacts.get(path) else {
        return Ok(None);
    };
    if artifact.kind != "master_index" || artifact.look_id.as_deref() != Some(look_id) {
        return Err("Lossless sequence identity differs".into());
    }
    store.verify_artifact(artifact)?;
    let index: MasterIndex = read_json(store, path)?;
    if index.schema != crate::SCHEMA_VERSION
        || index.look_id != look_id
        || index.motion != motion
        || index.dimensions != store.plan.settings.video_size
        || index.fps != store.plan.settings.fps
        || index.frames.len() != store.plan.settings.frame_count(motion)? as usize
        || artifact.frames != Some(index.frames.len() as u64)
    {
        return Err("Lossless sequence differs from the capture plan".into());
    }
    for (i, frame) in index.frames.iter().enumerate() {
        canceled(cancel)?;
        if frame.path != format!("{look_id}/masters/{}/{i:08}.png", motion.name())
            || frame.kind != "master_frame"
            || frame.look_id.as_deref() != Some(look_id)
            || frame.dimensions != Some(index.dimensions)
            || frame.frames != Some(1)
        {
            return Err("Lossless frame identity or order differs".into());
        }
        let sidecar = store
            .master_receipt(&frame.path)?
            .ok_or("A recorded lossless frame is missing")?;
        if DeliverySource::from(&sidecar) != DeliverySource::from(frame) {
            return Err("Lossless frame sidecar differs from its sequence".into());
        }
        store.verify_artifact(frame)?;
    }
    Ok(Some((artifact.clone(), index)))
}
fn masters(store: &RunStore, input: &Input, cancel: &AtomicBool) -> Result<Option<Masters>> {
    if input.kind == Kind::Still {
        return Ok(None);
    };
    let motion = match input.source.kind.as_str() {
        "standing" | "standing_gif" => Some(Motion::Standing),
        "turntable" | "turntable_gif" => Some(Motion::Turntable),
        "cinematic" | "cinematic_gif" => Some(Motion::Cinematic),
        _ => None,
    };
    if let (Some(motion), Some(look_id)) = (motion, input.source.look_id.as_deref()) {
        let path = format!("{look_id}/masters/{}/index.json", motion.name());
        let Some((artifact, index)) = master_sequence(store, &path, look_id, motion, cancel)?
        else {
            return Ok(None);
        };
        if index.frames.len() != input.frames as usize || Some(index.fps) != input.fps {
            return Ok(None);
        };
        if input.kind == Kind::Video && index.dimensions != input.size {
            return Err("Lossless video geometry differs from its current output".into());
        }
        if input.kind == Kind::Gif
            && (index.dimensions.width < input.size.width
                || index.dimensions.height < input.size.height
                || u64::from(index.dimensions.width) * u64::from(input.size.height)
                    != u64::from(index.dimensions.height) * u64::from(input.size.width))
        {
            return Ok(None);
        };
        return Ok(Some(Masters {
            indexes: vec![artifact],
            sequences: vec![index],
            frames: (0..input.frames)
                .map(|frame| MasterFrame {
                    sequence: 0,
                    frame,
                    previous: None,
                })
                .collect(),
        }));
    }
    if input.source.kind != "complete_film" {
        return Ok(None);
    };
    let Some(sim) = store
        .plan
        .inventory
        .iter()
        .find(|sim| input.source.path == format!("sim-{:016x}/complete-film.mp4", sim.sim_id))
    else {
        return Err("Complete film does not match a planned Sim".into());
    };
    let looks = store
        .plan
        .looks
        .iter()
        .filter(|look| look.sim_id == sim.sim_id)
        .collect::<Vec<_>>();
    let mut result = Masters {
        indexes: vec![],
        sequences: vec![],
        frames: vec![],
    };
    for look in &looks {
        let path = format!("{}/masters/cinematic/index.json", look.id);
        let Some((artifact, index)) =
            master_sequence(store, &path, &look.id, Motion::Cinematic, cancel)?
        else {
            return Ok(None);
        };
        result.indexes.push(artifact);
        result.sequences.push(index);
    }
    let count = store.plan.settings.frame_count(Motion::Cinematic)?;
    let overlap = store.plan.settings.transition_frames;
    for sequence in 0..looks.len() {
        let tail = if sequence + 1 == looks.len() {
            0
        } else {
            overlap
        };
        for frame in 0..count - tail {
            let previous = if sequence > 0 && frame < overlap {
                Some((
                    sequence - 1,
                    count - overlap + frame,
                    (frame + 1) as f32 / (overlap + 1) as f32,
                ))
            } else {
                None
            };
            result.frames.push(MasterFrame {
                sequence,
                frame,
                previous,
            });
        }
    }
    if result.frames.len() != input.frames as usize || input.size != store.plan.settings.video_size
    {
        return Err("Complete-film lossless timeline differs from its output".into());
    }
    Ok(Some(result))
}
fn frame(
    store: &RunStore,
    input: &mut Input,
    masters: Option<&Masters>,
    index: u32,
    cancel: &AtomicBool,
) -> Result<(Vec<u8>, Dimensions)> {
    canceled(cancel)?;
    if let Some(masters) = masters {
        let recipe = &masters.frames[index as usize];
        let sequence = &masters.sequences[recipe.sequence];
        let source = &sequence.frames[recipe.frame as usize];
        store.verify_artifact(source)?;
        let mut rgba = decode_image(&store.path(&source.path)?, sequence.dimensions)?;
        if let Some((previous, i, alpha)) = recipe.previous {
            let old = &masters.sequences[previous].frames[i as usize];
            store.verify_artifact(old)?;
            let previous = decode_image(&store.path(&old.path)?, sequence.dimensions)?;
            rgba = crate::timeline::dissolve_rgba(&previous, &rgba, alpha)?;
        }
        Ok((rgba, sequence.dimensions))
    } else if input.kind == Kind::Still {
        Ok((
            decode_image(&store.path(&input.source.path)?, input.size)?,
            input.size,
        ))
    } else {
        let decoded = input
            .decoder
            .as_mut()
            .ok_or("No native decoder")?
            .frame_by_index_with_cancel(index, cancel)?;
        if decoded.frame_index != index
            || (decoded.width, decoded.height) != (input.size.width, input.size.height)
        {
            return Err("Decoder substituted a frame or changed native geometry".into());
        }
        Ok((decoded.rgba, input.size))
    }
}
fn audio_pins(
    store: &RunStore,
    input: &Input,
) -> Result<(Option<DeliverySource>, Option<DeliverySource>, u64)> {
    if !input.has_audio {
        return Ok((None, None, 0));
    };
    let samples = media::audio_samples_for_video(input.frames, input.fps.unwrap(), 48_000)?;
    let wave = format!("audio/{}-video-frames/soundtrack.wav", input.frames);
    let edit = format!("audio/{}-video-frames/edit.json", input.frames);
    let get = |path: &str, kind: &str| -> Result<DeliverySource> {
        let artifact=store.manifest.artifacts.get(path).ok_or("This video has audio but its verified soundtrack cache is missing; delivery will not silently mute or replace it")?;
        if artifact.kind != kind || artifact.frames != Some(samples) {
            return Err("Soundtrack cache identity or exact duration differs".into());
        }
        store.verify_artifact(artifact)?;
        Ok(DeliverySource::from(artifact))
    };
    Ok((
        Some(get(&wave, "music_master")?),
        Some(get(&edit, "music_edit_receipt")?),
        samples,
    ))
}
fn audio_track(
    store: &RunStore,
    pin: Option<&DeliverySource>,
    samples: u64,
    cancel: &AtomicBool,
) -> Result<Option<AudioTrack>> {
    let Some(pin) = pin else { return Ok(None) };
    verify_pin(store, pin)?;
    let budget = store
        .plan
        .music
        .as_ref()
        .map_or(512 * 1024 * 1024, |choice| choice.memory_limit_bytes);
    let pcm = audio::read_wave_master(
        &store.path(&pin.path)?,
        &pin.sha256,
        samples,
        budget / 2,
        cancel,
    )?;
    Ok(Some(AudioTrack {
        sample_rate: 48_000,
        interleaved_stereo: pcm,
    }))
}

fn output_paths(platform: Platform, source: &Artifact, kind: Kind) -> (String, String) {
    // Identical image bytes in different looks keep their own source lineage.
    let key = hex_sha256(source.path.as_bytes());
    let root = format!(
        "delivery/{}/{}/v{PROFILE_VERSION}-{}/",
        platform.slug(),
        source.sha256,
        &key[..16]
    );
    (
        format!("{root}{}", kind.filename()),
        format!("{root}receipt.json"),
    )
}
fn check_dependencies(
    store: &RunStore,
    receipt: &DeliveryReceipt,
    cancel: &AtomicBool,
) -> Result<()> {
    canceled(cancel)?;
    verify_pin(store, &receipt.source)?;
    if let Some(pin) = &receipt.audio_master {
        verify_pin(store, pin)?;
    }
    if let Some(pin) = &receipt.audio_edit_receipt {
        verify_pin(store, pin)?;
    }
    for pin in &receipt.master_indexes {
        verify_pin(store, pin)?;
        let index: MasterIndex = read_json(store, &pin.path)?;
        master_sequence(store, &pin.path, &index.look_id, index.motion, cancel)?
            .ok_or("Delivery master sequence disappeared")?;
    }
    Ok(())
}
/// Recheck current media lineage before reusing or sharing a completed version.
/// Optional lossless/audio caches need not stay installed once their verified
/// pixels and samples are baked into the immutable output. Approval is separate.
pub fn verify_current_delivery(
    store: &RunStore,
    artifact: &Artifact,
    cancel: &AtomicBool,
) -> Result<DeliveryReceipt> {
    let mut current = artifact;
    let mut first = None;
    let mut seen = BTreeSet::new();
    loop {
        canceled(cancel)?;
        let kind = match current.kind.as_str() {
            "delivery_still" => Kind::Still,
            "delivery_gif" => Kind::Gif,
            "delivery_video" => Kind::Video,
            _ => return Err("Artifact is not a platform delivery".into()),
        };
        if !seen.insert(current.path.clone()) {
            return Err("Delivery source lineage contains a cycle".into());
        }
        store.verify_artifact(current)?;
        let parent = current
            .path
            .rsplit_once('/')
            .ok_or("Delivery path has no receipt directory")?
            .0;
        let path = format!("{parent}/receipt.json");
        let receipt_artifact = store
            .manifest
            .artifacts
            .get(&path)
            .ok_or("Delivery has no committed private receipt")?;
        if receipt_artifact.kind != "delivery_receipt" {
            return Err("Delivery receipt kind differs".into());
        }
        store.verify_artifact(receipt_artifact)?;
        let receipt: DeliveryReceipt = read_json(store, &path)?;
        if receipt.schema != crate::SCHEMA_VERSION
            || receipt.profile_version != PROFILE_VERSION
            || receipt.output != DeliverySource::from(current)
        {
            return Err("Delivery receipt version or output identity differs".into());
        }
        verify_pin(store, &receipt.source)?;
        let source = &store.manifest.artifacts[&receipt.source.path];
        if output_paths(receipt.platform, source, kind) != (current.path.clone(), path) {
            return Err("Delivery path differs from its source lineage".into());
        }
        if first.is_none() {
            first = Some(receipt);
        }
        if !source.kind.starts_with("delivery_") {
            break;
        }
        current = source;
    }
    first.ok_or_else(|| "Missing delivery receipt".into())
}

/// Explicit finite operation shared by CLI and native UI. A fitting original is
/// returned unchanged. New spatial copies retain every frame, native frame time,
/// soundtrack sample and original quality setting, and start Pending review.
pub fn prepare_for_platform(
    store: &mut RunStore,
    platform: Platform,
    paths: &[String],
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(String),
) -> Result<DeliverySummary> {
    canceled(cancel)?;
    if paths.is_empty() {
        return Err("Select current images, GIFs or videos for platform preparation".into());
    }
    let mut seen = BTreeSet::new();
    let mut sources = Vec::new();
    for path in paths {
        if !seen.insert(path) {
            return Err("Duplicate platform-preparation selection".into());
        }
        let artifact = store
            .manifest
            .artifacts
            .get(path)
            .ok_or("Selected source is no longer current")?;
        if !share::is_shareable_artifact(artifact) {
            return Err(
                "Platform preparation requires current public image/GIF/video artifacts".into(),
            );
        }
        store.verify_artifact(artifact)?;
        if artifact.kind.starts_with("delivery_") {
            verify_current_delivery(store, artifact, cancel)?;
        }
        sources.push(artifact.clone());
    }
    let mut summary = DeliverySummary {
        platform,
        artifacts: vec![],
        notices: vec![],
    };
    if !matches!(platform, Platform::X | Platform::Tumblr) {
        summary.artifacts = sources;
        summary.notices.push(format!("{} has no automatic media resize profile here; use the site's explicit reviewed upload workflow. Household ZIPs are a separate download.",platform.name()));
        return Ok(summary);
    }
    let was_complete = store.manifest.complete;
    for source in sources {
        canceled(cancel)?;
        progress(format!(
            "Inspecting {} for {}",
            source.path,
            platform.name()
        ));
        let mut input = inspect(store, &source, cancel)?;
        temporal_profile(platform, &input)?;
        let initial = placement(platform, &input, 1.0)?;
        let limit = byte_limit(platform, input.kind);
        if initial.canvas == input.size && input.source.bytes <= limit {
            summary.notices.push(format!(
                "{} already fits the {} media profile; original and review status are unchanged",
                source.path,
                platform.name()
            ));
            summary.artifacts.push(source);
            continue;
        }
        let (output_path, receipt_path) = output_paths(platform, &source, input.kind);
        if let Some(output) = store.manifest.artifacts.get(&output_path) {
            let receipt = verify_current_delivery(store, output, cancel)?;
            if receipt.source != DeliverySource::from(&source) || receipt.platform != platform {
                return Err("Prepared version belongs to a different source or platform".into());
            }
            summary.notices.extend(receipt.notices);
            summary.artifacts.push(output.clone());
            continue;
        }
        let masters = masters(store, &input, cancel)?;
        let (wave, edit, audio_samples) = audio_pins(store, &input)?;
        let timing_hash = hex_sha256(
            &serde_json::to_vec(&(input.ticks_per_second, &input.timing))
                .map_err(|e| e.to_string())?,
        );
        let mut scale = 1.0;
        let mut last_size = None;
        let mut completed = false;
        for attempt in 1..=MAX_ATTEMPTS {
            canceled(cancel)?;
            let layout = placement(platform, &input, scale)?;
            if last_size == Some(layout.canvas) {
                return Err("The platform byte limit cannot be met while preserving all frames, soundtrack and quality; originals are retained".into());
            }
            last_size = Some(layout.canvas);
            progress(format!(
                "Preparing {} at {}×{}; attempt {attempt}/{MAX_ATTEMPTS}",
                source.path, layout.canvas.width, layout.canvas.height
            ));
            let mut stage = store.stage(&output_path)?;
            match input.kind {
                Kind::Still => {
                    let (rgba, size) = frame(store, &mut input, masters.as_ref(), 0, cancel)?;
                    let pixels = resize(&rgba, size, layout, false)?;
                    canceled(cancel)?;
                    media::write_png(stage.file(), layout.canvas, &pixels)?;
                }
                Kind::Gif => {
                    let mut writer = GifWriter::new(
                        stage.file(),
                        layout.canvas,
                        input.fps.unwrap(),
                        input.frames,
                        store.plan.settings.gif_quality,
                    )?;
                    for index in 0..input.frames {
                        let (rgba, size) =
                            frame(store, &mut input, masters.as_ref(), index, cancel)?;
                        let pixels = resize(&rgba, size, layout, true)?;
                        canceled(cancel)?;
                        writer.push_frame_with_delay(
                            index,
                            &pixels,
                            u16::try_from(input.timing[index as usize].duration)
                                .map_err(|_| "GIF delay exceeds native format")?,
                        )?;
                        progress(format!(
                            "{}: frame {}/{}",
                            source.path,
                            index + 1,
                            input.frames
                        ));
                    }
                    writer.finish()?;
                }
                Kind::Video => {
                    let audio = audio_track(store, wave.as_ref(), audio_samples, cancel)?;
                    let mut writer = Mp4Writer::new(
                        stage.file(),
                        layout.canvas,
                        input.fps.unwrap(),
                        input.frames,
                        VideoOptions {
                            qp: store.plan.settings.h264_qp,
                            color_range: input.color_range,
                            ..Default::default()
                        },
                        audio,
                    )?;
                    for index in 0..input.frames {
                        let (rgba, size) =
                            frame(store, &mut input, masters.as_ref(), index, cancel)?;
                        let pixels = resize(&rgba, size, layout, false)?;
                        canceled(cancel)?;
                        writer.push_frame(index, &pixels)?;
                        progress(format!(
                            "{}: frame {}/{}",
                            source.path,
                            index + 1,
                            input.frames
                        ));
                    }
                    let (_, encoded) = writer.finish()?;
                    if encoded.audio_samples_per_channel != audio_samples {
                        return Err("Delivery soundtrack duration differs".into());
                    }
                }
            }
            stage.file().sync_all().map_err(|e| e.to_string())?;
            let bytes = stage.file().metadata().map_err(|e| e.to_string())?.len();
            if bytes > limit {
                progress(format!(
                    "Encoded {bytes} bytes exceeds {limit}; reducing only this delivery's pixel dimensions"
                ));
                scale *= (limit as f64 / bytes as f64)
                    .sqrt()
                    .mul_add(0.9, 0.0)
                    .min(0.85);
                continue;
            }
            if input.kind != Kind::Still {
                let check = PreviewReader::open(stage.path(), PreviewLimits::default())?;
                if check.info().frame_count != input.frames
                    || check.info().has_audio != input.has_audio
                    || (check.info().width, check.info().height)
                        != (layout.canvas.width, layout.canvas.height)
                {
                    return Err("Delivery readback lost frames, audio or geometry".into());
                }
                for (index, stamp) in input.timing.iter().enumerate() {
                    let (start, duration, scale) = check.frame_timing(index as u32)?;
                    if u128::from(start) * u128::from(input.ticks_per_second)
                        != u128::from(stamp.start) * u128::from(scale)
                        || u128::from(duration) * u128::from(input.ticks_per_second)
                            != u128::from(stamp.duration) * u128::from(scale)
                    {
                        return Err("Delivery readback changed exact frame timing".into());
                    }
                }
            } else if image_dimensions(stage.path())? != layout.canvas {
                return Err("Delivery PNG readback dimensions differ".into());
            }
            let output = DeliverySource {
                path: output_path.clone(),
                sha256: crate::hash_file(stage.path())?,
                bytes,
                kind: input.kind.name().into(),
                dimensions: Some(layout.canvas),
                frames: Some(u64::from(input.frames)),
            };
            let mut notices=vec![format!("{}: explicit {} copy, {}×{} → {}×{}, {} bytes (limit {}). Every original remains unchanged; review this new version before sharing.",source.path,platform.name(),input.size.width,input.size.height,layout.canvas.width,layout.canvas.height,bytes,limit),"Lanczos3 resampling uses linear light and premultiplied alpha; encoder quality and all native frame times are preserved.".into()];
            if layout.canvas != layout.content {
                notices.push(format!("Aspect-safe black padding surrounds {}×{} content; no source area was cropped or stretched.",layout.content.width,layout.content.height));
            }
            if input.kind == Kind::Gif {
                notices.push("GIF keeps every original centisecond frame delay; binary transparency uses nearest source-alpha sampling.".into());
            }
            if input.kind != Kind::Still {
                notices.push(if masters.is_some(){"Verified lossless frame masters supplied this version.".into()}else{"The original encoded media was decoded in Rust because a complete exact lossless sequence was unavailable.".into()});
            }
            if input.has_audio {
                notices.push("The verified 48 kHz float soundtrack master supplied every original audio sample; no mute, loop or trim was applied.".into());
            }
            let receipt = DeliveryReceipt {
                schema: crate::SCHEMA_VERSION,
                profile_version: PROFILE_VERSION,
                platform,
                source: DeliverySource::from(&source),
                output,
                source_dimensions: input.size,
                content_dimensions: layout.content,
                frames: input.frames,
                fps: input.fps,
                timeline_sha256: timing_hash.clone(),
                duration_ticks: input.duration_ticks,
                ticks_per_second: input.ticks_per_second,
                audio_samples_per_channel: audio_samples,
                audio_master: wave.clone(),
                audio_edit_receipt: edit.clone(),
                master_indexes: masters.as_ref().map_or_else(Vec::new, |m| {
                    m.indexes.iter().map(DeliverySource::from).collect()
                }),
                h264_qp: (input.kind == Kind::Video).then_some(store.plan.settings.h264_qp),
                gif_quality: (input.kind == Kind::Gif).then_some(store.plan.settings.gif_quality),
                attempts: attempt,
                byte_limit: limit,
                notices,
            };
            check_dependencies(store, &receipt, cancel)?;
            canceled(cancel)?;
            // Commit the private exact-output intent first. A crash can leave
            // a private receipt, never a shareable file without its lineage.
            if let Some(old) = store.manifest.artifacts.get(&receipt_path) {
                store.verify_artifact(old)?;
                let previous: DeliveryReceipt = read_json(store, &receipt_path)?;
                if old.kind != "delivery_receipt" || previous != receipt {
                    return Err("Interrupted delivery differs from its preserved receipt; originals and prior bytes remain untouched".into());
                }
            } else {
                let mut journal = store.stage(&receipt_path)?;
                journal
                    .file()
                    .write_all(&json_bytes(&receipt)?)
                    .map_err(|e| e.to_string())?;
                store.commit(
                    journal,
                    source.look_id.clone(),
                    "delivery_receipt",
                    None,
                    None,
                )?;
            }
            canceled(cancel)?;
            let artifact = store.commit(
                stage,
                source.look_id.clone(),
                input.kind.name(),
                Some(layout.canvas),
                Some(u64::from(input.frames)),
            )?;
            if DeliverySource::from(&artifact) != receipt.output {
                return Err("Committed delivery differs from its verified private receipt".into());
            }
            summary.notices.extend(receipt.notices);
            summary.artifacts.push(artifact);
            completed = true;
            break;
        }
        if !completed {
            return Err(format!(
                "{} could not meet the {} byte limit after {MAX_ATTEMPTS} finite spatial attempts. Frames, audio, quality and all originals were preserved.",
                source.path,
                platform.name()
            ));
        }
    }
    if was_complete && !store.manifest.complete {
        store.manifest.complete = true;
        store.save()?;
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn linear_resize_keeps_brightness_and_avoids_transparent_halos() {
        let to = Placement {
            canvas: Dimensions {
                width: 1,
                height: 1,
            },
            content: Dimensions {
                width: 1,
                height: 1,
            },
        };
        let result = resize(
            &[0, 0, 0, 255, 255, 255, 255, 255],
            Dimensions {
                width: 2,
                height: 1,
            },
            to,
            false,
        )
        .unwrap();
        assert!(result[..3].iter().all(|c| c.abs_diff(188) <= 1));
        assert_eq!(result[3], 255);
        let result = resize(
            &[255, 0, 0, 255, 0, 0, 255, 0],
            Dimensions {
                width: 2,
                height: 1,
            },
            to,
            false,
        )
        .unwrap();
        assert_eq!(result[0], 255);
        assert_eq!(result[2], 0);
        assert!(result[3].abs_diff(128) <= 1);
    }
}
