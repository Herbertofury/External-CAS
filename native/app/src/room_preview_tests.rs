//! Offscreen verification for the pinned room material audit.

use super::{Camera, Viewport};
use eframe::egui_wgpu::{
    RenderState, RendererOptions, WgpuConfiguration, WgpuSetup, WgpuSetupExisting,
};
use serde::Deserialize;
use std::{
    future::Future,
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool, mpsc},
    task::{Context, Poll, Wake, Waker},
    time::{Duration, Instant},
};

#[derive(Deserialize)]
struct Proof {
    editor_camera_report_sha256: String,
    source_planes: Vec<PlanePin>,
    proof_samples: Vec<Sample>,
}

#[derive(Deserialize)]
struct PlanePin {
    texture_instance: String,
    payload_sha256: String,
}

#[derive(Deserialize)]
struct Sample {
    pixel: [u32; 2],
    recorded_editor_rgb: [u8; 3],
    recorded_game_rgb: [u8; 3],
}

fn wait<T>(future: impl Future<Output = T>) -> T {
    struct Park(std::thread::Thread);
    impl Wake for Park {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let mut future = std::pin::pin!(future);
    let waker = Waker::from(Arc::new(Park(std::thread::current())));
    let mut context = Context::from_waker(&waker);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Poll::Ready(result) = future.as_mut().poll(&mut context) {
            return result;
        }
        assert!(
            Instant::now() < deadline,
            "Headless room render waited too long."
        );
        std::thread::park_timeout(Duration::from_millis(20));
    }
}

fn rgb_error(a: &[u8], b: &[u8]) -> u32 {
    a.iter()
        .zip(b)
        .map(|(left, right)| u32::from(left.abs_diff(*right)))
        .sum()
}

#[test]
#[ignore = "uses explicit installed room and pinned matched-frame evidence, with no window"]
fn room_material_defer_unqualified_alpha_reduces_floor_rgb_error() {
    let root = PathBuf::from(std::env::var_os("EXTERNAL_CAS_SHADOW_ROOM_ROOT").unwrap());
    let audit = std::env::var_os("EXTERNAL_CAS_ROOM_BAND_AUDIT").unwrap();
    let report = std::env::var_os("EXTERNAL_CAS_ROOM_BAND_REPORT").unwrap();
    let samples: Proof = serde_json::from_slice(&std::fs::read(audit).unwrap()).unwrap();
    let report_bytes = std::fs::read(report).unwrap();
    assert_eq!(
        external_cas_tray::sha256(&report_bytes),
        samples.editor_camera_report_sha256
    );
    let report: serde_json::Value = serde_json::from_slice(&report_bytes).unwrap();
    let scene = external_cas_room::load(
        &external_cas_room::RoomRequest::installed_base(root),
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    assert_eq!(
        scene.meshes.len(),
        3,
        "This case uses the pinned three-mesh installed room."
    );
    assert_eq!(scene.textures.len(), 3);
    for source in &samples.source_planes {
        let instance = u64::from_str_radix(&source.texture_instance, 16).unwrap();
        assert!(scene.textures.iter().any(|texture| {
            let pin = &texture.source.pin;
            pin.key.instance_id == instance && pin.payload_sha256 == source.payload_sha256
        }));
    }
    let (parts, notes) = crate::room_view::project_room(&scene, &AtomicBool::new(false)).unwrap();
    assert_eq!(parts.len(), 1);
    assert_eq!(
        notes
            .iter()
            .filter(|note| note.contains("Source PhongAlpha room plane retained"))
            .count(),
        2
    );

    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::DX12,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapter = wait(instance.request_adapter(&wgpu::RequestAdapterOptions {
        force_fallback_adapter: true,
        ..Default::default()
    }))
    .unwrap();
    let (device, queue) = wait(adapter.request_device(&Default::default())).unwrap();
    let config = WgpuConfiguration {
        wgpu_setup: WgpuSetup::Existing(WgpuSetupExisting {
            instance: instance.clone(),
            adapter,
            device: device.clone(),
            queue: queue.clone(),
        }),
        ..Default::default()
    };
    let state = wait(RenderState::create(
        &config,
        &instance,
        None,
        RendererOptions::default(),
    ))
    .unwrap();
    let mut viewport = Viewport::new(state);
    let camera = &report["camera"];
    let source_camera = &report["source_cas_camera"];
    let scalar = |value: &serde_json::Value| value.as_f64().unwrap() as f32;
    viewport.camera =
        Camera::from_source_profile(external_cas_scene::cas_camera::SourceCasCameraProfile {
            target: std::array::from_fn(|i| scalar(&camera["target"][i])),
            fov_degrees: scalar(&source_camera["fov_degrees"]),
            distance: scalar(&camera["distance"]),
            orbital_rotation_degrees: scalar(&camera["yaw"]).to_degrees(),
            pitch_degrees: scalar(&camera["pitch"]).to_degrees(),
        })
        .unwrap();
    viewport.framing_offset = scalar(&report["framing_offset"]);
    viewport.set_room(parts).unwrap();
    let size = [
        report["capture"]["width"].as_u64().unwrap() as u32,
        report["capture"]["height"].as_u64().unwrap() as u32,
    ];
    viewport.render(size).unwrap();

    const ROW: u64 = 256;
    let target = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Pinned room sample readback"),
        size: ROW * samples.proof_samples.len() as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    for (i, sample) in samples.proof_samples.iter().enumerate() {
        let [x, y] = sample.pixel;
        assert!(x < size[0] && y < size[1]);
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: viewport.color.texture(),
                mip_level: 0,
                origin: wgpu::Origin3d { x, y, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &target,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: ROW * i as u64,
                    bytes_per_row: Some(ROW as u32),
                    rows_per_image: None,
                },
            },
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
    }
    let submitted = queue.submit([encoder.finish()]);
    let (send, receive) = mpsc::sync_channel(1);
    target
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            let _ = send.send(result);
        });
    device
        .poll(wgpu::PollType::Wait {
            submission_index: Some(submitted),
            timeout: Some(Duration::from_secs(10)),
        })
        .unwrap();
    receive
        .recv_timeout(Duration::from_secs(10))
        .unwrap()
        .unwrap();
    let bytes = target.slice(..).get_mapped_range().unwrap();
    let mut before = 0;
    let mut after = 0;
    for (i, sample) in samples.proof_samples.iter().enumerate() {
        let rgb = &bytes[i * ROW as usize..][..3];
        before += rgb_error(&sample.recorded_editor_rgb, &sample.recorded_game_rgb);
        after += rgb_error(rgb, &sample.recorded_game_rgb);
        println!(
            "{:?}: editor {:?} -> {rgb:?}, game {:?}",
            sample.pixel, sample.recorded_editor_rgb, sample.recorded_game_rgb
        );
    }
    println!("Pinned room sample RGB absolute error: {before} -> {after}");
    assert!(after < before);
}
