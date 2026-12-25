//! Windowless Creator Studio rendering through the application's actual Sim
//! preparation, skin binding and viewport. All source fidelity limitations are
//! retained in the receipt; creating pixels does not qualify those limitations.
use crate::{character_view, library::SourcePin, viewport};
use external_cas_animation::{BindPose, Clip, Rig, SampleOptions};
use external_cas_tray::ProjectDraft;
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Debug)]
pub struct SourceOptions {
    pub game_root: PathBuf,
    pub roots: Vec<PathBuf>,
    pub diagnostic_packages: Vec<PathBuf>,
}

#[derive(Clone, Copy, Debug)]
pub struct RenderSample {
    pub yaw_radians: f32,
    /// Exact timeline time. Rendering speed never advances the pose.
    pub time_seconds: f64,
    /// 0 = complete body; 1 = upper-body portrait. Intermediate values give a
    /// continuous full-body-to-portrait camera move.
    pub portrait_amount: f32,
    pub animate: bool,
}
impl Default for RenderSample {
    fn default() -> Self {
        Self {
            yaw_radians: 0.,
            time_seconds: 0.,
            portrait_amount: 0.,
            animate: false,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Bounds {
    minimum: [f32; 3],
    maximum: [f32; 3],
}
impl Bounds {
    fn empty() -> Self {
        Self {
            minimum: [f32::INFINITY; 3],
            maximum: [f32::NEG_INFINITY; 3],
        }
    }
    fn add(&mut self, point: [f32; 3]) {
        for axis in 0..3 {
            self.minimum[axis] = self.minimum[axis].min(point[axis]);
            self.maximum[axis] = self.maximum[axis].max(point[axis]);
        }
    }
    fn corners(self) -> impl Iterator<Item = [f32; 3]> {
        (0..8).map(move |i| {
            std::array::from_fn(|axis| {
                if i & (1 << axis) == 0 {
                    self.minimum[axis]
                } else {
                    self.maximum[axis]
                }
            })
        })
    }
    fn valid(self) -> bool {
        (0..3).all(|axis| {
            self.minimum[axis].is_finite()
                && self.maximum[axis].is_finite()
                && self.minimum[axis] <= self.maximum[axis]
        })
    }
}

pub struct HeadlessRenderer {
    viewport: viewport::Viewport,
    preparer: character_view::CharacterPreparer,
    rig: Option<Rig>,
    bind: Option<BindPose>,
    idle: Option<Clip>,
    bounds: Option<Bounds>,
    source_pins: Vec<SourcePin>,
    last_pose: Option<(u64, bool)>,
    animation_error: Option<String>,
    fixture: bool,
}

impl HeadlessRenderer {
    pub fn new() -> Result<Self, String> {
        let state = pollster::block_on(async {
            let mut config = eframe::egui_wgpu::WgpuConfiguration::default();
            if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut config.wgpu_setup {
                setup.device_descriptor = std::sync::Arc::new(|adapter| {
                    // egui's GL defaults deliberately request no storage
                    // buffers. Native skinning needs one vertex-stage palette.
                    // Request that capability explicitly or return the driver's
                    // normal capability error, rather than panicking later.
                    let available = adapter.limits();
                    wgpu::DeviceDescriptor {
                        label: Some("Creator Studio offscreen native device"),
                        required_limits: wgpu::Limits {
                            max_storage_buffers_per_shader_stage: 1,
                            max_storage_buffer_binding_size: 256 * 64,
                            max_texture_dimension_2d: available.max_texture_dimension_2d,
                            max_buffer_size: available.max_buffer_size,
                            ..wgpu::Limits::downlevel_defaults()
                        },
                        ..Default::default()
                    }
                });
            }
            let instance = config.wgpu_setup.new_instance().await;
            eframe::egui_wgpu::RenderState::create(
                &config,
                &instance,
                None,
                eframe::egui_wgpu::RendererOptions::default(),
            )
            .await
        })
        .map_err(|e| format!("Could not initialize a windowless capture GPU: {e}"))?;
        if !state
            .adapter
            .get_downlevel_capabilities()
            .flags
            .contains(wgpu::DownlevelFlags::VERTEX_STORAGE)
        {
            return Err(
                "This capture adapter cannot read the native skin palette from vertex shaders"
                    .into(),
            );
        }
        Ok(Self {
            viewport: viewport::Viewport::new_offscreen(state),
            preparer: Default::default(),
            rig: None,
            bind: None,
            idle: None,
            bounds: None,
            source_pins: Vec::new(),
            last_pose: None,
            animation_error: None,
            fixture: false,
        })
    }

    pub fn adapter_info(&self) -> wgpu::AdapterInfo {
        self.viewport.adapter_info()
    }

    /// The expected pins are from a prior private capture receipt when resuming.
    /// They are checked before any output is prepared. Both the source scope and
    /// selected resources are revalidated by the shared native preparer.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_look(
        &mut self,
        draft: &ProjectDraft,
        sim_id: u64,
        form: Option<usize>,
        outfit_index: usize,
        sources: &SourceOptions,
        expected_pins: Option<Vec<SourcePin>>,
        cancel: &AtomicBool,
        mut progress: impl FnMut(String),
    ) -> Result<serde_json::Value, String> {
        canceled(cancel)?;
        // Clear readiness first: failure must never export the previous Sim.
        self.bounds = None;
        self.rig = None;
        self.bind = None;
        self.idle = None;
        self.last_pose = None;
        self.animation_error = None;
        self.fixture = false;
        self.source_pins.clear();
        let sims = draft.appearance().map_err(|e| e.to_string())?;
        if sims.iter().filter(|sim| sim.sim_id == sim_id).count() != 1 {
            return Err("Capture requires exactly one matching native Sim identity".into());
        }
        let native = sims
            .into_iter()
            .find(|sim| sim.sim_id == sim_id)
            .ok_or("Selected Sim disappeared from its freshly parsed draft")?;
        // Verify stored form/outfit identities through the read-only planner,
        // rather than assuming an array index from a stale UI is still valid.
        let plan = external_cas_tray::plan_creator_captures(&native).map_err(|e| e.to_string())?;
        if !plan
            .looks
            .iter()
            .any(|look| look.occult_form_index == form && look.outfit_index == outfit_index)
        {
            return Err("Selected form/outfit is absent from the current capture plan".into());
        }
        let request = character_view::Request {
            identity: character_view::Identity {
                sim_id,
                native_sha256: native.base.native.sha256.clone(),
                revision: draft.revision(),
                form,
                outfit_index: Some(outfit_index),
                game_root: sources.game_root.clone(),
                roots: sources.roots.clone(),
                diagnostic_packages: sources.diagnostic_packages.clone(),
                preview_color: None,
            },
            native,
            expected_pins: expected_pins.clone(),
        };
        let prepared = self.preparer.prepare(request, cancel, &mut progress)?;
        if let Some(expected) = expected_pins {
            let pin_set = |pins: &[SourcePin]| {
                pins.iter()
                    .map(|pin| {
                        (
                            pin.key.clone(),
                            pin.provider_path.clone(),
                            pin.ordinal,
                            pin.index_sha256.clone(),
                            pin.payload_sha256.clone(),
                        )
                    })
                    .collect::<BTreeSet<_>>()
            };
            if pin_set(&expected) != pin_set(&prepared.receipt.source_pins) {
                return Err("The resolved source set changed since this look was captured; preserve this run and start a fresh capture after reviewing missing/new content".into());
            }
        }
        let bind = prepared.rig.bind_pose().map_err(|e| e.to_string())?;
        let vertices = skin_vertices(&prepared.geometries, &prepared.rig)?;
        let mut bounds = Bounds::empty();
        for vertex in vertices.iter().flatten() {
            bounds.add(vertex.position);
        }
        if !bounds.valid() {
            return Err("Native geometry has no finite capture bounds".into());
        }
        let mut animation_notes = Vec::new();
        if let Some(clip) = &prepared.idle {
            progress("Measuring the complete source idle envelope for stable framing…".into());
            match animation_envelope(&vertices, &prepared.rig, &bind, clip, cancel) {
                Ok((envelope, notes)) => {
                    bounds.add(envelope.minimum);
                    bounds.add(envelope.maximum);
                    animation_notes = notes;
                }
                Err(error) => {
                    canceled(cancel)?;
                    self.animation_error = Some(error);
                }
            }
        }
        canceled(cancel)?;
        self.viewport.set_parts(prepared.parts)?;
        self.viewport.set_skin_vertices(&vertices)?;
        self.viewport.framing_offset = 0.;
        self.viewport.model_yaw = 0.;
        self.viewport.clear_installed_lighting();
        self.source_pins = prepared.receipt.source_pins.clone();
        let adapter = self.viewport.adapter_info();
        let mut receipt = serde_json::to_value(&prepared.receipt).map_err(|e| e.to_string())?;
        receipt["renderer"] = serde_json::json!({
            "mode": "windowless native viewport",
            "gpu": adapter.name,
            "backend": format!("{:?}", adapter.backend),
            "color": "sRGB RGBA8; straight-alpha export",
            "background": "native viewport backdrop; source room capture is not qualified",
            "camera": "stable source-geometry and sampled-idle envelope; upper-body portrait",
            "animation": "original CLIP bone sampling; existing event/IK/interpolation limitations retained",
            "animation_notes": animation_notes,
            "animation_error": self.animation_error,
            "bounds": {"minimum": bounds.minimum, "maximum": bounds.maximum},
            "native_qualified": false,
            "synthetic": false,
        });
        self.bounds = Some(bounds);
        self.bind = Some(bind);
        self.rig = Some(prepared.rig);
        self.idle = prepared.idle;
        Ok(receipt)
    }

    pub fn verify_sources(&self, cancel: &AtomicBool) -> Result<(), String> {
        canceled(cancel)?;
        if self.bounds.is_none() {
            return Err("No native look is prepared".into());
        }
        crate::library::verify_source_pins(&self.source_pins, cancel)
    }

    pub fn render(
        &mut self,
        sample: RenderSample,
        size: [u32; 2],
        transparent: bool,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>, String> {
        canceled(cancel)?;
        validate_sample(sample, size)?;
        let bounds = self
            .bounds
            .ok_or("Prepare an identified native look before rendering")?;
        if !self.fixture {
            let pose_key = (sample.time_seconds.to_bits(), sample.animate);
            if self.last_pose != Some(pose_key) {
                let (rig, bind) = self
                    .rig
                    .as_ref()
                    .zip(self.bind.as_ref())
                    .ok_or("Native skin binding is unavailable")?;
                if sample.animate {
                    if let Some(error) = &self.animation_error {
                        return Err(format!("Native idle cannot be sampled: {error}"));
                    }
                    let clip = self.idle.as_ref().ok_or("No supported original idle was resolved; select still posing explicitly or resolve its reported source errors")?;
                    let pose = clip
                        .sample_with_bind(
                            rig,
                            bind,
                            clip_tick(clip, sample.time_seconds)?,
                            sample_options(),
                        )
                        .map_err(|e| e.to_string())?;
                    self.viewport.set_palette(&pose.palette)?;
                } else if let Some(clip) = &self.idle {
                    // Hold the actual original idle at its first pose. Never
                    // substitute real-time advancement for a standing capture.
                    let pose = clip
                        .sample_with_bind(rig, bind, 0., sample_options())
                        .map_err(|e| format!("Original standing pose cannot be sampled: {e}"))?;
                    self.viewport.set_palette(&pose.palette)?;
                } else {
                    return Err("No supported original standing pose was resolved; a bind-pose substitute was not exported".into());
                }
                self.last_pose = Some(pose_key);
            }
        }
        self.viewport.camera = camera(bounds, sample, size)?;
        self.viewport.capture_rgba(size, transparent, cancel)
    }

    /// Source-independent GPU diagnostic. The fixture is an original cuboid,
    /// not a Sim, and cannot be confused with a real appearance receipt.
    pub fn render_fixture(
        &mut self,
        size: [u32; 2],
        sample: RenderSample,
        transparent: bool,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>, String> {
        canceled(cancel)?;
        if !self.fixture {
            let corners = [
                [-0.4, 0., -0.25],
                [0.4, 0., -0.25],
                [0.4, 1.8, -0.25],
                [-0.4, 1.8, -0.25],
                [-0.4, 0., 0.25],
                [0.4, 0., 0.25],
                [0.4, 1.8, 0.25],
                [-0.4, 1.8, 0.25],
            ];
            self.viewport.set_parts(vec![viewport::MeshPart {
                vertices: corners
                    .into_iter()
                    .map(|position| viewport::Vertex {
                        position,
                        normal: [0., 0., 1.],
                        uv: [0., 0.],
                        joints: [0; 4],
                        weights: [1., 0., 0., 0.],
                    })
                    .collect(),
                indices: vec![
                    0, 2, 1, 0, 3, 2, 4, 5, 6, 4, 6, 7, 0, 1, 5, 0, 5, 4, 2, 3, 7, 2, 7, 6, 1, 2,
                    6, 1, 6, 5, 3, 0, 4, 3, 4, 7,
                ],
                rgba: vec![210, 108, 55, 255].into(),
                texture_size: [1, 1],
            }])?;
            self.bounds = Some(Bounds {
                minimum: [-0.4, 0., -0.25],
                maximum: [0.4, 1.8, 0.25],
            });
            self.rig = None;
            self.bind = None;
            self.idle = None;
            self.source_pins.clear();
            self.viewport.clear_installed_lighting();
            self.viewport.model_yaw = 0.;
            self.viewport.framing_offset = 0.;
            self.fixture = true;
        }
        self.render(sample, size, transparent, cancel)
    }
}

fn canceled(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Creator capture canceled".into())
    } else {
        Ok(())
    }
}

fn validate_sample(sample: RenderSample, size: [u32; 2]) -> Result<(), String> {
    if !sample.yaw_radians.is_finite()
        || !sample.time_seconds.is_finite()
        || sample.time_seconds < 0.
        || !sample.portrait_amount.is_finite()
        || !(0. ..=1.).contains(&sample.portrait_amount)
        || size.contains(&0)
    {
        return Err("Camera sample, exact time and dimensions must be finite and in range".into());
    }
    Ok(())
}

fn camera(
    bounds: Bounds,
    sample: RenderSample,
    size: [u32; 2],
) -> Result<viewport::Camera, String> {
    validate_sample(sample, size)?;
    if !bounds.valid() {
        return Err("Capture bounds are nonfinite".into());
    }
    let center: [f32; 3] = std::array::from_fn(|i| (bounds.minimum[i] + bounds.maximum[i]) * 0.5);
    let half: [f32; 3] =
        std::array::from_fn(|i| (bounds.maximum[i] - bounds.minimum[i]).max(0.001) * 0.5);
    let radius = half[0].hypot(half[2]);
    let portrait = sample.portrait_amount;
    let half_height = half[1] * (1. - 0.62 * portrait);
    let fov_degrees = 32f32;
    let vertical_tan = (fov_degrees.to_radians() / 2.).tan();
    let horizontal_tan = vertical_tan * size[0] as f32 / size[1] as f32;
    let distance = (half_height / vertical_tan).max(radius / horizontal_tan) * 1.12 + radius;
    if !distance.is_finite() {
        return Err("Capture framing exceeds finite camera range".into());
    }
    Ok(viewport::Camera {
        yaw: sample.yaw_radians,
        pitch: 0.,
        distance,
        target: [center[0], center[1] + half[1] * 0.62 * portrait, center[2]],
        fov_degrees,
        source_cas: false,
    })
}

fn sample_options() -> SampleOptions {
    SampleOptions {
        ancillary_policy: external_cas_animation::AncillaryPolicy::PreserveAndIgnore,
        unsupported_channels:
            external_cas_animation::UnsupportedChannelPolicy::PreserveAndSkipNonBoneTracks,
        ..Default::default()
    }
}

fn clip_tick(clip: &Clip, seconds: f64) -> Result<f32, String> {
    let step = f64::from(
        clip.codec
            .as_ref()
            .ok_or("Original CLIP codec is unavailable")?
            .tick_length,
    );
    let end = f64::from(
        clip.max_tick()
            .ok_or("Original CLIP has no sampled frames")?,
    );
    if !step.is_finite() || step <= 0. {
        return Err("Original CLIP tick duration is invalid".into());
    }
    if end == 0. {
        return Ok(0.);
    }
    // Use the source duration for looping, excluding a duplicated end pose.
    let duration = step * end;
    Ok((seconds.rem_euclid(duration) / step) as f32)
}

fn skin_vertices(
    geometries: &[external_cas_assets::Geometry],
    rig: &Rig,
) -> Result<Vec<Vec<viewport::Vertex>>, String> {
    if rig.bones.is_empty() || rig.bones.len() > 256 {
        return Err("Native rig exceeds the qualified 1..=256 bone palette".into());
    }
    geometries
        .iter()
        .map(|geometry| {
            if let Some(error) = &geometry.palette_error {
                return Err(error.clone());
            }
            geometry
                .vertices
                .iter()
                .map(|vertex| {
                    if !vertex.has_skin {
                        return Err("Geometry has no complete original skin binding".into());
                    }
                    let mut joints = [0u16; 4];
                    for i in 0..4 {
                        if vertex.raw_weights[i] == 0 {
                            continue;
                        }
                        let hash = *geometry
                            .bone_palette
                            .get(vertex.joints[i] as usize)
                            .ok_or("Vertex joint is outside its original source palette")?;
                        joints[i] = u16::try_from(rig.bone_index(hash).map_err(|e| e.to_string())?)
                            .map_err(|e| e.to_string())?;
                    }
                    Ok(viewport::Vertex {
                        position: vertex.position,
                        normal: vertex.normal,
                        uv: vertex.uv,
                        joints,
                        weights: vertex.weights,
                    })
                })
                .collect()
        })
        .collect()
}

/// Bound the exact existing step-sampled animation without walking every
/// vertex on every frame. Positive normalized skin weights are convex: each
/// skinned vertex lies inside the union of its bone-transformed source bounds.
/// Visit every stored keyframe time; no sampled-frame cap or guessed body size.
fn animation_envelope(
    vertices: &[Vec<viewport::Vertex>],
    rig: &Rig,
    bind: &BindPose,
    clip: &Clip,
    cancel: &AtomicBool,
) -> Result<(Bounds, Vec<String>), String> {
    let mut bone_bounds = vec![Bounds::empty(); rig.bones.len()];
    for vertex in vertices.iter().flatten() {
        for i in 0..4 {
            if vertex.weights[i] > 0. {
                bone_bounds[vertex.joints[i] as usize].add(vertex.position);
            }
        }
    }
    let codec = clip
        .codec
        .as_ref()
        .ok_or("Original CLIP codec is unavailable")?;
    let ticks = std::iter::once(0)
        .chain(
            codec
                .channels
                .iter()
                .flat_map(|c| c.frames.iter().map(|f| f.tick)),
        )
        .collect::<BTreeSet<_>>();
    let mut result = Bounds::empty();
    let mut notes = BTreeSet::new();
    for tick in ticks {
        canceled(cancel)?;
        let pose = clip
            .sample_with_bind(rig, bind, tick as f32, sample_options())
            .map_err(|e| e.to_string())?;
        for note in pose.limitations {
            notes.insert(note.to_owned());
        }
        if pose.ignored_events > 0 {
            notes.insert(format!(
                "{} source events retained but not executed",
                pose.ignored_events
            ));
        }
        if pose.ignored_ik_slots > 0 {
            notes.insert(format!(
                "{} source IK slots retained but not solved",
                pose.ignored_ik_slots
            ));
        }
        if !pose.skipped_channels.is_empty() {
            notes.insert(format!(
                "{} unsupported nonbone tracks retained but not sampled",
                pose.skipped_channels.len()
            ));
        }
        for (bounds, matrix) in bone_bounds.iter().zip(&pose.palette) {
            if !bounds.valid() {
                continue;
            }
            for point in bounds.corners() {
                result.add(std::array::from_fn(|axis| {
                    matrix[axis] * point[0]
                        + matrix[4 + axis] * point[1]
                        + matrix[8 + axis] * point[2]
                        + matrix[12 + axis]
                }));
            }
        }
    }
    if !result.valid() {
        return Err("Original idle has no finite skinned capture envelope".into());
    }
    Ok((result, notes.into_iter().collect()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn full_body_framing_accounts_for_narrow_output_and_depth() {
        let bounds = Bounds {
            minimum: [-1., 0., -0.5],
            maximum: [1., 2., 0.5],
        };
        let square = camera(bounds, RenderSample::default(), [1024, 1024]).unwrap();
        let narrow = camera(bounds, RenderSample::default(), [400, 2000]).unwrap();
        assert!(narrow.distance > square.distance * 3.);
        assert_eq!(square.target, [0., 1., 0.]);
        let portrait = camera(
            bounds,
            RenderSample {
                portrait_amount: 1.,
                ..Default::default()
            },
            [1600, 900],
        )
        .unwrap();
        assert!(portrait.target[1] > square.target[1]);
        assert!(
            camera(
                bounds,
                RenderSample {
                    portrait_amount: f32::NAN,
                    ..Default::default()
                },
                [100, 100]
            )
            .is_err()
        );
        assert!(camera(bounds, RenderSample::default(), [0, 100]).is_err());
    }

    #[test]
    fn source_envelope_corners_stay_in_frame_through_a_full_orbit() {
        let bounds = Bounds {
            minimum: [-1.8, 0., -1.2],
            maximum: [1.8, 2.6, 1.2],
        };
        for size in [[1600, 900], [900, 1600], [400, 1600]] {
            for step in 0..32 {
                let camera = camera(
                    bounds,
                    RenderSample {
                        yaw_radians: std::f32::consts::TAU * step as f32 / 32.,
                        ..Default::default()
                    },
                    size,
                )
                .unwrap();
                let matrix = camera.matrix(size[0] as f32 / size[1] as f32).unwrap();
                for point in bounds.corners() {
                    let p = [point[0], point[1], point[2], 1.];
                    let clip: [f32; 4] = std::array::from_fn(|row| {
                        (0..4).map(|column| matrix[column][row] * p[column]).sum()
                    });
                    assert!(clip[3] > 0.);
                    assert!((clip[0] / clip[3]).abs() < 1.);
                    assert!((clip[1] / clip[3]).abs() < 1.);
                    assert!((0. ..=1.).contains(&(clip[2] / clip[3])));
                }
            }
        }
    }

    #[test]
    #[ignore = "requires an actual wgpu adapter; explicit GPU fixture proof, not native Sim acceptance"]
    fn actual_offscreen_gpu_readback_is_exact_and_deterministic() {
        let mut renderer = HeadlessRenderer::new().unwrap();
        let cancel = AtomicBool::new(false);
        let sample = RenderSample::default();
        let a = renderer
            .render_fixture([67, 41], sample, true, &cancel)
            .unwrap();
        assert_eq!(a.len(), 67 * 41 * 4);
        assert!(a.chunks_exact(4).any(|p| p[3] == 0));
        assert!(a.chunks_exact(4).any(|p| p[3] == 255));
        assert_eq!(
            a,
            renderer
                .render_fixture([67, 41], sample, true, &cancel)
                .unwrap()
        );
        let turned = renderer
            .render_fixture(
                [67, 41],
                RenderSample {
                    yaw_radians: 1.,
                    ..sample
                },
                true,
                &cancel,
            )
            .unwrap();
        assert_ne!(a, turned);
        let opaque = renderer
            .render_fixture([67, 41], sample, false, &cancel)
            .unwrap();
        assert!(opaque.chunks_exact(4).all(|p| p[3] == 255));
        cancel.store(true, Ordering::Relaxed);
        assert!(
            renderer
                .render_fixture([67, 41], sample, false, &cancel)
                .is_err()
        );
    }

    /// Exercise the actual native App/Creator UI through eframe's headless test
    /// context. This creates no window, display connection, listener or device
    /// input. The optional image is a UI diagnostic, never Sim acceptance.
    #[test]
    #[ignore = "requires a native wgpu adapter with presentation view formats; optional EXTERNAL_CAS_UI_PROOF PNG path"]
    fn actual_creator_ui_renders_offscreen_and_keyboard_toggle_works() {
        use eframe::{App, egui, egui_wgpu};

        let state = pollster::block_on(async {
            let config = egui_wgpu::WgpuConfiguration::default();
            let instance = config.wgpu_setup.new_instance().await;
            egui_wgpu::RenderState::create(
                &config,
                &instance,
                None,
                egui_wgpu::RendererOptions::default(),
            )
            .await
        })
        .unwrap();
        assert!(
            state
                .adapter
                .get_downlevel_capabilities()
                .flags
                .contains(wgpu::DownlevelFlags::VIEW_FORMATS),
            "The real native UI requires its existing presentation texture views"
        );
        assert_eq!(state.target_format, wgpu::TextureFormat::Rgba8Unorm);
        let ctx = egui::Context::default();
        let mut cc = eframe::CreationContext::_new_kittest(ctx.clone());
        cc.wgpu_render_state = Some(state.clone());
        let startup = crate::Startup {
            exit_on_ready: true,
            tab: Some("creator".into()),
            ..Default::default()
        };
        let mut app = crate::Studio::new(&cc, startup, std::sync::Arc::new(AtomicBool::new(false)));
        let mut frame = eframe::Frame::_new_kittest();
        let size = [1440u32, 900u32];
        let texture = state.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Actual Creator Studio offscreen UI diagnostic"),
            size: wgpu::Extent3d {
                width: size[0],
                height: size[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: state.target_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let modifiers = egui::Modifiers {
            ctrl: true,
            shift: true,
            command: true,
            ..Default::default()
        };
        for index in 0..10 {
            let events = if (4..8).contains(&index) {
                vec![
                    egui::Event::ModifiersChanged(modifiers),
                    egui::Event::Key {
                        key: egui::Key::C,
                        physical_key: Some(egui::Key::C),
                        pressed: index % 2 == 0,
                        repeat: false,
                        modifiers,
                    },
                ]
            } else {
                vec![]
            };
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(size[0] as f32, size[1] as f32),
                    )),
                    // Let the real window's opening animation finish before
                    // capturing; the test never changes the product's style.
                    time: Some(index as f64 / 60. + if index >= 8 { 1. } else { 0. }),
                    events,
                    ..Default::default()
                },
                |ui| app.ui(ui, &mut frame),
            );
            if index == 4 {
                assert!(
                    !app.creator.open,
                    "The real keyboard shortcut must close the panel"
                );
            }
            if index == 6 {
                assert!(
                    app.creator.open,
                    "The real keyboard shortcut must reopen the panel"
                );
            }
            let paint_jobs = ctx.tessellate(output.shapes, output.pixels_per_point);
            assert!(!paint_jobs.is_empty());
            let screen = egui_wgpu::ScreenDescriptor {
                size_in_pixels: size,
                pixels_per_point: output.pixels_per_point,
            };
            let mut renderer = state.renderer.write();
            for (id, deltas) in &output.textures_delta.set {
                for delta in deltas {
                    renderer.update_texture(&state.device, &state.queue, *id, delta);
                }
            }
            let mut encoder = state.device.create_command_encoder(&Default::default());
            let additional = renderer.update_buffers(
                &state.device,
                &state.queue,
                &mut encoder,
                &paint_jobs,
                &screen,
            );
            {
                let mut pass = encoder
                    .begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("Actual native Creator UI"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &view,
                            resolve_target: None,
                            depth_slice: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                                store: wgpu::StoreOp::Store,
                            },
                        })],
                        ..Default::default()
                    })
                    .forget_lifetime();
                renderer.render(&mut pass, &paint_jobs, &screen);
            }
            state
                .queue
                .submit(additional.into_iter().chain([encoder.finish()]));
            for id in &output.textures_delta.free {
                renderer.free_texture(id);
            }
            output.textures_delta.clear();
        }
        assert_eq!(app.tab.name(), "creator");
        assert!(app.creator.open && !app.creator.is_busy());
        assert!(app.session.worker.is_none());
        assert!(app.errors.is_empty(), "{:?}", app.errors);
        let creator_id = egui::Id::new("native-creator-studio");
        let creator_rect = ctx.memory(|memory| memory.area_rect(creator_id)).unwrap();
        for offset in [egui::vec2(32., 32.), egui::vec2(32., 90.)] {
            assert_eq!(
                ctx.layer_id_at(creator_rect.min + offset)
                    .map(|layer| layer.id),
                Some(creator_id),
                "Background CAS badges and status text must not cover Creator controls"
            );
        }

        let row = size[0] * 4;
        let padded =
            row.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let buffer = state.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Native UI diagnostic readback"),
            size: u64::from(padded) * u64::from(size[1]),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = state.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: Some(size[1]),
                },
            },
            texture.size(),
        );
        let submission = state.queue.submit([encoder.finish()]);
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = send.send(result);
            });
        state
            .device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(std::time::Duration::from_secs(30)),
            })
            .unwrap();
        receive.try_recv().unwrap().unwrap();
        let mapped = buffer.slice(..).get_mapped_range().unwrap();
        let rgba = mapped
            .chunks_exact(padded as usize)
            .flat_map(|line| line[..row as usize].iter().copied())
            .collect::<Vec<_>>();
        drop(mapped);
        buffer.unmap();
        assert_eq!(rgba.len(), size[0] as usize * size[1] as usize * 4);
        assert!(rgba.chunks_exact(4).filter(|p| p[0] > 80).count() > 10_000);
        if let Some(path) = std::env::var_os("EXTERNAL_CAS_UI_PROOF") {
            let path = PathBuf::from(path);
            let image = std::fs::File::create_new(&path).unwrap();
            external_cas_creator::media::write_png(
                image,
                external_cas_creator::Dimensions {
                    width: size[0],
                    height: size[1],
                },
                &rgba,
            )
            .unwrap();
            let adapter = state.adapter.get_info();
            serde_json::to_writer_pretty(
                std::fs::File::create_new(path.with_extension("json")).unwrap(),
                &serde_json::json!({
                    "mode":"actual Studio::ui through eframe headless test context",
                    "width":size[0],"height":size[1],
                    "adapter":adapter.name,"backend":format!("{:?}",adapter.backend),
                    "device_type":format!("{:?}",adapter.device_type),
                    "ui_tab":"creator","keyboard_toggle_verified":true,
                    "creator_layer_verified":true,
                    "empty_state":true,"window_created":false,
                    "session_storage_enabled":false,"native_sim_acceptance":false,
                    "rgba_sha256":external_cas_creator::hex_sha256(&rgba),
                }),
            )
            .unwrap();
        }
    }
}
