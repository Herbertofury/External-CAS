// SPDX-License-Identifier: GPL-3.0-or-later
//! Own-source offscreen GPU qualification; no installed game files.
use external_cas_assets::ResourceKey;
use external_cas_fidelity::installed::SourcePin;
use external_cas_source_ui::*;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::Cursor,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};
struct Host {
    fail: bool,
    hidden: bool,
}
impl UiHost for Host {
    fn call(&self, r: &HostRequest) -> HostReply {
        if r.name == "Own.ThrowAfterAttach" {
            HostReply::Value(HostValue::Bool(self.fail))
        } else if r.name == "Own.HiddenParent" {
            HostReply::Value(HostValue::Bool(self.hidden))
        } else {
            HostReply::Unavailable("own fixture has no other services".into())
        }
    }
}
struct Image(Arc<[u8]>);
impl StaticImageResolver for Image {
    fn resolve(&self, instance: u64, _: &AtomicBool) -> Result<ResolvedStaticImage, String> {
        if instance != 7 {
            return Err("own fixture only".into());
        }
        Ok(ResolvedStaticImage {
            encoded_png: self.0.clone(),
            pins: vec![SourcePin {
                provider_path: "own-generated-png".into(),
                key: ResourceKey::new(0xb2d882, 0, 7),
                ordinal: 0,
                index_sha256: format!("{:x}", Sha256::digest(b"own source index")),
                payload_sha256: format!("{:x}", Sha256::digest(&self.0)),
            }],
        })
    }
}
fn main() -> Result<(), String> {
    tracing_subscriber::fmt()
        .with_env_filter("warn")
        .with_writer(std::io::stderr)
        .init();
    let raw =
        include_bytes!("../tests/fixtures/bitmap_lifecycle/BitmapNativeReadyCombined.swf").to_vec();
    let mut encoded = Cursor::new(Vec::new());
    image::RgbaImage::from_raw(
        2,
        2,
        vec![
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
        ],
    )
    .ok_or("own image extent")?
    .write_to(&mut encoded, image::ImageFormat::Png)
    .map_err(|e| e.to_string())?;
    let png = Arc::<[u8]>::from(encoded.into_inner());
    let instance = ruffle_render_wgpu::backend::create_wgpu_instance(
        wgpu::Backends::DX12,
        wgpu::BackendOptions::default(),
        None,
    );
    let (adapter, device, queue) =
        futures::executor::block_on(ruffle_render_wgpu::backend::request_adapter_and_device(
            wgpu::Backends::DX12,
            &instance,
            None,
            wgpu::PowerPreference::HighPerformance,
        ))
        .map_err(|e| e.to_string())?;
    let info = adapter.get_info();
    let gpu = SharedGpu {
        instance,
        adapter,
        device: device.clone(),
        queue: queue.clone(),
        target_format: wgpu::TextureFormat::Rgba8Unorm,
    };
    let mut cases = Vec::new();
    for (detach, fail, hidden) in [
        (false, false, false),
        (true, false, false),
        (true, true, false),
        (true, false, true),
    ] {
        let bundle = PreparedUiBundle {
            root: "root.swf".into(),
            resources: BTreeMap::from([("root.swf".into(), PreparedResource::new(raw.clone()))]),
            source_pins: Vec::new(),
            device_fonts: Vec::new(),
            preparation: Vec::new(),
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let mut runtime = SourceUiRuntime::new_with_static_images(
            gpu.clone(),
            bundle,
            Arc::new(Host { fail, hidden }),
            [200, 100],
            1.,
            Some(Arc::new(Image(png.clone()))),
            cancel,
        )?;
        runtime.configure_player(|p| {
            p.set_source_gfx_loader_content_detach(detach);
            Ok(())
        })?;
        let mut events = Vec::new();
        for _ in 0..120 {
            runtime.tick(Duration::from_secs_f64(1. / 30.));
            events.extend(runtime.drain_events());
            std::thread::sleep(Duration::from_millis(2));
        }
        let decoded=events.iter().any(|e|matches!(e,RuntimeEvent::ImageDecodedAndUploaded{dimensions:[2,2],source_handlers_clean,..}if *source_handlers_clean == (detach&&!fail)));
        let finished = events
            .iter()
            .any(|e| matches!(e, RuntimeEvent::ImageCompletion { result: Ok(()), .. }));
        let traced=events.iter().any(|e|matches!(e,RuntimeEvent::Trace(s)if s=="own-source-finish true true img://0x7?rid=1"));
        let contract=events.iter().any(|e|matches!(e,RuntimeEvent::Trace(s)if s=="own-gfx-loader-contract 2069,2069,2069,2069,2069,2069,2069 true"));
        assert_eq!(contract, detach, "{events:?}");
        assert!(decoded, "{events:?}");
        assert_eq!(finished, detach && !fail, "{events:?}");
        assert_eq!(traced, detach && !fail, "{events:?}");
        let unhidden = events
            .iter()
            .any(|e| matches!(e,RuntimeEvent::Trace(s)if s=="own-source-parent-unhidden true"));
        assert_eq!(unhidden, detach && !fail, "{events:?}");
        assert_eq!(
            runtime.status().vm_errors,
            if !detach || fail { 1 } else { 0 },
            "{events:?}"
        );
        let frame = runtime.render()?;
        let row = (200u32 * 4).div_ceil(256) * 256;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("own bitmap readiness fixture readback"),
            size: u64::from(row) * 100,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            frame.texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: None,
                },
            },
            wgpu::Extent3d {
                width: 200,
                height: 100,
                depth_or_array_layers: 1,
            },
        );
        queue.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| e.to_string())?;
        rx.recv()
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        let mapped = buffer
            .slice(..)
            .get_mapped_range()
            .map_err(|e| e.to_string())?;
        let mut pixels = Vec::new();
        for (y, x) in [(7usize, 3usize), (7, 4), (8, 3), (8, 4)] {
            let at = y * row as usize + x * 4;
            pixels.push(mapped[at..at + 4].to_vec());
        }
        if detach {
            assert_eq!(
                pixels,
                vec![
                    vec![255, 0, 0, 255],
                    vec![0, 255, 0, 255],
                    vec![0, 0, 255, 255],
                    vec![255, 255, 255, 255]
                ]
            );
        } else {
            assert_eq!(pixels, vec![vec![0, 0, 0, 0]; 4]);
        }
        cases.push(serde_json::json!({"source_detach_enabled":detach,"source_handler_throws":fail,"source_parent_initially_hidden":hidden,"render_calls_before_source_finish":0,"source_callback_made_parent_visible":unhidden,"decoded_uploaded_event":decoded,"original_finish_completed":finished,"actual_source_finish_trace":traced,"strict_unknown_child_and_return_contract":contract,"vm_errors":runtime.status().vm_errors,"gpu_pixels":pixels,"events":format!("{events:?}")}));
    }
    println!("{}",serde_json::to_string_pretty(&serde_json::json!({"own_source_only":true,"gpu":info.name,"backend":format!("{:?}",info.backend),"cases":cases,"game_assets_used":false})).map_err(|e|e.to_string())?);
    Ok(())
}
