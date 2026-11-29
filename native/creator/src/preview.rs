//! Bounded native review of Creator Studio GIF and H.264 MP4 outputs.
//! The UI verifies the artifact's receipt before opening it. This reader also
//! checks file identity on every request, validates resource budgets, and keeps
//! only codec reference pictures plus the current display frame. It never
//! invokes an external player or changes an archive to make review cheaper.
use crate::{Dimensions, Result};
use mp4::WriteBox;
use oxideav_core::{CodecId, Decoder, Frame, Packet, PixelFormat, TimeBase, VideoFrame};
use oxideav_h264::h264_decoder::H264CodecDecoder;
use std::{
    fs::{File, Metadata},
    io::{BufReader, Read, Seek, SeekFrom},
    num::NonZeroU64,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::SystemTime,
};

#[derive(Clone, Copy, Debug)]
pub struct PreviewLimits {
    pub max_width: u32,
    pub max_height: u32,
    pub max_source_pixels: u64,
    pub max_frames: u32,
    pub max_metadata_bytes: u64,
    pub max_packet_bytes: u32,
}
impl Default for PreviewLimits {
    fn default() -> Self {
        Self {
            max_width: 1280,
            max_height: 1280,
            max_source_pixels: 40_000_000,
            max_frames: 2_000_000,
            max_metadata_bytes: 128 * 1024 * 1024,
            max_packet_bytes: 64 * 1024 * 1024,
        }
    }
}
#[derive(Clone, Debug)]
pub struct PreviewInfo {
    pub width: u32,
    pub height: u32,
    pub duration_seconds: f64,
    pub frame_count: u32,
    pub has_audio: bool,
}
#[derive(Clone, Debug)]
pub struct PreviewFrame {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub timestamp_seconds: f64,
    pub duration_seconds: f64,
    pub frame_index: u32,
}
#[derive(Clone, Copy)]
struct Stamp {
    start: u64,
    duration: u32,
}
#[derive(Clone, Copy)]
struct Identity {
    bytes: u64,
    modified: Option<SystemTime>,
}
impl Identity {
    fn from(metadata: &Metadata) -> Self {
        Self {
            bytes: metadata.len(),
            modified: metadata.modified().ok(),
        }
    }
    fn matches(self, metadata: &Metadata) -> bool {
        self.bytes == metadata.len()
            && self.modified == metadata.modified().ok()
            && metadata.is_file()
    }
}
enum Source {
    Gif(GifSource),
    Mp4(Mp4Source),
}
struct GifSource {
    reader: gif::Decoder<BufReader<File>>,
    next: u32,
}
struct Mp4Source {
    reader: mp4::Mp4Reader<BufReader<File>>,
    decoder: H264CodecDecoder,
    extradata: Vec<u8>,
    track: u32,
    keys: Vec<u32>,
    next: u32,
    flushed: bool,
    full_range: bool,
    transfer: Box<[u8]>,
}
pub struct PreviewReader {
    path: PathBuf,
    identity: Identity,
    info: PreviewInfo,
    stamps: Vec<Stamp>,
    timescale: u32,
    limits: PreviewLimits,
    source: Source,
    cached: Option<PreviewFrame>,
}
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn canceled(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err("Media review canceled".into())
    } else {
        Ok(())
    }
}
fn dimensions(width: u32, height: u32, limits: PreviewLimits) -> Result<Dimensions> {
    let size = Dimensions { width, height };
    size.rgba_len()?;
    if u64::from(width) * u64::from(height) > limits.max_source_pixels {
        return Err("Media exceeds the explicit native-review source-pixel budget".into());
    }
    Ok(size)
}
fn gif_reader(
    path: &Path,
    limits: PreviewLimits,
    metadata_only: bool,
) -> Result<gif::Decoder<BufReader<File>>> {
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    options.check_frame_consistency(true);
    options.check_lzw_end_code(true);
    options.skip_frame_decoding(metadata_only);
    options.set_memory_limit(gif::MemoryLimit::Bytes(
        NonZeroU64::new(limits.max_source_pixels.saturating_mul(4))
            .ok_or("Invalid GIF review memory budget")?,
    ));
    options
        .read_info(BufReader::new(File::open(path).map_err(err)?))
        .map_err(err)
}
impl PreviewReader {
    pub fn open(path: &Path, limits: PreviewLimits) -> Result<Self> {
        if limits.max_width == 0
            || limits.max_height == 0
            || limits.max_source_pixels == 0
            || limits.max_frames == 0
            || limits.max_metadata_bytes < 1024
            || limits.max_packet_bytes == 0
        {
            return Err("Native review limits must be positive".into());
        }
        crate::store::reject_symlink_components(path)?;
        let mut file = File::open(path).map_err(err)?;
        let metadata = file.metadata().map_err(err)?;
        if !metadata.is_file() {
            return Err("Review input is not a regular file".into());
        }
        let identity = Identity::from(&metadata);
        let mut magic = [0u8; 12];
        file.read_exact(&mut magic).map_err(err)?;
        file.rewind().map_err(err)?;
        let (info, stamps, timescale, source) = if &magic[..6] == b"GIF89a"
            || &magic[..6] == b"GIF87a"
        {
            let mut scan = gif_reader(path, limits, true)?;
            let size = dimensions(u32::from(scan.width()), u32::from(scan.height()), limits)?;
            let mut stamps = Vec::new();
            let mut elapsed = 0u64;
            while let Some(frame) = scan.next_frame_info().map_err(err)? {
                if stamps.len() >= limits.max_frames as usize {
                    return Err("GIF exceeds the native-review frame budget".into());
                }
                if frame.left != 0
                    || frame.top != 0
                    || u32::from(frame.width) != size.width
                    || u32::from(frame.height) != size.height
                {
                    return Err("Native review expects Creator Studio's complete GIF frames".into());
                }
                if frame.delay == 0 {
                    return Err("GIF contains a zero-duration frame".into());
                }
                let duration = u32::from(frame.delay);
                stamps.push(Stamp {
                    start: elapsed,
                    duration,
                });
                elapsed = elapsed
                    .checked_add(u64::from(duration))
                    .ok_or("GIF duration overflows")?;
            }
            if stamps.is_empty() {
                return Err("GIF has no frames".into());
            }
            let info = PreviewInfo {
                width: size.width,
                height: size.height,
                duration_seconds: elapsed as f64 / 100.0,
                frame_count: stamps.len() as u32,
                has_audio: false,
            };
            let source = Source::Gif(GifSource {
                reader: gif_reader(path, limits, false)?,
                next: 0,
            });
            (info, stamps, 100, source)
        } else if &magic[4..8] == b"ftyp" {
            let full_range = preflight_mp4(&mut file, identity.bytes, limits)?;
            file.rewind().map_err(err)?;
            let reader =
                mp4::Mp4Reader::read_header(BufReader::new(file), identity.bytes).map_err(err)?;
            if reader.is_fragmented() {
                return Err("Native review expects Creator Studio's finalized MP4".into());
            }
            let video = reader
                .moov
                .traks
                .iter()
                .filter(|track| track.mdia.minf.stbl.stsd.avc1.is_some())
                .collect::<Vec<_>>();
            if video.len() != 1 {
                return Err("Native review needs exactly one H.264 video track".into());
            }
            let track = video[0];
            let avc = track
                .mdia
                .minf
                .stbl
                .stsd
                .avc1
                .as_ref()
                .ok_or("Missing AVC entry")?;
            let size = dimensions(u32::from(avc.width), u32::from(avc.height), limits)?;
            if track.mdia.mdhd.timescale == 0 {
                return Err("Video has no integer timebase".into());
            }
            let stbl = &track.mdia.minf.stbl;
            if stbl
                .ctts
                .as_ref()
                .is_some_and(|table| table.entries.iter().any(|entry| entry.sample_offset != 0))
                || track.edts.is_some()
            {
                return Err(
                    "Native review expects the capture pipeline's ordered video timeline".into(),
                );
            }
            let count = stbl.stsz.sample_count;
            if count == 0 || count > limits.max_frames {
                return Err("Video exceeds the native-review frame budget or is empty".into());
            }
            if stbl.stsz.sample_size > limits.max_packet_bytes
                || stbl
                    .stsz
                    .sample_sizes
                    .iter()
                    .any(|&bytes| bytes > limits.max_packet_bytes)
            {
                return Err("Video exceeds the native-review compressed-frame budget".into());
            }
            let mut stamps = Vec::with_capacity(count as usize);
            let mut elapsed = 0u64;
            for entry in &stbl.stts.entries {
                if entry.sample_delta == 0
                    || stamps.len() as u64 + u64::from(entry.sample_count) > u64::from(count)
                {
                    return Err("Invalid MP4 sample timeline".into());
                }
                for _ in 0..entry.sample_count {
                    stamps.push(Stamp {
                        start: elapsed,
                        duration: entry.sample_delta,
                    });
                    elapsed = elapsed
                        .checked_add(u64::from(entry.sample_delta))
                        .ok_or("MP4 time overflows")?;
                }
            }
            if stamps.len() != count as usize || elapsed != track.mdia.mdhd.duration {
                return Err("MP4 frame count and timeline disagree".into());
            }
            let keys = if let Some(sync) = &stbl.stss {
                sync.entries
                    .iter()
                    .map(|&index| {
                        index
                            .checked_sub(1)
                            .ok_or_else(|| "Invalid MP4 random-access index".into())
                    })
                    .collect::<Result<Vec<u32>>>()?
            } else {
                (0..count).collect()
            };
            if keys.first() != Some(&0)
                || keys.windows(2).any(|w| w[0] >= w[1])
                || keys.last().is_none_or(|&k| k >= count)
            {
                return Err("MP4 random-access table is invalid".into());
            }
            let mut extradata = Vec::new();
            avc.avcc.write_box(&mut extradata).map_err(err)?;
            let extradata = extradata
                .get(8..)
                .ok_or("Truncated AVC parameters")?
                .to_vec();
            let params = oxideav_h264::avcc::AvcDecoderConfigurationRecord::parse(&extradata)
                .map_err(err)?;
            if params.sps.len() != 1 || params.pps.len() != 1 || params.length_size != 4 {
                return Err("Native review expects one immutable AVC parameter set".into());
            }
            let sps_nal = params.sps.first().ok_or("MP4 omits SPS")?;
            if sps_nal.len() < 2 {
                return Err("Truncated video SPS".into());
            }
            let sps = oxideav_h264::sps::Sps::parse(&oxideav_h264::nal::rbsp_from_nal_payload(
                &sps_nal[1..],
            ))
            .map_err(err)?;
            if !matches!(sps.profile_idc, 66 | 77)
                || sps.max_num_ref_frames > 4
                || !sps.frame_mbs_only_flag
                || sps.cropped_dimensions() != (size.width, size.height)
            {
                return Err(
                    "Video parameters differ from the bounded Creator Studio preview profile"
                        .into(),
                );
            }
            dimensions(
                sps.pic_width_in_mbs() * 16,
                sps.frame_height_in_mbs() * 16,
                limits,
            )?;
            let timescale = track.mdia.mdhd.timescale;
            let track_id = track.tkhd.track_id;
            let info = PreviewInfo {
                width: size.width,
                height: size.height,
                duration_seconds: elapsed as f64 / f64::from(timescale),
                frame_count: count,
                has_audio: reader
                    .moov
                    .traks
                    .iter()
                    .any(|t| t.mdia.minf.stbl.stsd.mp4a.is_some()),
            };
            let decoder = new_decoder(&extradata)?;
            (
                info,
                stamps,
                timescale,
                Source::Mp4(Mp4Source {
                    reader,
                    decoder,
                    extradata,
                    track: track_id,
                    keys,
                    next: 0,
                    flushed: false,
                    full_range,
                    transfer: bt709_to_srgb_lut(),
                }),
            )
        } else {
            return Err("Native motion review supports Creator Studio GIF and H.264 MP4".into());
        };
        let reader = Self {
            path: path.to_path_buf(),
            identity,
            info,
            stamps,
            timescale,
            limits,
            source,
            cached: None,
        };
        reader.verify_identity()?;
        Ok(reader)
    }
    pub fn info(&self) -> &PreviewInfo {
        &self.info
    }
    /// Exact container time, without a floating-point seek or frame-rate guess.
    /// The tuple is (start ticks, duration ticks, ticks per second).
    pub fn frame_timing(&self, index: u32) -> Result<(u64, u32, u32)> {
        let stamp = self
            .stamps
            .get(index as usize)
            .ok_or("Media frame index is out of range")?;
        Ok((stamp.start, stamp.duration, self.timescale))
    }
    pub fn video_color_range(&self) -> Option<crate::media::ColorRange> {
        match &self.source {
            Source::Mp4(source) => Some(if source.full_range {
                crate::media::ColorRange::Full
            } else {
                crate::media::ColorRange::Limited
            }),
            Source::Gif(_) => None,
        }
    }
    fn verify_identity(&self) -> Result<()> {
        let metadata = std::fs::symlink_metadata(&self.path).map_err(err)?;
        if metadata.file_type().is_symlink() || !self.identity.matches(&metadata) {
            return Err("Review artifact changed while open; verify its receipt again".into());
        }
        Ok(())
    }
    pub fn frame_at(&mut self, time_seconds: f64) -> Result<PreviewFrame> {
        self.frame_at_with_cancel(time_seconds, &AtomicBool::new(false))
    }
    pub fn frame_at_with_cancel(
        &mut self,
        time_seconds: f64,
        cancel: &AtomicBool,
    ) -> Result<PreviewFrame> {
        canceled(cancel)?;
        self.verify_identity()?;
        if !time_seconds.is_finite() || time_seconds < 0.0 {
            return Err("Review time must be finite and nonnegative".into());
        }
        let ticks = (time_seconds.min(self.info.duration_seconds) * f64::from(self.timescale))
            .floor() as u64;
        let target = self
            .stamps
            .partition_point(|stamp| stamp.start <= ticks)
            .saturating_sub(1)
            .min(self.stamps.len() - 1) as u32;
        self.frame_by_index_with_cancel(target, cancel)
    }
    /// Export every frame exactly once by its native index. Review-time seeks
    /// retain their existing behavior and share this same decoder path.
    pub fn frame_by_index_with_cancel(
        &mut self,
        target: u32,
        cancel: &AtomicBool,
    ) -> Result<PreviewFrame> {
        canceled(cancel)?;
        self.verify_identity()?;
        if target >= self.info.frame_count {
            return Err("Media frame index is out of range".into());
        }
        if let Some(cached) = &self.cached {
            if cached.frame_index == target {
                return Ok(cached.clone());
            }
        }
        let rgba = match &mut self.source {
            Source::Gif(source) => {
                if target < source.next {
                    source.reader = gif_reader(&self.path, self.limits, false)?;
                    source.next = 0;
                }
                loop {
                    canceled(cancel)?;
                    let frame = source
                        .reader
                        .read_next_frame()
                        .map_err(err)?
                        .ok_or("GIF ended before its indexed frame")?;
                    let index = source.next;
                    source.next += 1;
                    if index == target {
                        if frame.buffer.len()
                            != (Dimensions {
                                width: self.info.width,
                                height: self.info.height,
                            })
                            .rgba_len()?
                        {
                            return Err("Decoded GIF frame has the wrong size".into());
                        }
                        break frame.buffer.to_vec();
                    }
                }
            }
            Source::Mp4(source) => {
                let key = source.keys[source
                    .keys
                    .partition_point(|&index| index <= target)
                    .saturating_sub(1)];
                let backwards = self
                    .cached
                    .as_ref()
                    .is_some_and(|frame| target < frame.frame_index);
                if backwards || key > source.next {
                    source.decoder = new_decoder(&source.extradata)?;
                    source.next = key;
                    source.flushed = false;
                }
                loop {
                    canceled(cancel)?;
                    match source.decoder.receive_frame() {
                        Ok(Frame::Video(frame)) => {
                            if source.decoder.decode_error_count() != 0 {
                                return Err(
                                    "H.264 decoder reported a damaged picture; review stopped"
                                        .into(),
                                );
                            }
                            let pts = frame.pts.ok_or("Decoded video frame has no time")?;
                            if pts < 0 {
                                return Err("Decoded video frame has a negative time".into());
                            }
                            let index = self
                                .stamps
                                .binary_search_by_key(&(pts as u64), |stamp| stamp.start)
                                .map_err(
                                    |_| "Decoded video timestamp is absent from its MP4 timeline",
                                )?;
                            if index > target as usize {
                                return Err(
                                    "Video decoder skipped the requested display frame".into()
                                );
                            }
                            if index == target as usize {
                                let params = source
                                    .decoder
                                    .output_params()
                                    .ok_or("Video decoder omitted its pixel format")?;
                                if params.pixel_format != Some(PixelFormat::Yuv420P)
                                    || params.width != Some(self.info.width)
                                    || params.height != Some(self.info.height)
                                {
                                    return Err(
                                        "Decoded frame shape changed during native review".into()
                                    );
                                }
                                break video_to_rgba(
                                    &frame,
                                    Dimensions {
                                        width: self.info.width,
                                        height: self.info.height,
                                    },
                                    source.full_range,
                                    &source.transfer,
                                )?;
                            }
                        }
                        Ok(Frame::StreamParams(_)) => {
                            return Err("Video parameters changed during native review".into());
                        }
                        Ok(_) => {
                            return Err("Unexpected non-video frame in native video review".into());
                        }
                        Err(oxideav_core::Error::NeedMore) => {
                            if source.next < self.info.frame_count {
                                let sample = source
                                    .reader
                                    .read_sample(source.track, source.next + 1)
                                    .map_err(err)?
                                    .ok_or("MP4 omitted a declared video sample")?;
                                if sample.bytes.len() > self.limits.max_packet_bytes as usize {
                                    return Err("Review packet exceeds its budget".into());
                                }
                                immutable_avc_packet(&sample.bytes)?;
                                let pts = i64::try_from(sample.start_time)
                                    .map_err(|_| "Review timestamp exceeds signed codec range")?;
                                let packet = Packet::new(
                                    0,
                                    TimeBase::new(1, i64::from(self.timescale)),
                                    sample.bytes.to_vec(),
                                )
                                .with_pts(pts)
                                .with_dts(pts)
                                .with_duration(i64::from(sample.duration))
                                .with_keyframe(sample.is_sync);
                                source.decoder.send_packet(&packet).map_err(err)?;
                                if source.decoder.decode_error_count() != 0 {
                                    return Err(
                                        "H.264 decoder reported a damaged picture; review stopped"
                                            .into(),
                                    );
                                }
                                source.next += 1;
                            } else if !source.flushed {
                                source.decoder.flush().map_err(err)?;
                                source.flushed = true;
                            } else {
                                return Err("Video decoder did not emit the requested frame".into());
                            }
                        }
                        Err(oxideav_core::Error::Eof) => {
                            return Err("Video ended before the requested frame".into());
                        }
                        Err(error) => return Err(err(error)),
                    }
                }
            }
        };
        canceled(cancel)?;
        self.verify_identity()?;
        let source = Dimensions {
            width: self.info.width,
            height: self.info.height,
        };
        let scale = (f64::from(self.limits.max_width) / f64::from(source.width))
            .min(f64::from(self.limits.max_height) / f64::from(source.height))
            .min(1.0);
        let display = Dimensions {
            width: (f64::from(source.width) * scale).round().max(1.0) as u32,
            height: (f64::from(source.height) * scale).round().max(1.0) as u32,
        };
        let rgba = if display == source {
            rgba
        } else {
            let image = image::RgbaImage::from_raw(source.width, source.height, rgba)
                .ok_or("Review frame allocation mismatch")?;
            image::imageops::resize(
                &image,
                display.width,
                display.height,
                image::imageops::FilterType::Lanczos3,
            )
            .into_raw()
        };
        let stamp = self.stamps[target as usize];
        let frame = PreviewFrame {
            rgba,
            width: display.width,
            height: display.height,
            timestamp_seconds: stamp.start as f64 / f64::from(self.timescale),
            duration_seconds: f64::from(stamp.duration) / f64::from(self.timescale),
            frame_index: target,
        };
        self.cached = Some(frame.clone());
        Ok(frame)
    }
}
fn new_decoder(extradata: &[u8]) -> Result<H264CodecDecoder> {
    let mut decoder = H264CodecDecoder::new(CodecId::new("h264"));
    decoder.set_threads(1);
    decoder.consume_extradata(extradata).map_err(err)?;
    Ok(decoder)
}
fn immutable_avc_packet(mut bytes: &[u8]) -> Result<()> {
    while !bytes.is_empty() {
        if bytes.len() < 5 {
            return Err("Truncated AVC review packet".into());
        }
        let n = u32::from_be_bytes(bytes[..4].try_into().map_err(err)?) as usize;
        if n == 0 || n > bytes.len() - 4 {
            return Err("AVC review packet has an invalid NAL extent".into());
        }
        if matches!(bytes[4] & 0x1f, 7 | 8 | 13 | 15) {
            return Err(
                "In-band AVC parameter changes are not accepted during native review".into(),
            );
        }
        bytes = &bytes[4 + n..];
    }
    Ok(())
}
fn video_to_rgba(
    frame: &VideoFrame,
    size: Dimensions,
    full: bool,
    transfer: &[u8],
) -> Result<Vec<u8>> {
    if frame.planes.len() != 3 {
        return Err("Expected three 4:2:0 preview planes".into());
    }
    let (w, h) = (size.width as usize, size.height as usize);
    for (index, plane) in frame.planes.iter().enumerate() {
        let (pw, ph) = if index == 0 {
            (w, h)
        } else {
            (w.div_ceil(2), h.div_ceil(2))
        };
        if plane.stride < pw
            || plane.data.len()
                < plane
                    .stride
                    .checked_mul(ph)
                    .ok_or("Review plane overflows")?
        {
            return Err("Decoded preview plane is truncated".into());
        }
    }
    let mut rgba = vec![0u8; size.rgba_len()?];
    // Evaluate transfer functions once, then use a 16-bit lookup. Its input
    // quantization is much finer than the decoded 8-bit planes and avoids
    // millions of powf calls during each review frame.
    let srgb = |value: f64| {
        let v = value.clamp(0.0, 1.0);
        transfer[(v * 65535.0).round() as usize]
    };
    for row in 0..h {
        for col in 0..w {
            let y = f64::from(frame.planes[0].data[row * frame.planes[0].stride + col]);
            let u = f64::from(frame.planes[1].data[(row / 2) * frame.planes[1].stride + col / 2]);
            let v = f64::from(frame.planes[2].data[(row / 2) * frame.planes[2].stride + col / 2]);
            let (y, u, v) = if full {
                (y / 255.0, (u - 128.0) / 255.0, (v - 128.0) / 255.0)
            } else {
                ((y - 16.0) / 219.0, (u - 128.0) / 224.0, (v - 128.0) / 224.0)
            };
            let at = (row * w + col) * 4;
            rgba[at..at + 4].copy_from_slice(&[
                srgb(y + 1.5748 * v),
                srgb(y - 0.187324 * u - 0.468124 * v),
                srgb(y + 1.8556 * u),
                255,
            ]);
        }
    }
    Ok(rgba)
}

fn bt709_to_srgb_lut() -> Box<[u8]> {
    (0..=65535)
        .map(|index| {
            let v = f64::from(index) / 65535.0;
            let linear = if v < 0.081 {
                v / 4.5
            } else {
                ((v + 0.099) / 1.099).powf(1.0 / 0.45)
            };
            let s = if linear <= 0.0031308 {
                linear * 12.92
            } else {
                1.055 * linear.powf(1.0 / 2.4) - 0.055
            };
            (s * 255.0).round().clamp(0.0, 255.0) as u8
        })
        .collect::<Vec<_>>()
        .into_boxed_slice()
}

/// Bound metadata before the container library allocates sample tables. This
/// is deliberately restricted to the finalized writer layout we produce.
fn preflight_mp4(file: &mut File, length: u64, limits: PreviewLimits) -> Result<bool> {
    let mut position = 0u64;
    let mut color = None;
    let mut movies = 0;
    while position < length {
        file.seek(SeekFrom::Start(position)).map_err(err)?;
        let mut header = [0u8; 8];
        file.read_exact(&mut header).map_err(err)?;
        let short = u32::from_be_bytes(header[..4].try_into().map_err(err)?);
        let (bytes, head) = if short == 1 {
            let mut ext = [0u8; 8];
            file.read_exact(&mut ext).map_err(err)?;
            (u64::from_be_bytes(ext), 16)
        } else {
            (u64::from(short), 8)
        };
        if bytes < head || position.checked_add(bytes).is_none_or(|end| end > length) {
            return Err("MP4 box lies outside the review file".into());
        }
        if &header[4..] == b"moov" {
            movies += 1;
            if movies > 1 || bytes > limits.max_metadata_bytes || head != 8 {
                return Err("MP4 movie metadata exceeds the native-review budget/layout".into());
            }
            let mut body = vec![0u8; (bytes - head) as usize];
            file.read_exact(&mut body).map_err(err)?;
            inspect_boxes(&body, limits, &mut color, 0)?;
        } else if &header[4..] == b"moof" {
            return Err("Fragmented MP4 review is not supported".into());
        } else if &header[4..] != b"mdat" && bytes > limits.max_metadata_bytes {
            return Err("MP4 auxiliary metadata exceeds the review budget".into());
        }
        position += bytes;
    }
    if movies != 1 {
        return Err("MP4 has no unique finalized movie metadata".into());
    }
    color.ok_or_else(|| "Video omits Creator Studio's explicit BT.709 color metadata".into())
}
fn inspect_boxes(
    mut bytes: &[u8],
    limits: PreviewLimits,
    color: &mut Option<bool>,
    depth: usize,
) -> Result<()> {
    if depth > 10 {
        return Err("MP4 metadata nesting exceeds the review budget".into());
    }
    while !bytes.is_empty() {
        if bytes.len() < 8 {
            return Err("Truncated MP4 metadata box".into());
        }
        let n = u32::from_be_bytes(bytes[..4].try_into().map_err(err)?) as usize;
        if n < 8 || n > bytes.len() {
            return Err("Invalid MP4 metadata extent".into());
        }
        let kind = &bytes[4..8];
        let body = &bytes[8..n];
        let prefix = match kind {
            b"trak" | b"mdia" | b"minf" | b"stbl" | b"edts" | b"dinf" => Some(0),
            b"stsd" | b"dref" => Some(8),
            b"avc1" => Some(78),
            _ => None,
        };
        if let Some(prefix) = prefix {
            if body.len() < prefix {
                return Err("Truncated MP4 metadata container".into());
            }
            inspect_boxes(&body[prefix..], limits, color, depth + 1)?;
        }
        let unit = match kind {
            b"stts" | b"ctts" | b"co64" => Some(8),
            b"stsc" => Some(12),
            b"stco" | b"stss" => Some(4),
            _ => None,
        };
        if let Some(unit) = unit {
            if body.len() < 8 {
                return Err("Truncated MP4 sample table".into());
            }
            let count = u32::from_be_bytes(body[4..8].try_into().map_err(err)?);
            if count > limits.max_frames || u64::from(count) * unit > (body.len() - 8) as u64 {
                return Err("MP4 sample table exceeds its declared extent/budget".into());
            }
        }
        if kind == b"stsz" {
            if body.len() < 12 {
                return Err("Truncated MP4 sample-size table".into());
            }
            let constant = u32::from_be_bytes(body[4..8].try_into().map_err(err)?);
            let count = u32::from_be_bytes(body[8..12].try_into().map_err(err)?);
            if count > limits.max_frames
                || (constant == 0 && u64::from(count) * 4 > (body.len() - 12) as u64)
            {
                return Err("MP4 sample-size table exceeds its extent/budget".into());
            }
        }
        if kind == b"elst" {
            if body.len() < 8 {
                return Err("Truncated MP4 edit list".into());
            }
            let count = u32::from_be_bytes(body[4..8].try_into().map_err(err)?);
            let unit = if body[0] == 1 { 20 } else { 12 };
            if count > 1024 || u64::from(count) * unit > (body.len() - 8) as u64 {
                return Err("MP4 edit list exceeds its extent/budget".into());
            }
        }
        if kind == b"colr" {
            if body.len() != 11 || &body[..4] != b"nclx" || body[4..10] != [0, 1, 0, 1, 0, 1] {
                return Err("Native video review requires explicit BT.709 nclx metadata".into());
            }
            if color.replace(body[10] & 0x80 != 0).is_some() {
                return Err("Video has ambiguous color metadata".into());
            }
        }
        bytes = &bytes[n..];
    }
    Ok(())
}
