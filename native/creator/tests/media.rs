use external_cas_creator::{
    Dimensions, FrameRate,
    media::{self, AudioTrack, ColorRange, GifWriter, Mp4Writer, VideoOptions},
};
use std::{io::Cursor, process::Command};

fn pixels(size: Dimensions, frame: u32) -> Vec<u8> {
    let mut data = vec![0; size.rgba_len().unwrap()];
    for (i, p) in data.chunks_exact_mut(4).enumerate() {
        p.copy_from_slice(&[
            if (i / size.width as usize + frame as usize) % 8 < 4 {
                220
            } else {
                20
            },
            40,
            160,
            255,
        ]);
    }
    data
}
fn video(
    size: Dimensions,
    fps: FrameRate,
    count: u32,
    audio: bool,
) -> (Vec<u8>, media::MediaReceipt) {
    let track = audio.then(|| {
        let n = media::audio_samples_for_video(count, fps, 48000).unwrap() as usize;
        let mut pcm = vec![0.0; n * 2];
        // A well separated pulse, with an identifiable time origin.
        for i in 1200..(1250.min(n)) {
            pcm[2 * i] = 0.4;
            pcm[2 * i + 1] = 0.4;
        }
        AudioTrack {
            sample_rate: 48000,
            interleaved_stereo: pcm,
        }
    });
    let mut writer = Mp4Writer::new(
        Cursor::new(Vec::new()),
        size,
        fps,
        count,
        VideoOptions {
            qp: 8,
            ..Default::default()
        },
        track,
    )
    .unwrap();
    for i in 0..count {
        writer.push_frame(i, &pixels(size, i)).unwrap();
    }
    let (output, receipt) = writer.finish().unwrap();
    (output.into_inner(), receipt)
}

#[test]
fn png_retains_exact_rgba_and_srgb_tag() {
    let size = Dimensions {
        width: 3,
        height: 2,
    };
    let mut source = pixels(size, 0);
    source[3] = 17;
    source[7] = 0;
    let mut bytes = Vec::new();
    media::write_png(&mut bytes, size, &source).unwrap();
    let decoded = image::load_from_memory(&bytes).unwrap().into_rgba8();
    assert_eq!(decoded.dimensions(), (3, 2));
    assert_eq!(decoded.into_raw(), source);
    let reader = png::Decoder::new(Cursor::new(bytes)).read_info().unwrap();
    assert!(reader.info().srgb.is_some());
}

#[test]
fn gif_preserves_count_loop_and_cumulative_rational_timing() {
    let size = Dimensions {
        width: 16,
        height: 16,
    };
    let fps = FrameRate {
        numerator: 30000,
        denominator: 1001,
    };
    let mut writer = GifWriter::new(Vec::new(), size, fps, 30, 100).unwrap();
    for i in 0..30 {
        writer.push_frame(i, &pixels(size, i)).unwrap();
    }
    let (bytes, receipt) = writer.finish().unwrap();
    assert_eq!(receipt.frames, 30);
    let mut decoder = gif::DecodeOptions::new()
        .read_info(Cursor::new(bytes))
        .unwrap();
    assert_eq!(decoder.repeat(), gif::Repeat::Infinite);
    let (mut count, mut duration) = (0, 0u64);
    while let Some(frame) = decoder.read_next_frame().unwrap() {
        count += 1;
        duration += u64::from(frame.delay);
        assert_eq!((frame.width, frame.height), (16, 16));
    }
    assert_eq!(count, 30);
    assert_eq!(duration, 100);
}

#[test]
fn gif_derivative_preserves_each_explicit_integer_delay() {
    let size = Dimensions {
        width: 16,
        height: 16,
    };
    let fps = FrameRate {
        numerator: 30,
        denominator: 1,
    };
    let mut writer = GifWriter::new(Vec::new(), size, fps, 4, 100).unwrap();
    assert!(
        writer
            .push_frame_with_delay(0, &pixels(size, 0), 0)
            .is_err()
    );
    let expected = [1u16, 3, 71, 65535];
    for (index, delay) in expected.into_iter().enumerate() {
        writer
            .push_frame_with_delay(index as u32, &pixels(size, index as u32), delay)
            .unwrap();
    }
    let (bytes, receipt) = writer.finish().unwrap();
    assert_eq!(receipt.frames, 4);
    let mut reader = gif::DecodeOptions::new()
        .read_info(Cursor::new(bytes))
        .unwrap();
    let mut actual = Vec::new();
    while let Some(frame) = reader.read_next_frame().unwrap() {
        actual.push(frame.delay);
    }
    assert_eq!(actual, expected);
}

#[test]
fn rejects_missing_duplicate_frames_and_implicit_alpha_loss() {
    let size = Dimensions {
        width: 16,
        height: 16,
    };
    let fps = FrameRate {
        numerator: 60,
        denominator: 1,
    };
    let mut writer = GifWriter::new(Vec::new(), size, fps, 2, 100).unwrap();
    assert!(writer.push_frame(1, &pixels(size, 0)).is_err());
    writer.push_frame(0, &pixels(size, 0)).unwrap();
    assert!(writer.push_frame(0, &pixels(size, 0)).is_err());
    assert!(writer.finish().is_err());
    let mut writer = Mp4Writer::new(
        Cursor::new(Vec::new()),
        size,
        fps,
        2,
        VideoOptions::default(),
        None,
    )
    .unwrap();
    let mut alpha = pixels(size, 0);
    alpha[3] = 127;
    assert!(writer.push_frame(0, &alpha).is_err());
    assert!(writer.finish().is_err());
    assert!(
        Mp4Writer::new(
            Cursor::new(Vec::new()),
            Dimensions {
                width: 17,
                height: 16
            },
            fps,
            2,
            VideoOptions::default(),
            None
        )
        .is_err()
    );
}

#[test]
fn mp4_exact_fractional_timestamps_cropped_geometry_and_music_edits() {
    let size = Dimensions {
        width: 34,
        height: 18,
    };
    let fps = FrameRate {
        numerator: 60000,
        denominator: 1001,
    };
    let (bytes, receipt) = video(size, fps, 6, true);
    assert_eq!(receipt.audio_samples_per_channel, 4805);
    assert!(bytes.windows(8).any(|s| s == b"colrnclx"));
    let movie = mp4::Mp4Reader::read_header(Cursor::new(&bytes), bytes.len() as u64).unwrap();
    let track = &movie.moov.traks[0];
    assert_eq!(track.mdia.mdhd.timescale, 60000);
    assert_eq!(track.mdia.mdhd.duration, 6006);
    assert_eq!(track.mdia.minf.stbl.stsz.sample_count, 6);
    let stts = &track.mdia.minf.stbl.stts.entries;
    assert_eq!(stts.len(), 1);
    assert_eq!(stts[0].sample_delta, 1001);
    let audio = &movie.moov.traks[1];
    assert_eq!(audio.mdia.mdhd.timescale, 48000);
    assert_eq!(audio.mdia.mdhd.duration, 4805 + 1024);
    let edit = &audio.edts.as_ref().unwrap().elst.as_ref().unwrap().entries[0];
    assert_eq!(edit.media_time, 1024);
    assert_eq!(edit.segment_duration, movie.moov.mvhd.duration);
    assert_eq!(
        movie.moov.mvhd.duration * 60000,
        u64::from(movie.moov.mvhd.timescale) * 6006
    );
}

#[test]
#[ignore = "Uses external ffmpeg/ffprobe only as independent development oracles, never as product dependencies"]
fn independent_media_decode_oracle() {
    let dir = tempfile::tempdir().unwrap();
    let size = Dimensions {
        width: 34,
        height: 18,
    };
    for (name, fps, count) in [
        (
            "sixty",
            FrameRate {
                numerator: 60,
                denominator: 1,
            },
            60,
        ),
        (
            "fractional",
            FrameRate {
                numerator: 60000,
                denominator: 1001,
            },
            6,
        ),
    ] {
        let (bytes, receipt) = video(size, fps, count, true);
        let path = dir.path().join(format!("{name}.mp4"));
        std::fs::write(&path, &bytes).unwrap();
        let probe = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-count_frames",
                "-show_streams",
                "-show_format",
                "-of",
                "json",
            ])
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            probe.status.success(),
            "{}",
            String::from_utf8_lossy(&probe.stderr)
        );
        let info: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
        let streams = info["streams"].as_array().unwrap();
        let v = streams.iter().find(|s| s["codec_type"] == "video").unwrap();
        assert_eq!(v["width"], size.width);
        assert_eq!(v["height"], size.height);
        assert_eq!(v["nb_read_frames"], count.to_string());
        assert_eq!(v["color_space"], "bt709");
        assert_eq!(v["color_transfer"], "bt709");
        assert_eq!(v["color_range"], "tv");
        assert_eq!(
            v["avg_frame_rate"],
            format!("{}/{}", fps.numerator, fps.denominator)
        );
        let actual_duration = v["duration"].as_str().unwrap().parse::<f64>().unwrap();
        assert!((actual_duration - fps.seconds(u64::from(count))).abs() < 0.000001);
        let audio_info = streams.iter().find(|s| s["codec_type"] == "audio").unwrap();
        let audio_duration = audio_info["duration"]
            .as_str()
            .unwrap()
            .parse::<f64>()
            .unwrap();
        assert!((audio_duration - fps.seconds(u64::from(count))).abs() < 1.0 / 48000.0);
        let decoded = Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(&path)
            .args([
                "-map", "0:v:0", "-f", "rawvideo", "-pix_fmt", "yuv420p", "-",
            ])
            .output()
            .unwrap();
        assert!(
            decoded.status.success(),
            "{}",
            String::from_utf8_lossy(&decoded.stderr)
        );
        assert_eq!(
            decoded.stdout.len(),
            size.width as usize * size.height as usize * 3 / 2 * count as usize
        );
        // A decodable black or reordered stream would pass a frame-count check.
        // Compare the independently decoded luma against the moving source.
        let transfer = |byte: u8| {
            let s = f64::from(byte) / 255.0;
            let linear = if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            };
            if linear < 0.018 {
                4.5 * linear
            } else {
                1.099 * linear.powf(0.45) - 0.099
            }
        };
        let pixels_per_frame = (size.width * size.height) as usize;
        let mut luma_error = 0f64;
        for (i, raw) in decoded
            .stdout
            .chunks_exact(pixels_per_frame * 3 / 2)
            .enumerate()
        {
            for (source, &actual) in pixels(size, i as u32)
                .chunks_exact(4)
                .zip(&raw[..pixels_per_frame])
            {
                let expected = (16.0
                    + 219.0
                        * (0.2126 * transfer(source[0])
                            + 0.7152 * transfer(source[1])
                            + 0.0722 * transfer(source[2])))
                .round();
                luma_error += (f64::from(actual) - expected).abs();
            }
        }
        assert!(
            luma_error / ((pixels_per_frame * count as usize) as f64) < 3.0,
            "Unexpected independently decoded luma distortion"
        );
        let decoded = Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(&path)
            .args(["-map", "0:a:0", "-f", "f32le", "-acodec", "pcm_f32le", "-"])
            .output()
            .unwrap();
        assert!(
            decoded.status.success(),
            "{}",
            String::from_utf8_lossy(&decoded.stderr)
        );
        let samples = decoded
            .stdout
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
            .collect::<Vec<_>>();
        // Decoders can return a padded final AAC frame; the container's exact
        // presentation edit is independently checked above, and the first sound
        // must nevertheless land at its original sample position.
        assert!(samples.len() / 2 >= receipt.audio_samples_per_channel as usize);
        let peak = samples
            .chunks_exact(2)
            .enumerate()
            .max_by(|a, b| a.1[0].abs().total_cmp(&b.1[0].abs()))
            .unwrap()
            .0;
        assert!(
            (1180..1280).contains(&peak),
            "AAC priming shifted pulse to {peak}"
        );
        eprintln!(
            "{name}: video {} frames, {:.9}s; AAC decoded {} samples/channel, presented {}, pulse peak {}",
            count,
            fps.seconds(u64::from(count)),
            samples.len() / 2,
            receipt.audio_samples_per_channel,
            peak
        );
    }
    // Full-range colour signalling is explicit as well.
    let fps = FrameRate {
        numerator: 60,
        denominator: 1,
    };
    let mut writer = Mp4Writer::new(
        Cursor::new(Vec::new()),
        size,
        fps,
        2,
        VideoOptions {
            color_range: ColorRange::Full,
            ..Default::default()
        },
        None,
    )
    .unwrap();
    for i in 0..2 {
        writer.push_frame(i, &pixels(size, i)).unwrap();
    }
    let (output, _) = writer.finish().unwrap();
    let path = dir.path().join("full-range.mp4");
    std::fs::write(&path, output.into_inner()).unwrap();
    let probe = Command::new("ffprobe")
        .args(["-v", "error", "-show_streams", "-of", "json"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(probe.status.success());
    let info: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
    assert_eq!(info["streams"][0]["color_range"], "pc");
}

#[test]
#[ignore = "One default-resolution encode and independent FFmpeg decode; development qualification only"]
fn independent_default_4k_geometry_level_and_decode() {
    let size = Dimensions {
        width: 2160,
        height: 3840,
    };
    let fps = FrameRate {
        numerator: 60,
        denominator: 1,
    };
    let started = std::time::Instant::now();
    let mut writer = Mp4Writer::new(
        Cursor::new(Vec::new()),
        size,
        fps,
        1,
        VideoOptions::default(),
        None,
    )
    .unwrap();
    writer.push_frame(0, &pixels(size, 0)).unwrap();
    let (output, receipt) = writer.finish().unwrap();
    let bytes = output.into_inner();
    let encoded_seconds = started.elapsed().as_secs_f64();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("default-4k.mp4");
    std::fs::write(&path, &bytes).unwrap();
    let probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-count_frames",
            "-show_streams",
            "-of",
            "json",
        ])
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        probe.status.success(),
        "{}",
        String::from_utf8_lossy(&probe.stderr)
    );
    assert!(
        probe.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&probe.stderr)
    );
    let info: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
    let video = &info["streams"][0];
    assert_eq!(video["width"], 2160);
    assert_eq!(video["height"], 3840);
    assert_eq!(video["nb_read_frames"], "1");
    assert_eq!(video["avg_frame_rate"], "60/1");
    assert!(video["level"].as_u64().unwrap() >= 52);
    assert_eq!(video["color_space"], "bt709");
    assert_eq!(receipt.frames, 1);
    eprintln!(
        "4K qualification:2160×3840 at60fps, Main level{},1 independently decoded frame,{}bytes,{encoded_seconds:.3}s encode in this unoptimized test profile; not a real-Sim throughput benchmark",
        video["level"],
        bytes.len()
    );
}
