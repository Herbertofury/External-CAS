use external_cas_creator::{
    Dimensions, FrameRate,
    media::{GifWriter, Mp4Writer, VideoOptions},
    preview::{PreviewLimits, PreviewReader},
};
use std::{
    fs::OpenOptions,
    io::{Cursor, Write},
    sync::atomic::AtomicBool,
};

fn color(size: Dimensions, index: u32) -> Vec<u8> {
    [20 + index as u8 * 20, 60, 140, 255].repeat((size.width * size.height) as usize)
}

#[test]
fn gif_native_preview_has_exact_delays_backward_seek_and_change_detection() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("review.gif");
    let size = Dimensions {
        width: 16,
        height: 16,
    };
    let mut writer = GifWriter::new(
        Vec::new(),
        size,
        FrameRate {
            numerator: 10,
            denominator: 1,
        },
        3,
        100,
    )
    .unwrap();
    for index in 0..3 {
        writer.push_frame(index, &color(size, index)).unwrap();
    }
    std::fs::write(&path, writer.finish().unwrap().0).unwrap();
    let mut reader = PreviewReader::open(&path, PreviewLimits::default()).unwrap();
    assert_eq!(reader.info().frame_count, 3);
    assert!((reader.info().duration_seconds - 0.3).abs() < 1e-12);
    assert!(!reader.info().has_audio);
    for index in [0, 2, 1, 0, 2] {
        let frame = reader.frame_at((f64::from(index) + 0.25) / 10.0).unwrap();
        assert_eq!(frame.frame_index, index);
        assert_eq!(frame.rgba, color(size, index));
        assert!((frame.timestamp_seconds - f64::from(index) / 10.0).abs() < 1e-12);
        assert_eq!(frame.duration_seconds, 0.1);
    }
    assert!(reader.frame_at(f64::NAN).is_err());
    assert!(reader.frame_at(-1.0).is_err());
    assert!(
        reader
            .frame_at_with_cancel(0.0, &AtomicBool::new(true))
            .is_err()
    );
    OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(&[0])
        .unwrap();
    assert!(reader.frame_at(0.0).unwrap_err().contains("changed"));
}

#[test]
fn mp4_native_preview_seeks_idr_and_recovers_exact_cropped_geometry_and_color() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("review.mp4");
    let size = Dimensions {
        width: 34,
        height: 18,
    };
    let mut writer = Mp4Writer::new(
        Cursor::new(Vec::new()),
        size,
        FrameRate {
            numerator: 60,
            denominator: 1,
        },
        10,
        VideoOptions {
            qp: 8,
            keyframe_interval: 3,
            ..Default::default()
        },
        None,
    )
    .unwrap();
    for index in 0..10 {
        writer.push_frame(index, &color(size, index)).unwrap();
    }
    std::fs::write(&path, writer.finish().unwrap().0.into_inner()).unwrap();
    let mut reader = PreviewReader::open(
        &path,
        PreviewLimits {
            max_width: 17,
            max_height: 17,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!((reader.info().width, reader.info().height), (34, 18));
    assert_eq!(reader.info().frame_count, 10);
    assert!((reader.info().duration_seconds - 1.0 / 6.0).abs() < 1e-12);
    for index in [0, 7, 2, 9, 6, 0, 1] {
        let frame = reader.frame_at((f64::from(index) + 0.25) / 60.0).unwrap();
        assert_eq!(frame.frame_index, index);
        assert_eq!((frame.width, frame.height), (17, 9));
        assert!((frame.timestamp_seconds - f64::from(index) / 60.0).abs() < 1e-12);
        let expected = color(
            Dimensions {
                width: 17,
                height: 9,
            },
            index,
        );
        let error = frame
            .rgba
            .iter()
            .zip(expected)
            .map(|(&a, b)| u64::from(a.abs_diff(b)))
            .sum::<u64>();
        assert!(
            (error as f64) / (frame.rgba.len() as f64) < 5.0,
            "native color conversion or seek mismatch at frame{index}"
        );
    }
    assert_eq!(reader.frame_at(50.0).unwrap().frame_index, 9);
    assert!(
        PreviewReader::open(
            &path,
            PreviewLimits {
                max_source_pixels: 100,
                ..Default::default()
            }
        )
        .is_err()
    );
    assert!(
        PreviewReader::open(
            &path,
            PreviewLimits {
                max_frames: 4,
                ..Default::default()
            }
        )
        .is_err()
    );
    assert!(
        PreviewReader::open(
            &path,
            PreviewLimits {
                max_packet_bytes: 1,
                ..Default::default()
            }
        )
        .is_err()
    );
}
