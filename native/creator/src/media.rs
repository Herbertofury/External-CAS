//! Frame-at-a-time Rust media export. Callers publish their fresh staging file
//! only after `finish` succeeds. Encoders never resize or substitute frames.
//! PNG/GIF consume sRGB RGBA8. H.264 converts opaque sRGB RGBA8 to tagged BT.709.
use crate::{Dimensions, FrameRate, Result};
use mp4::{ReadBox, WriteBox};
use oxideav_core::{
    CodecId, CodecParameters, Encoder, Frame, PixelFormat, Rational, VideoFrame, VideoPlane,
};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    io::{Read, Seek, SeekFrom, Write},
};

fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub fn audio_samples_for_video(frames: u32, fps: FrameRate, sample_rate: u32) -> Result<u64> {
    fps.validate()?;
    if sample_rate == 0 {
        return Err("Audio sample rate must be positive".into());
    }
    let n = u128::from(frames) * u128::from(fps.denominator) * u128::from(sample_rate);
    u64::try_from((n + u128::from(fps.numerator) / 2) / u128::from(fps.numerator))
        .map_err(|_| "Soundtrack duration overflows".into())
}
fn lcm(a: u32, b: u32) -> Option<u32> {
    let (mut x, mut y) = (a, b);
    while y != 0 {
        (x, y) = (y, x % y);
    }
    (a / x).checked_mul(b)
}
fn audio_frequency_index(rate: u32) -> Result<mp4::SampleFreqIndex> {
    let rates = [
        96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000,
    ];
    let index = rates
        .iter()
        .position(|&r| r == rate)
        .ok_or("AAC sample rate is unsupported; resample explicitly")?;
    mp4::SampleFreqIndex::try_from(index as u8).map_err(error)
}

/// ITU-T H.264 Annex A, Table A-1 (Main profile). The upstream encoder
/// selects level from frame area alone. Account for the actual frame rate,
/// dimensions, reference buffer, and observed coded-buffer demand. QP is never
/// changed to fit a level. Fixed counters below avoid buffering encoded media.
fn h264_level(size: Dimensions, fps: FrameRate, references: u32, budget: &CpbBudget) -> Result<u8> {
    let w = u128::from(size.width.div_ceil(16));
    let h = u128::from(size.height.div_ceil(16));
    let area = w * h;
    let numerator = u128::from(fps.numerator);
    let denominator = u128::from(fps.denominator);
    for (index, &(level, mbps, fs, dpb, _, cpb)) in LEVELS.iter().enumerate() {
        if area <= u128::from(fs)
            && w * w <= 8 * u128::from(fs)
            && h * h <= 8 * u128::from(fs)
            && area * numerator <= u128::from(mbps) * denominator
            && area * u128::from(references.max(1)) <= u128::from(dpb)
            && budget.peak[index] <= u128::from(cpb) * 1000 * numerator
        {
            return Ok(level);
        }
    }
    Err("Requested H.264 geometry, frame rate, or coded-buffer demand exceeds level 6.2; choose explicit lower dimensions/rate or a higher QP".into())
}
// level, MaxMBPS, MaxFS, MaxDpbMbs, MaxBR(kbit/s), MaxCPB(kbit)
const LEVELS: &[(u8, u32, u32, u32, u32, u32)] = &[
    (10, 1485, 99, 396, 64, 175),
    (11, 3000, 396, 900, 192, 500),
    (12, 6000, 396, 2376, 384, 1000),
    (13, 11880, 396, 2376, 768, 2000),
    (20, 11880, 396, 2376, 2000, 2000),
    (21, 19800, 792, 4752, 4000, 4000),
    (22, 20250, 1620, 8100, 4000, 4000),
    (30, 40500, 1620, 8100, 10000, 10000),
    (31, 108000, 3600, 18000, 14000, 14000),
    (32, 216000, 5120, 20480, 20000, 20000),
    (40, 245760, 8192, 32768, 20000, 25000),
    (41, 245760, 8192, 32768, 50000, 62500),
    (42, 522240, 8704, 34816, 50000, 62500),
    (50, 589824, 22080, 110400, 135000, 135000),
    (51, 983040, 36864, 184320, 240000, 240000),
    (52, 2073600, 36864, 184320, 240000, 240000),
    (60, 4177920, 139264, 696320, 240000, 240000),
    (61, 8355840, 139264, 696320, 480000, 480000),
    (62, 16711680, 139264, 696320, 800000, 800000),
];
#[derive(Default)]
struct CpbBudget {
    occupancy: [u128; 19],
    peak: [u128; 19],
}
impl CpbBudget {
    fn observe(&mut self, fps: FrameRate, bytes: usize) {
        // Rational leaky-bucket accounting, scaled by fps numerator. A large
        // IDR may use the declared buffer; extrapolating that one frame into
        // a permanent bitrate would needlessly reject premium CQP captures.
        let incoming = bytes as u128 * 8 * u128::from(fps.numerator);
        for (index, &(_, _, _, _, rate, _)) in LEVELS.iter().enumerate() {
            let drained = u128::from(rate) * 1000 * u128::from(fps.denominator);
            self.occupancy[index] = self.occupancy[index].saturating_sub(drained) + incoming;
            self.peak[index] = self.peak[index].max(self.occupancy[index]);
        }
    }
}
fn write_aac_packet<W: Write + Seek>(
    writer: &mut mp4::Mp4Writer<W>,
    adts: &[u8],
    index: u64,
    duration: u32,
) -> Result<()> {
    if adts.len() < 7 || adts[0] != 0xff || adts[1] & 0xf6 != 0xf0 || adts[1] & 1 == 0 {
        return Err("AAC encoder returned an unexpected ADTS header".into());
    }
    let length = ((usize::from(adts[3]) & 3) << 11)
        | (usize::from(adts[4]) << 3)
        | (usize::from(adts[5]) >> 5);
    if length != adts.len() || adts[6] & 3 != 0 {
        return Err("AAC encoder returned an invalid frame extent".into());
    }
    writer
        .write_sample(
            2,
            &mp4::Mp4Sample {
                start_time: index * 1024,
                duration,
                rendering_offset: 0,
                is_sync: true,
                bytes: adts[7..].to_vec().into(),
            },
        )
        .map_err(error)
}
fn srgb_to_bt709_table() -> [f32; 256] {
    std::array::from_fn(|i| {
        let s = i as f64 / 255.0;
        let linear = if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        };
        (if linear < 0.018 {
            4.5 * linear
        } else {
            1.099 * linear.powf(0.45) - 0.099
        }) as f32
    })
}
fn rgba_to_video_frame(
    size: Dimensions,
    coded_size: Dimensions,
    rgba: &[u8],
    index: u32,
    table: &[f32; 256],
    range: ColorRange,
) -> VideoFrame {
    let (w, h) = (coded_size.width as usize, coded_size.height as usize);
    let (source_w, source_h) = (size.width as usize, size.height as usize);
    let mut y = vec![0; w * h];
    let mut u = vec![0; w * h / 4];
    let mut v = vec![0; w * h / 4];
    let (y_offset, y_scale, c_scale) = match range {
        ColorRange::Limited => (16.0, 219.0, 224.0),
        ColorRange::Full => (0.0, 255.0, 255.0),
    };
    let byte = |x: f32| x.round().clamp(0.0, 255.0) as u8;
    for row in (0..h).step_by(2) {
        for col in (0..w).step_by(2) {
            let mut mean = [0.0f32; 3];
            for dy in 0..2 {
                for dx in 0..2 {
                    let p = (row + dy) * w + col + dx;
                    // H.264 codes whole macroblocks. Replicate only the outer
                    // edge into padding; the SPS display crop removes it.
                    let at = 4
                        * ((row + dy).min(source_h - 1) * source_w + (col + dx).min(source_w - 1));
                    let [r, g, b] = [
                        table[rgba[at] as usize],
                        table[rgba[at + 1] as usize],
                        table[rgba[at + 2] as usize],
                    ];
                    y[p] = byte(y_offset + y_scale * (0.2126 * r + 0.7152 * g + 0.0722 * b));
                    mean[0] += r * 0.25;
                    mean[1] += g * 0.25;
                    mean[2] += b * 0.25;
                }
            }
            let [r, g, b] = mean;
            let uv = (row / 2) * (w / 2) + col / 2;
            u[uv] = byte(128.0 + c_scale * (-0.114_572 * r - 0.385_428 * g + 0.5 * b));
            v[uv] = byte(128.0 + c_scale * (0.5 * r - 0.454_153 * g - 0.045_847 * b));
        }
    }
    VideoFrame {
        pts: Some(i64::from(index)),
        planes: vec![
            VideoPlane { stride: w, data: y },
            VideoPlane {
                stride: w / 2,
                data: u,
            },
            VideoPlane {
                stride: w / 2,
                data: v,
            },
        ],
    }
}

/// Published oxideav-h264 0.1.12 needs macroblock-aligned input. Add only a
/// standards display crop to its own progressive 4:2:0 Main/Baseline SPS. No
/// source pixel is resized or omitted; coded padding is outside the display.
/// This deliberately rejects a changed encoder syntax instead of guessing.
fn display_sps(sps: &[u8], coded: Dimensions, display: Dimensions) -> Result<Vec<u8>> {
    if coded == display {
        return Ok(sps.to_vec());
    }
    use oxideav_h264::{
        encoder::{bitstream::BitWriter, nal::insert_emulation_prevention},
        nal::rbsp_from_nal_payload,
        sps::Sps,
    };
    if sps.first().is_none_or(|b| b & 0x1f != 7) {
        return Err("Generated H.264 parameter set is not an SPS".into());
    }
    let rbsp = rbsp_from_nal_payload(&sps[1..]);
    let parsed = Sps::parse(&rbsp).map_err(error)?;
    if !matches!(parsed.profile_idc, 66 | 77)
        || !parsed.frame_mbs_only_flag
        || parsed.frame_cropping.is_some()
        || parsed.cropped_dimensions() != (coded.width, coded.height)
    {
        return Err("Generated H.264 SPS is incompatible with exact display cropping".into());
    }
    // The dependency's SPS parser is public but its bit cursor is private.
    // This bounded cursor locates one flag in our own validated output only.
    struct Bits<'a> {
        bytes: &'a [u8],
        position: usize,
    }
    impl Bits<'_> {
        fn u(&mut self, count: usize) -> Result<u32> {
            if count > 32 || self.position + count > self.bytes.len() * 8 {
                return Err("Truncated generated SPS".into());
            }
            let mut value = 0;
            for _ in 0..count {
                value = (value << 1)
                    | u32::from((self.bytes[self.position / 8] >> (7 - self.position % 8)) & 1);
                self.position += 1;
            }
            Ok(value)
        }
        fn ue(&mut self) -> Result<u32> {
            let mut zeros = 0usize;
            while self.u(1)? == 0 {
                zeros += 1;
                if zeros >= 32 {
                    return Err("Generated SPS Exp-Golomb value overflows".into());
                }
            }
            Ok(((1u32 << zeros) - 1) + self.u(zeros)?)
        }
    }
    let mut reader = Bits {
        bytes: &rbsp,
        position: 0,
    };
    reader.u(24).map_err(error)?; // profile, constraints, level
    reader.ue().map_err(error)?; // sequence_parameter_set_id
    reader.ue().map_err(error)?; // log2_max_frame_num_minus4
    if reader.ue().map_err(error)? != 0 {
        return Err("Generated H.264 SPS has an unexpected picture-order syntax".into());
    }
    reader.ue().map_err(error)?; // log2_max_pic_order_cnt_lsb_minus4
    reader.ue().map_err(error)?; // max_num_ref_frames
    reader.u(1).map_err(error)?; // gaps_in_frame_num_value_allowed_flag
    reader.ue().map_err(error)?; // pic_width_in_mbs_minus1
    reader.ue().map_err(error)?; // pic_height_in_map_units_minus1
    if reader.u(1).map_err(error)? != 1 {
        return Err("Generated H.264 SPS is not progressive".into());
    }
    reader.u(1).map_err(error)?; // direct_8x8_inference_flag
    let crop_bit = reader.position;
    if reader.u(1).map_err(error)? != 0 {
        return Err("Generated H.264 SPS already has a display crop".into());
    }
    let mut writer = BitWriter::new();
    let mut prefix = Bits {
        bytes: &rbsp,
        position: 0,
    };
    while prefix.position != crop_bit {
        writer.u(1, prefix.u(1).map_err(error)?);
    }
    writer.u(1, 1); // frame_cropping_flag
    writer.ue(0);
    writer.ue((coded.width - display.width) / 2);
    writer.ue(0);
    writer.ue((coded.height - display.height) / 2);
    // Preserve all remaining VUI syntax, then restore byte alignment.
    let last = rbsp
        .iter()
        .rposition(|&byte| byte != 0)
        .ok_or("Generated SPS omits RBSP stop bit")?;
    let stop = last * 8 + 7 - rbsp[last].trailing_zeros() as usize;
    if reader.position > stop {
        return Err("Generated SPS omits its VUI flag".into());
    }
    while reader.position < stop {
        writer.u(1, reader.u(1).map_err(error)?);
    }
    writer.rbsp_trailing_bits();
    let patched = writer.into_bytes();
    if Sps::parse(&patched).map_err(error)?.cropped_dimensions() != (display.width, display.height)
    {
        return Err("H.264 display crop failed its geometry check".into());
    }
    let mut nal = vec![sps[0]];
    nal.extend_from_slice(&insert_emulation_prevention(&patched));
    Ok(nal)
}

/// mp4-rust streams chunks, but has no writer edit-list/colour setters. Its box
/// model supplies edits at finalization. Only terminal metadata is rewritten;
/// encoded pictures and mdat are never read back or buffered as a whole movie.
fn finalize_moov<W: Read + Write + Seek>(
    output: &mut W,
    duration: u64,
    has_audio: bool,
    range: ColorRange,
    video_level: u8,
) -> Result<()> {
    let length = output.seek(SeekFrom::End(0)).map_err(error)?;
    output.seek(SeekFrom::Start(0)).map_err(error)?;
    let (start, size) = loop {
        let start = output.stream_position().map_err(error)?;
        if start + 8 > length {
            return Err("MP4 writer omitted its final metadata".into());
        }
        let mut header = [0u8; 8];
        output.read_exact(&mut header).map_err(error)?;
        let short = u32::from_be_bytes(header[..4].try_into().map_err(error)?);
        let mut size = u64::from(short);
        if short == 1 {
            let mut ext = [0u8; 8];
            output.read_exact(&mut ext).map_err(error)?;
            size = u64::from_be_bytes(ext);
        }
        if size < 8 || start.checked_add(size).is_none_or(|n| n > length) {
            return Err("MP4 writer produced an invalid box extent".into());
        }
        if &header[4..] == b"moov" {
            if short == 1 || start + size != length {
                return Err("Expected one terminal MP4 movie metadata box".into());
            }
            break (start, size);
        }
        output.seek(SeekFrom::Start(start + size)).map_err(error)?;
    };
    let mut moov = mp4::MoovBox::read_box(&mut *output, size).map_err(error)?;
    if moov.traks.len() != if has_audio { 2 } else { 1 } {
        return Err("Unexpected MP4 track count".into());
    }
    moov.mvhd.duration = duration;
    moov.mvhd.version = if duration > u64::from(u32::MAX) { 1 } else { 0 };
    for track in &mut moov.traks {
        track.tkhd.duration = duration;
        track.tkhd.version = if duration > u64::from(u32::MAX) { 1 } else { 0 };
    }
    let avcc = &mut moov.traks[0]
        .mdia
        .minf
        .stbl
        .stsd
        .avc1
        .as_mut()
        .ok_or("Missing AVC sample entry")?
        .avcc;
    avcc.avc_level_indication = video_level;
    for nal in &mut avcc.sequence_parameter_sets {
        if nal.bytes.len() < 4 || nal.bytes[0] & 0x1f != 7 {
            return Err("Malformed generated SPS at MP4 finalization".into());
        }
        // First RBSP bytes are profile/constraint/level; our Main profile
        // cannot contain an emulation-prevention sequence in that prefix.
        nal.bytes[3] = video_level;
    }
    if has_audio {
        let track = &mut moov.traks[1];
        track.edts = Some(Default::default());
        let edts = track.edts.as_mut().ok_or("Missing AAC edit container")?;
        edts.elst = Some(Default::default());
        let elst = edts.elst.as_mut().ok_or("Missing AAC edit list")?;
        elst.version = 1;
        elst.entries.push(Default::default());
        let edit = elst.entries.last_mut().ok_or("Missing AAC edit entry")?;
        edit.segment_duration = duration;
        edit.media_time = 1024;
        edit.media_rate = 1;
    }
    let mut bytes = Vec::new();
    moov.write_box(&mut bytes).map_err(error)?;
    let bytes = tag_color_boxes(&bytes, range)?;
    if (bytes.len() as u64) < size {
        return Err("Final MP4 metadata unexpectedly shrank".into());
    }
    output.seek(SeekFrom::Start(start)).map_err(error)?;
    output.write_all(&bytes).map_err(error)?;
    Ok(())
}

/// Insert ISO/IEC 14496-12 nclx in our own AVC entry. Chunk offsets stay valid:
/// mdat is before this terminal moov. This is not an untrusted-file remuxer.
fn tag_color_boxes(bytes: &[u8], range: ColorRange) -> Result<Vec<u8>> {
    let mut result = Vec::new();
    let mut offset = 0usize;
    while offset < bytes.len() {
        if bytes.len() - offset < 8 {
            return Err("Incomplete generated MP4 box".into());
        }
        let n = u32::from_be_bytes(bytes[offset..offset + 4].try_into().map_err(error)?) as usize;
        if n < 8 || n > bytes.len() - offset {
            return Err("Invalid generated MP4 box".into());
        }
        let kind = &bytes[offset + 4..offset + 8];
        let body = &bytes[offset + 8..offset + n];
        let prefix = match kind {
            b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" => Some(0),
            b"stsd" => Some(8),
            b"avc1" => Some(78),
            _ => None,
        };
        let body = if let Some(prefix) = prefix {
            if body.len() < prefix {
                return Err("Truncated generated MP4 container".into());
            }
            let mut out = body[..prefix].to_vec();
            out.extend_from_slice(&tag_color_boxes(&body[prefix..], range)?);
            if kind == b"avc1" {
                out.extend_from_slice(&19u32.to_be_bytes());
                out.extend_from_slice(b"colrnclx");
                out.extend_from_slice(&1u16.to_be_bytes());
                out.extend_from_slice(&1u16.to_be_bytes());
                out.extend_from_slice(&1u16.to_be_bytes());
                out.push(if range == ColorRange::Full { 0x80 } else { 0 });
            }
            out
        } else {
            body.to_vec()
        };
        let len =
            u32::try_from(body.len() + 8).map_err(|_| "MP4 metadata box exceeds 32-bit size")?;
        result.extend_from_slice(&len.to_be_bytes());
        result.extend_from_slice(kind);
        result.extend_from_slice(&body);
        offset += n;
    }
    Ok(result)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorRange {
    Limited,
    Full,
}

#[derive(Clone, Copy, Debug)]
pub struct VideoOptions {
    /// Constant quantizer, not CRF. Smaller values retain more detail. PNG frame
    /// masters remain the lossless source; 4:2:0 is a delivery derivative.
    pub qp: u8,
    pub color_range: ColorRange,
    pub keyframe_interval: u32,
    pub audio_bitrate: u32,
}
impl Default for VideoOptions {
    fn default() -> Self {
        Self {
            qp: 14,
            color_range: ColorRange::Limited,
            keyframe_interval: 120,
            audio_bitrate: 320_000,
        }
    }
}

/// Already edited stereo soundtrack, exactly the movie duration rounded to the
/// nearest sample. This API never truncates or loops the supplied soundtrack.
#[derive(Clone, Debug)]
pub struct AudioTrack {
    pub sample_rate: u32,
    pub interleaved_stereo: Vec<f32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaReceipt {
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub frames: u32,
    pub fps: FrameRate,
    pub color: String,
    pub audio_samples_per_channel: u64,
    pub audio_sample_rate: Option<u32>,
}

fn validate_rgba(size: Dimensions, rgba: &[u8]) -> Result<()> {
    if rgba.len() != size.rgba_len()? {
        return Err("RGBA buffer length differs from capture dimensions".into());
    }
    Ok(())
}

/// Lossless RGBA PNG with explicit sRGB interpretation; retains partial alpha.
pub fn write_png(output: impl Write, size: Dimensions, rgba: &[u8]) -> Result<()> {
    validate_rgba(size, rgba)?;
    let mut encoder = png::Encoder::new(output, size.width, size.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::High);
    encoder.set_source_srgb(png::SrgbRenderingIntent::RelativeColorimetric);
    let mut writer = encoder.write_header().map_err(error)?;
    writer.write_image_data(rgba).map_err(error)?;
    writer.finish().map_err(error)
}

pub struct GifWriter<W: Write> {
    writer: gif::Encoder<W>,
    size: Dimensions,
    fps: FrameRate,
    expected: u32,
    next: u32,
    quantizer: imagequant::Attributes,
}
impl<W: Write> GifWriter<W> {
    pub fn new(
        output: W,
        size: Dimensions,
        fps: FrameRate,
        expected_frames: u32,
        quality: u8,
    ) -> Result<Self> {
        size.rgba_len()?;
        fps.validate()?;
        let width = u16::try_from(size.width).map_err(|_| "GIF width exceeds 65535")?;
        let height = u16::try_from(size.height).map_err(|_| "GIF height exceeds 65535")?;
        if expected_frames == 0 || quality == 0 || quality > 100 {
            return Err("GIF needs frames and quality 1–100".into());
        }
        if u64::from(fps.numerator) > 100 * u64::from(fps.denominator) {
            return Err("GIF cannot represent a frame shorter than one centisecond".into());
        }
        if (100 * u64::from(fps.denominator)).div_ceil(u64::from(fps.numerator))
            > u64::from(u16::MAX)
        {
            return Err("GIF frame duration exceeds 65535 centiseconds".into());
        }
        let mut quantizer = imagequant::new();
        quantizer.set_speed(1).map_err(error)?;
        quantizer.set_quality(0, quality).map_err(error)?;
        let mut writer = gif::Encoder::new(output, width, height, &[]).map_err(error)?;
        writer.set_repeat(gif::Repeat::Infinite).map_err(error)?;
        Ok(Self {
            writer,
            size,
            fps,
            expected: expected_frames,
            next: 0,
            quantizer,
        })
    }

    pub fn push_frame(&mut self, index: u32, rgba: &[u8]) -> Result<()> {
        self.push_frame_with_delay(index, rgba, gif_delay(self.fps, index)?)
    }

    /// Preserve an existing GIF's exact integer delay while preparing a
    /// separately reviewed size derivative. Zero delays are not representable
    /// by this finite frame timeline; no frame is dropped or merged.
    pub fn push_frame_with_delay(
        &mut self,
        index: u32,
        rgba: &[u8],
        delay_centiseconds: u16,
    ) -> Result<()> {
        check_index(index, self.next, self.expected)?;
        if delay_centiseconds == 0 {
            return Err("GIF frame delay must be at least one centisecond".into());
        }
        validate_rgba(self.size, rgba)?;
        // GIF has binary transparency: do not silently threshold antialiasing.
        if rgba.chunks_exact(4).any(|p| p[3] != 0 && p[3] != 255) {
            return Err(
                "GIF cannot preserve partial alpha; render an opaque background or use PNG masters"
                    .into(),
            );
        }
        let pixels = rgba
            .chunks_exact(4)
            .map(|p| imagequant::RGBA {
                r: p[0],
                g: p[1],
                b: p[2],
                a: p[3],
            })
            .collect::<Vec<_>>();
        let mut image = self
            .quantizer
            .new_image(
                pixels,
                self.size.width as usize,
                self.size.height as usize,
                0.0,
            )
            .map_err(error)?;
        let mut quantized = self.quantizer.quantize(&mut image).map_err(error)?;
        quantized.set_dithering_level(1.0).map_err(error)?;
        let (palette, indices) = quantized.remapped(&mut image).map_err(error)?;
        let transparent = palette.iter().position(|p| p.a == 0).map(|i| i as u8);
        let colors = palette
            .iter()
            .flat_map(|p| [p.r, p.g, p.b])
            .collect::<Vec<_>>();
        let frame = gif::Frame {
            width: self.size.width as u16,
            height: self.size.height as u16,
            delay: delay_centiseconds,
            dispose: if transparent.is_some() {
                gif::DisposalMethod::Background
            } else {
                gif::DisposalMethod::Keep
            },
            transparent,
            palette: Some(colors),
            buffer: Cow::Owned(indices),
            ..gif::Frame::default()
        };
        self.writer.write_frame(&frame).map_err(error)?;
        self.next += 1;
        Ok(())
    }

    pub fn finish(self) -> Result<(W, MediaReceipt)> {
        check_complete(self.next, self.expected)?;
        let receipt = MediaReceipt {
            codec: "gif/imagequant".into(),
            width: self.size.width,
            height: self.size.height,
            frames: self.next,
            fps: self.fps,
            color: "sRGB indexed; exact positive centisecond frame delays".into(),
            audio_samples_per_channel: 0,
            audio_sample_rate: None,
        };
        Ok((self.writer.into_inner().map_err(error)?, receipt))
    }
}
fn gif_delay(fps: FrameRate, index: u32) -> Result<u16> {
    let boundary = |n: u64| {
        (u128::from(n) * 100 * u128::from(fps.denominator) + u128::from(fps.numerator) / 2)
            / u128::from(fps.numerator)
    };
    u16::try_from(boundary(u64::from(index) + 1) - boundary(u64::from(index)))
        .map_err(|_| "GIF delay overflow".into())
}
fn check_index(index: u32, next: u32, expected: u32) -> Result<()> {
    if index != next || index >= expected {
        return Err(format!(
            "Expected frame {next} of {expected}, received {index}"
        ));
    }
    Ok(())
}
fn check_complete(actual: u32, expected: u32) -> Result<()> {
    if actual != expected {
        return Err(format!(
            "Incomplete media: received {actual} of {expected} frames"
        ));
    }
    Ok(())
}

struct AudioState {
    track: AudioTrack,
    encoder: oxideav_aac::encoder::StreamEncoder,
    input_samples: usize,
    packet_index: u64,
}

pub struct Mp4Writer<W: Read + Write + Seek> {
    writer: mp4::Mp4Writer<W>,
    encoder: Box<dyn Encoder>,
    size: Dimensions,
    coded_size: Dimensions,
    fps: FrameRate,
    expected: u32,
    next: u32,
    packets: u32,
    cpb_budget: CpbBudget,
    references: u32,
    options: VideoOptions,
    transfer: [f32; 256],
    audio: Option<AudioState>,
    movie_timescale: u32,
}

impl<W: Read + Write + Seek> Mp4Writer<W> {
    pub fn new(
        output: W,
        size: Dimensions,
        fps: FrameRate,
        expected_frames: u32,
        options: VideoOptions,
        audio: Option<AudioTrack>,
    ) -> Result<Self> {
        size.rgba_len()?;
        fps.validate()?;
        if size.width % 2 != 0 || size.height % 2 != 0 {
            return Err(
                "4:2:0 video needs even dimensions; no automatic cropping is performed".into(),
            );
        }
        let width = u16::try_from(size.width).map_err(|_| "MP4 video width exceeds 65535")?;
        let height = u16::try_from(size.height).map_err(|_| "MP4 video height exceeds 65535")?;
        let coded_size = Dimensions {
            width: size.width.div_ceil(16) * 16,
            height: size.height.div_ceil(16) * 16,
        };
        h264_level(coded_size, fps, 1, &CpbBudget::default())?;
        if expected_frames == 0 || options.qp > 51 || options.keyframe_interval == 0 {
            return Err("Invalid frame count, H.264 QP (0–51), or keyframe interval".into());
        }
        let mut params = CodecParameters::video(CodecId::new("h264"));
        params.width = Some(coded_size.width);
        params.height = Some(coded_size.height);
        params.pixel_format = Some(PixelFormat::Yuv420P);
        params.frame_rate = Some(Rational::new(
            i64::from(fps.numerator),
            i64::from(fps.denominator),
        ));
        params.options.insert("format", "avcc");
        params.options.insert("rc", "cqp");
        params.options.insert("qp", options.qp.to_string());
        params
            .options
            .insert("gop", options.keyframe_interval.to_string());
        params.options.insert("cabac", "true");
        params.options.insert("bframes", "0");
        let encoder = oxideav_h264::h264_encoder::make_encoder(&params).map_err(error)?;
        let avcc = oxideav_h264::avcc::AvcDecoderConfigurationRecord::parse(
            &encoder.output_params().extradata,
        )
        .map_err(error)?;
        let sps = display_sps(
            avcc.sps.first().ok_or("H.264 encoder omitted SPS")?,
            coded_size,
            size,
        )?;
        let references =
            oxideav_h264::sps::Sps::parse(&oxideav_h264::nal::rbsp_from_nal_payload(&sps[1..]))
                .map_err(error)?
                .max_num_ref_frames;
        let pps = avcc.pps.first().ok_or("H.264 encoder omitted PPS")?.clone();
        let mut audio_state = None;
        let mut movie_timescale = fps.numerator;
        if let Some(track) = audio {
            if track.interleaved_stereo.len() % 2 != 0 {
                return Err("Stereo soundtrack has an incomplete sample pair".into());
            }
            let needed = audio_samples_for_video(expected_frames, fps, track.sample_rate)?;
            if track.interleaved_stereo.len() as u64 / 2 != needed {
                return Err(format!(
                    "Soundtrack needs exactly {needed} stereo sample frames for this movie"
                ));
            }
            if track
                .interleaved_stereo
                .iter()
                .any(|s| !s.is_finite() || !(-1.0..=1.0).contains(s))
            {
                return Err(
                    "Soundtrack contains nonfinite or clipping samples; adjust gain before export"
                        .into(),
                );
            }
            audio_frequency_index(track.sample_rate)?;
            movie_timescale = lcm(movie_timescale, track.sample_rate)
                .ok_or("Movie/audio timebase exceeds MP4's integer timescale")?;
            let aac =
                oxideav_aac::encoder::StreamEncoder::new(oxideav_aac::encoder::EncoderConfig {
                    sample_rate: track.sample_rate,
                    channels: 2,
                    bitrate: options.audio_bitrate,
                })
                .map_err(error)?;
            audio_state = Some(AudioState {
                track,
                encoder: aac,
                input_samples: 0,
                packet_index: 0,
            });
        }
        let config = mp4::Mp4Config {
            major_brand: "isom".parse().map_err(error)?,
            minor_version: 512,
            compatible_brands: vec![
                "isom".parse().map_err(error)?,
                "iso2".parse().map_err(error)?,
                "avc1".parse().map_err(error)?,
                "mp41".parse().map_err(error)?,
            ],
            timescale: movie_timescale,
        };
        let mut writer = mp4::Mp4Writer::write_start(output, &config).map_err(error)?;
        writer
            .add_track(&mp4::TrackConfig {
                track_type: mp4::TrackType::Video,
                timescale: fps.numerator,
                language: "und".into(),
                media_conf: mp4::MediaConfig::AvcConfig(mp4::AvcConfig {
                    width,
                    height,
                    seq_param_set: sps,
                    pic_param_set: pps,
                }),
            })
            .map_err(error)?;
        if let Some(a) = &audio_state {
            writer
                .add_track(&mp4::TrackConfig {
                    track_type: mp4::TrackType::Audio,
                    timescale: a.track.sample_rate,
                    language: "und".into(),
                    media_conf: mp4::MediaConfig::AacConfig(mp4::AacConfig {
                        bitrate: options.audio_bitrate,
                        profile: mp4::AudioObjectType::AacLowComplexity,
                        freq_index: audio_frequency_index(a.track.sample_rate)?,
                        chan_conf: mp4::ChannelConfig::Stereo,
                    }),
                })
                .map_err(error)?;
        }
        Ok(Self {
            writer,
            encoder,
            size,
            coded_size,
            fps,
            expected: expected_frames,
            next: 0,
            packets: 0,
            cpb_budget: CpbBudget::default(),
            references,
            options,
            transfer: srgb_to_bt709_table(),
            audio: audio_state,
            movie_timescale,
        })
    }

    pub fn push_frame(&mut self, index: u32, rgba: &[u8]) -> Result<()> {
        check_index(index, self.next, self.expected)?;
        validate_rgba(self.size, rgba)?;
        if rgba.chunks_exact(4).any(|p| p[3] != 255) {
            return Err(
                "H.264 cannot retain alpha; render an opaque background or use PNG masters".into(),
            );
        }
        let frame = rgba_to_video_frame(
            self.size,
            self.coded_size,
            rgba,
            index,
            &self.transfer,
            self.options.color_range,
        );
        self.encoder
            .send_frame(&Frame::Video(frame))
            .map_err(error)?;
        self.drain_video()?;
        self.next += 1;
        self.drain_audio_through(self.next)?;
        Ok(())
    }
    fn drain_video(&mut self) -> Result<()> {
        loop {
            let packet = match self.encoder.receive_packet() {
                Ok(packet) => packet,
                Err(oxideav_core::Error::NeedMore | oxideav_core::Error::Eof) => break,
                Err(e) => return Err(error(e)),
            };
            if self.packets >= self.expected || packet.pts != Some(i64::from(self.packets)) {
                return Err(
                    "H.264 returned a missing, duplicate, or reordered display frame".into(),
                );
            }
            self.writer
                .write_sample(
                    1,
                    &mp4::Mp4Sample {
                        start_time: u64::from(self.packets) * u64::from(self.fps.denominator),
                        duration: self.fps.denominator,
                        rendering_offset: 0,
                        is_sync: packet.flags.keyframe,
                        bytes: {
                            self.cpb_budget.observe(self.fps, packet.data.len());
                            packet.data.into()
                        },
                    },
                )
                .map_err(error)?;
            self.packets += 1;
        }
        Ok(())
    }
    fn drain_audio_through(&mut self, video_frames: u32) -> Result<()> {
        let Some(a) = &mut self.audio else {
            return Ok(());
        };
        let due = audio_samples_for_video(video_frames, self.fps, a.track.sample_rate)? as usize;
        while a.input_samples < a.track.interleaved_stereo.len() / 2 && a.input_samples < due {
            let end = (a.input_samples + 1024).min(a.track.interleaved_stereo.len() / 2);
            let pcm = a.track.interleaved_stereo[a.input_samples * 2..end * 2]
                .iter()
                .map(|&x| {
                    if x <= -1.0 {
                        i16::MIN
                    } else {
                        (x * 32767.0).round() as i16
                    }
                })
                .collect::<Vec<_>>();
            let adts = a.encoder.encode_frame(&pcm).map_err(error)?;
            write_aac_packet(&mut self.writer, &adts, a.packet_index, 1024)?;
            a.packet_index += 1;
            a.input_samples = end;
        }
        Ok(())
    }
    pub fn finish(mut self) -> Result<(W, MediaReceipt)> {
        check_complete(self.next, self.expected)?;
        self.encoder.flush().map_err(error)?;
        self.drain_video()?;
        check_complete(self.packets, self.expected)?;
        self.drain_audio_through(self.expected)?;
        if let Some(a) = &mut self.audio {
            let adts = a.encoder.finish().map_err(error)?;
            let tail = (a.input_samples % 1024) as u32;
            write_aac_packet(
                &mut self.writer,
                &adts,
                a.packet_index,
                if tail == 0 { 1024 } else { tail },
            )?;
        }
        self.writer.write_end().map_err(error)?;
        let mut output = self.writer.into_writer();
        let duration = u64::from(self.expected)
            .checked_mul(u64::from(self.fps.denominator))
            .and_then(|n| n.checked_mul(u64::from(self.movie_timescale / self.fps.numerator)))
            .ok_or("Movie duration overflow")?;
        finalize_moov(
            &mut output,
            duration,
            self.audio.is_some(),
            self.options.color_range,
            h264_level(self.coded_size, self.fps, self.references, &self.cpb_budget)?,
        )?;
        output.flush().map_err(error)?;
        let receipt = MediaReceipt {
            codec: "h264-main/oxideav + mp4".into(),
            width: self.size.width,
            height: self.size.height,
            frames: self.next,
            fps: self.fps,
            color: format!(
                "BT.709 primaries/transfer/matrix, {:?} range, YUV 4:2:0; input sRGB",
                self.options.color_range
            ),
            audio_samples_per_channel: self
                .audio
                .as_ref()
                .map_or(0, |a| a.track.interleaved_stereo.len() as u64 / 2),
            audio_sample_rate: self.audio.as_ref().map(|a| a.track.sample_rate),
        };
        Ok((output, receipt))
    }
}

#[cfg(test)]
mod level_tests {
    use super::*;
    #[test]
    fn level_accounts_for_rate_and_peak_bytes_without_reducing_quality() {
        let fps = FrameRate {
            numerator: 60,
            denominator: 1,
        };
        let empty = CpbBudget::default();
        assert_eq!(
            h264_level(
                Dimensions {
                    width: 1920,
                    height: 1080
                },
                fps,
                1,
                &empty
            )
            .unwrap(),
            42
        );
        assert_eq!(
            h264_level(
                Dimensions {
                    width: 2160,
                    height: 3840
                },
                fps,
                1,
                &empty
            )
            .unwrap(),
            52
        );
        assert_eq!(
            h264_level(
                Dimensions {
                    width: 4320,
                    height: 7680
                },
                fps,
                1,
                &empty
            )
            .unwrap(),
            61
        );
        let mut sustained = CpbBudget::default();
        for _ in 0..300 {
            sustained.observe(
                FrameRate {
                    numerator: 30,
                    denominator: 1,
                },
                100_000,
            );
        }
        assert_eq!(
            h264_level(
                Dimensions {
                    width: 1920,
                    height: 1080
                },
                FrameRate {
                    numerator: 30,
                    denominator: 1
                },
                1,
                &sustained
            )
            .unwrap(),
            41
        );
        assert!(
            h264_level(
                Dimensions {
                    width: 65534,
                    height: 16
                },
                fps,
                1,
                &empty
            )
            .is_err()
        );
        let mut burst = CpbBudget::default();
        burst.observe(fps, 2_000_000);
        assert_eq!(
            h264_level(
                Dimensions {
                    width: 2160,
                    height: 3840
                },
                fps,
                1,
                &burst
            )
            .unwrap(),
            52
        );
        for _ in 0..600 {
            burst.observe(fps, 2_000_000);
        }
        assert!(
            h264_level(
                Dimensions {
                    width: 2160,
                    height: 3840
                },
                fps,
                1,
                &burst
            )
            .is_err()
        );
    }
}
