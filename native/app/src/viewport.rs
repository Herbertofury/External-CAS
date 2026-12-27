use crate::{character_view, hub::portrait_cache::{self, PortraitKey, SimPortraitTarget}};
use eframe::{egui, egui_wgpu::RenderState};
use std::{collections::VecDeque, path::PathBuf, sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc}};
use wgpu::util::DeviceExt;

#[path = "hub/portrait_render.rs"]
mod portrait_render;
#[path = "preview_shadow.rs"]
mod preview_shadow;
#[cfg(test)]
#[path = "room_preview_tests.rs"]
mod room_preview_tests;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    pub joints: [u16; 4],
    pub weights: [f32; 4],
    pub tangent: [f32; 3],
}

#[derive(Clone)]
pub struct PreviewNormal {
    pub rgba: Arc<[u8]>,
    pub size: [u32; 2],
    pub uv_transform: [f32; 4],
    pub scale: f32,
}
impl PreviewNormal {
    pub fn validate(&self, max_dimension: u32) -> Result<(), String> {
        let [width, height] = self.size;
        if width == 0 || height == 0 || width > max_dimension || height > max_dimension
            || u64::from(width) * u64::from(height) * 4 != self.rgba.len() as u64
            || !self.scale.is_finite() || self.uv_transform.iter().any(|value| !value.is_finite())
        {
            return Err("Invalid preview normal plane or parameters".into());
        }
        Ok(())
    }
}

pub struct MeshPart {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub rgba: std::sync::Arc<[u8]>,
    pub texture_size: [u32; 2],
    pub normal_map: Option<PreviewNormal>,
    pub ambient_map: Option<PreviewAmbient>,
}

#[derive(Clone)]
pub struct PreviewAmbient {
    pub rgba: Arc<[u8]>,
    pub size: [u32; 2],
    pub levels: u32,
    /// Native occurrence-1 UV words, read by the GPU as signed normalized shorts.
    pub packed_uv1: Vec<[i16; 2]>,
}

impl PreviewAmbient {
    pub(crate) fn validate(&self, vertices: usize, max_dimension: u32) -> Result<(), String> {
        use external_cas_material::texture::Dst5MipChain;
        if self.size.into_iter().any(|value| value > max_dimension)
            || Dst5MipChain::rgba_extent(self.size, self.levels) != Some(self.rgba.len() as u64)
            || self.packed_uv1.len() != vertices
        {
            return Err("Invalid installed CAS ambient mip chain or UV1 stream".into());
        }
        Ok(())
    }
}
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct RoomVertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    pub color: [f32; 4],
}
pub struct RoomPart {
    pub vertices: Vec<RoomVertex>,
    pub indices: Vec<u32>,
    pub rgba: Vec<u8>,
    pub texture_size: [u32; 2],
    pub tint: [f32; 4],
}
struct GpuRoomPart {
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    count: u32,
    material: wgpu::BindGroup,
    _parameters: wgpu::Buffer,
}

struct GpuPart {
    color_buffer: wgpu::Buffer,
    color_shift: [f32; 4],
    vertices: wgpu::Buffer,
    ambient_uv: wgpu::Buffer,
    indices: wgpu::Buffer,
    count: u32,
    material: wgpu::BindGroup,
    vertex_count: usize,
}

#[derive(Clone, Copy)]
pub struct Camera {
    pub yaw: f32,
    pub pitch: f32,
    pub distance: f32,
    pub target: [f32; 3],
    pub fov_degrees: f32,
    /// Original CAS orbital/FOV semantics. Explicit preview clipping and room
    /// origin remain separate from the qualified source camera equations.
    pub source_cas: bool,
    /// Room-relative placement of the Sim's local root, when measured for
    /// this installed room and camera context.
    pub(crate) source_actor_root: Option<[f32; 3]>,
}
impl Default for Camera {
    fn default() -> Self {
        Self {
            yaw: 0.0,
            pitch: 0.08,
            distance: 3.6,
            target: [0.0, 0.9, 0.0],
            fov_degrees: 36.,
            source_cas: false,
            source_actor_root: None,
        }
    }
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|i| a[i] - b[i])
}
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}
fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn unit(a: [f32; 3]) -> [f32; 3] {
    let n = dot(a, a).sqrt().max(0.00001);
    a.map(|v| v / n)
}
fn mul(a: [[f32; 4]; 4], b: [[f32; 4]; 4]) -> [[f32; 4]; 4] {
    std::array::from_fn(|c| std::array::from_fn(|r| (0..4).map(|k| a[k][r] * b[c][k]).sum()))
}
fn projected_screen_fraction(camera:Camera,framing_offset:f32,point:[f64;3],size:[u32;2]) -> Result<Option<[f64;2]>,String> {
    projected_screen_fraction_with_view_offset(camera,framing_offset,point,[0.;3],size)
}
fn projected_screen_fraction_with_view_offset(camera:Camera,framing_offset:f32,point:[f64;3],view_offset:[f64;3],size:[u32;2]) -> Result<Option<[f64;2]>,String> {
    if size.contains(&0) || !framing_offset.is_finite()
        || point.iter().chain(view_offset.iter()).any(|value|!value.is_finite() || value.abs()>f32::MAX as f64) {
        return Err("World binding has an invalid point or viewport".into());
    }
    let aspect=size[0] as f32/size[1] as f32;
    let point=[point[0] as f32,point[1] as f32,point[2] as f32,1.];
    let mut clip = if camera.source_cas {
        use external_cas_scene::cas_camera::*;
        let frame=source_cas_camera_frame(SourceCasCameraProfile {target:camera.target,fov_degrees:camera.fov_degrees,
            distance:camera.distance,orbital_rotation_degrees:camera.yaw.to_degrees(),pitch_degrees:camera.pitch.to_degrees()},
            SourceCasCameraProjection {aspect_ratio:aspect,near_clip:0.01,far_clip:200.})?;
        // E559B0: first world-to-view, then float32 view offset, then
        // projection. Keep this order rather than moving offsets across the
        // combined matrix and changing the original rounding behavior.
        let mut view:[f32;4]=std::array::from_fn(|row| {
            ((frame.view_rows[0][row]*point[0]+frame.view_rows[1][row]*point[1])
                +frame.view_rows[2][row]*point[2])+frame.view_rows[3][row]*point[3]
        });
        for axis in 0..3 {view[axis]+=view_offset[axis] as f32;}
        std::array::from_fn(|row| {
            ((frame.projection_rows[0][row]*view[0]+frame.projection_rows[1][row]*view[1])
                +frame.projection_rows[2][row]*view[2])+frame.projection_rows[3][row]*view[3]
        })
    } else {
        let matrix=camera.matrix(aspect)?;
        let mut clip:[f32;4]=std::array::from_fn(|row|(0..4).map(|column|matrix[column][row]*point[column]).sum());
        if view_offset != [0.;3] {
            let projection=camera.projection_matrix(aspect)?;
            for row in 0..4 {for column in 0..3 {clip[row]+=(view_offset[column] as f32)*projection[column][row];}}
        }
        clip
    };
    // Same homogeneous framing adjustment as the actual GPU pass.
    clip[0]+=framing_offset*clip[3];
    if clip.iter().any(|value|!value.is_finite()) {return Err("World binding projection is nonfinite".into());}
    if clip[3]<=f32::EPSILON || clip[2]<0. {return Ok(None);}
    Ok(Some([(f64::from(clip[0]/clip[3])+1.)*0.5,(1.-f64::from(clip[1]/clip[3]))*0.5]))
}
pub const IDENTITY: [[f32; 4]; 4] = [
    [1., 0., 0., 0.],
    [0., 1., 0., 0.],
    [0., 0., 1., 0.],
    [0., 0., 0., 1.],
];

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct CameraUniform {
    view_projection: [[f32; 4]; 4],
    eye: [f32; 4],
}
impl Camera {
    fn source_frame(self, aspect: f32) -> Result<external_cas_scene::cas_camera::SourceCasCameraFrame, String> {
        use external_cas_scene::cas_camera::*;
        source_cas_camera_frame(
            SourceCasCameraProfile {
                target: self.target,
                fov_degrees: self.fov_degrees,
                distance: self.distance,
                orbital_rotation_degrees: self.yaw.to_degrees(),
                pitch_degrees: self.pitch.to_degrees(),
            },
            SourceCasCameraProjection { aspect_ratio: aspect, near_clip: 0.01, far_clip: 200. },
        )
    }

    fn material_uniform(self, aspect: f32) -> Result<CameraUniform, String> {
        if self.source_cas {
            let frame = self.source_frame(aspect)?;
            let [x, y, z] = frame.eye;
            Ok(CameraUniform { view_projection: frame.view_projection_rows, eye: [x, y, z, 1.] })
        } else {
            Ok(CameraUniform { view_projection: self.matrix(aspect)?, eye: [0.; 4] })
        }
    }
    fn actor_root(self) -> Option<[f32; 3]> {
        if self.source_cas { self.source_actor_root } else { None }
    }

    /// Derive the eye and target from the unshifted orbit on every frame.
    /// Panning the saved camera itself would compound each UI notification.
    fn for_ui(self, size: [u32; 2], area: Option<external_cas_room::SourceUiCameraArea>) -> Result<Self, String> {
        if !self.source_cas || area.is_none() { return Ok(self); }
        let profile = external_cas_scene::cas_camera::SourceCasCameraProfile {
            target: self.target, fov_degrees: self.fov_degrees, distance: self.distance,
            orbital_rotation_degrees: self.yaw.to_degrees(), pitch_degrees: self.pitch.to_degrees(),
        };
        let framed = external_cas_room::reframe_source_camera_for_ui(profile, size, area)?;
        Ok(Self { target: framed.target, ..self })
    }
    fn projection_matrix(&self,aspect:f32)->Result<[[f32;4];4],String>{
        if self.source_cas {
            use external_cas_scene::cas_camera::*;
            return source_cas_camera_frame(SourceCasCameraProfile{target:self.target,fov_degrees:self.fov_degrees,distance:self.distance,
                orbital_rotation_degrees:self.yaw.to_degrees(),pitch_degrees:self.pitch.to_degrees()},
                SourceCasCameraProjection{aspect_ratio:aspect,near_clip:0.01,far_clip:200.}).map(|frame|frame.projection_rows);
        }
        let t=1./(0.5*self.fov_degrees.clamp(1.,120.).to_radians()).tan();let(near,far)=(0.01,200.);
        Ok([[t/aspect,0.,0.,0.],[0.,t,0.,0.],[0.,0.,far/(near-far),-1.],[0.,0.,far*near/(near-far),0.]])
    }
    fn matrix(&self, aspect: f32) -> Result<[[f32; 4]; 4], String> {
        if self.source_cas {
            return self.source_frame(aspect).map(|frame| frame.view_projection_rows);
        }
        let cp = self.pitch.cos();
        let eye = [
            self.target[0] + self.distance * cp * self.yaw.sin(),
            self.target[1] + self.distance * self.pitch.sin(),
            self.target[2] + self.distance * cp * self.yaw.cos(),
        ];
        let f = unit(sub(self.target, eye));
        let s = unit(cross(f, [0., 1., 0.]));
        let u = cross(s, f);
        let view = [
            [s[0], u[0], -f[0], 0.],
            [s[1], u[1], -f[1], 0.],
            [s[2], u[2], -f[2], 0.],
            [-dot(s, eye), -dot(u, eye), dot(f, eye), 1.],
        ];
        let t = 1. / (0.5 * self.fov_degrees.clamp(1., 120.).to_radians()).tan();
        let (near, far) = (0.01, 200.0);
        let projection = [
            [t / aspect, 0., 0., 0.],
            [0., t, 0., 0.],
            [0., 0., far / (near - far), -1.],
            [0., 0., far * near / (near - far), 0.],
        ];
        Ok(mul(projection, view))
    }
    pub fn from_source_profile(
        profile: external_cas_scene::cas_camera::SourceCasCameraProfile,
    ) -> Result<Self, String> {
        let camera = Self {
            yaw: profile.orbital_rotation_degrees.to_radians(),
            pitch: profile.pitch_degrees.to_radians(),
            distance: profile.distance,
            target: profile.target,
            fov_degrees: profile.fov_degrees,
            source_cas: true,
            source_actor_root: None,
        };
        camera.matrix(1.)?;
        Ok(camera)
    }
    pub fn frame(&mut self, minimum: [f32; 3], maximum: [f32; 3]) {
        self.source_cas = false;
        self.source_actor_root = None;
        self.target = std::array::from_fn(|i| (minimum[i] + maximum[i]) * 0.5);
        let diameter = dot(sub(maximum, minimum), sub(maximum, minimum))
            .sqrt()
            .max(0.01);
        self.distance = diameter * 1.9;
    }
}

/// Column-major Y rotation about a local item pivot.
fn appearance_matrix(yaw: f32, pivot: [f32; 3]) -> [[f32; 4]; 4] {
    let (s, c) = yaw.sin_cos();
    let [x, _, z] = pivot;
    let translation = if x == 0. && z == 0. {
        [0., 0., 0., 1.]
    } else {
        [(1. - c) * x - s * z, 0., s * x + (1. - c) * z, 1.]
    };
    [
        [c, 0., -s, 0.],
        [0., 1., 0., 0.],
        [s, 0., c, 0.],
        translation,
    ]
}

fn placed_appearance_matrix(
    yaw: f32,
    pivot: [f32; 3],
    actor_root: Option<[f32; 3]>,
) -> [[f32; 4]; 4] {
    let mut matrix = appearance_matrix(yaw, pivot);
    if let Some(root) = actor_root {
        for (component, offset) in matrix[3].iter_mut().zip(root) {
            *component += offset;
        }
    }
    matrix
}

pub struct Viewport {
    state: RenderState,
    pipeline: wgpu::RenderPipeline,
    translucent_pipeline: wgpu::RenderPipeline,
    room_pipeline: wgpu::RenderPipeline,
    source_room_pipeline: wgpu::RenderPipeline,
    room_parts: Vec<GpuRoomPart>,
    camera_buffer: wgpu::Buffer,
    palette_buffer: wgpu::Buffer,
    model_buffer: wgpu::Buffer,
    lighting_buffer: wgpu::Buffer,
    source_ambient_lighting: bool,
    shadows: preview_shadow::Shadows,
    scene_binding: wgpu::BindGroup,
    material_layout: wgpu::BindGroupLayout,
    parts: Vec<GpuPart>,
    color: wgpu::TextureView,
    ui_color: wgpu::TextureView,
    depth: wgpu::TextureView,
    size: [u32; 2],
    pub texture_id: egui::TextureId,
    pub camera: Camera,
    pub model_yaw: f32,
    model_pivot: [f32; 3],
    last_actor_root: Option<[f32; 3]>,
    pub rendered_frames: u64,
    pub framing_offset: f32,
    pub source_area: Option<external_cas_room::SourceUiCameraArea>,
    portrait_bounds: Option<portrait_render::Bounds>,
    portrait_subject: Option<(character_view::Identity, u64)>,
    portrait_attempts: VecDeque<PortraitKey>,
    portrait_serial: u64,
    portrait_busy: Arc<AtomicBool>,
}

fn target(
    device: &wgpu::Device,
    size: [u32; 2],
    depth: bool,
) -> (wgpu::TextureView, Option<wgpu::TextureView>) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(if depth { "CAS depth" } else { "CAS viewport" }),
        size: wgpu::Extent3d {
            width: size[0],
            height: size[1],
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: if depth {
            wgpu::TextureFormat::Depth32Float
        } else {
            wgpu::TextureFormat::Rgba8UnormSrgb
        },
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | if depth {
                wgpu::TextureUsages::empty()
            } else {
                wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC
            },
        view_formats: if depth {
            &[]
        } else {
            &[wgpu::TextureFormat::Rgba8Unorm]
        },
    });
    let render = texture.create_view(&Default::default());
    // egui samples user textures as gamma-encoded bytes. Render in linear light
    // through the sRGB view, then present the stored bytes through an UNORM view.
    // Registering the sRGB view would decode them a second time and darken colors.
    let ui = if depth {
        None
    } else {
        Some(texture.create_view(&wgpu::TextureViewDescriptor {
            format: Some(wgpu::TextureFormat::Rgba8Unorm),
            ..Default::default()
        }))
    };
    (render, ui)
}

impl Viewport {
    pub fn material_shifts(&self) -> Vec<[f32; 4]> {
        self.parts.iter().map(|p| p.color_shift).collect()
    }
    pub fn adapter_info(&self) -> wgpu::AdapterInfo {
        self.state.adapter.get_info()
    }

    pub fn new(state: RenderState) -> Self {
        let device = &state.device;
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("External CAS material"),
            source: wgpu::ShaderSource::Wgsl(include_str!("viewport.wgsl").into()),
        });
        let camera_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("camera"),
            contents: bytemuck::bytes_of(&CameraUniform { view_projection: IDENTITY, eye: [0.; 4] }),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let palette_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("skin palette"),
            contents: bytemuck::cast_slice(&[IDENTITY; 256]),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        });
        let model_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("CAS appearance transform"),
            contents: bytemuck::cast_slice(&IDENTITY),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let lighting_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("CAS installed lighting"),
            contents: bytemuck::cast_slice(&[[0f32; 4]; 9]),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let scene_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let material_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("material"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 6,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let scene_binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene bindings"),
            layout: &scene_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: camera_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: palette_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: model_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: lighting_buffer.as_entire_binding(),
                },
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("CAS pipeline layout"),
            bind_group_layouts: &[Some(&scene_layout), Some(&material_layout)],
            immediate_size: 0,
        });
        let attributes = wgpu::vertex_attr_array![0=>Float32x3, 1=>Float32x3, 2=>Float32x2, 3=>Uint16x4, 4=>Float32x4, 5=>Float32x3];
        let ambient_attributes = wgpu::vertex_attr_array![6=>Snorm16x2];
        let character_buffers = [
            Some(wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<Vertex>() as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &attributes,
            }),
            Some(wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<[i16; 2]>() as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &ambient_attributes,
            }),
        ];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("CAS skinned material"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &character_buffers,
            },
            primitive: wgpu::PrimitiveState {
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8UnormSrgb,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let translucent_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("CAS explicit opacity preview"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &character_buffers,
            },
            primitive: wgpu::PrimitiveState {
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8UnormSrgb,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let room_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("CAS room backdrop"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_room"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::Always),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_room"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8UnormSrgb,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let room_attributes =
            wgpu::vertex_attr_array![0=>Float32x3,1=>Float32x3,2=>Float32x2,3=>Float32x4];
        let source_room_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Original installed CAS room"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_room_mesh"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<RoomVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &room_attributes,
                })],
            },
            primitive: wgpu::PrimitiveState {
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_room_mesh"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8UnormSrgb,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let size = [64, 64];
        let (color, ui_color) = target(device, size, false);
        let ui_color = ui_color.expect("color target has a presentation view");
        let depth = target(device, size, true).0;
        let texture_id = state.renderer.write().register_native_texture(
            device,
            &ui_color,
            wgpu::FilterMode::Linear,
        );
        Self {
            state,
            pipeline,
            translucent_pipeline,
            room_pipeline,
            source_room_pipeline,
            room_parts: Vec::new(),
            camera_buffer,
            palette_buffer,
            model_buffer,
            lighting_buffer,
            source_ambient_lighting: std::env::var_os("EXTERNAL_CAS_DIAGNOSTIC_SOURCE_AMBIENT_LIGHTING")
                .is_some_and(|value| value == "1"),
            shadows: preview_shadow::Shadows::default(),
            scene_binding,
            material_layout,
            parts: Vec::new(),
            color,
            ui_color,
            depth,
            size,
            texture_id,
            camera: Camera::default(),
            model_yaw: 0.,
            model_pivot: [0.; 3],
            last_actor_root: None,
            rendered_frames: 0,
            framing_offset: 0.,
            source_area: None,
            portrait_bounds: None,
            portrait_subject: None,
            portrait_attempts: VecDeque::new(),
            portrait_serial: 0,
            portrait_busy: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Applies exact observed values. Direction/hemisphere/rim response is a
    /// renderer candidate until compared with the installed shader equations.
    pub fn set_installed_lighting(
        &mut self,
        source: &external_cas_room::LightingTuning,
    ) -> Result<(), String> {
        use external_cas_material::cas_lighting::{
            SourceCasKeyLight, SourceCasLightBasis, SourceCasLightingProfile, SourceCasRimLight,
            source_cas_light_frame,
        };
        self.shadows.set_contact_strength(None);
        let number = |value: &Option<external_cas_room::TuningFloat>| {
            value.as_ref().ok_or("Installed light value absent")?.finite()
        };
        let rgb = |value: &Option<[external_cas_room::TuningFloat; 3]>| -> Result<[f32; 3], String> {
            let values = value.as_ref().ok_or("Installed light color absent")?;
            Ok([values[0].finite()?, values[1].finite()?, values[2].finite()?])
        };
        let key = |light: &external_cas_room::CasKeyLight| -> Result<SourceCasKeyLight, String> {
            Ok(SourceCasKeyLight {
                enable: light.enable.ok_or("Installed light enable absent")?,
                height: number(&light.height)?,
                angle_degrees: number(&light.angle)?,
                color: rgb(&light.color)?,
                intensity: number(&light.intensity)?,
                specular_intensity: number(&light.specular_intensity)?,
            })
        };
        let rim = |light: &external_cas_room::CasRimLight| -> Result<SourceCasRimLight, String> {
            Ok(SourceCasRimLight {
                enable: light.enable.ok_or("Installed rim enable absent")?,
                color: rgb(&light.color)?,
                intensity: number(&light.intensity)?,
                falloff: number(&light.falloff)?,
            })
        };
        let profile = SourceCasLightingProfile {
            light_base_height: number(&source.light_base_height)?,
            key_lights: [key(&source.key_lights[0])?, key(&source.key_lights[1])?],
            rim_lights: [rim(&source.rim_lights[0])?, rim(&source.rim_lights[1])?],
            ambient_min: number(&source.ambient_min)?,
            ambient_max: number(&source.ambient_max)?,
        };
        // Keep the preview's existing world axes. The exact native caller
        // matrix remains a separate qualification from the light-vector math.
        let basis = SourceCasLightBasis {
            row0: [-1., 0., 0., 0.],
            row2: [0., 0., 1., 0.],
        };
        let frame = source_cas_light_frame(profile, basis)?;
        let mut packed = [[0.; 4]; 9];
        packed[0] = [frame.ambient_intensity[0], frame.ambient_intensity[1], 1., 0.];
        for i in 0..2 {
            packed[i + 1] = frame.light_directions[i];
            packed[i + 1][3] = frame.specular_terms[i];
            packed[i + 3] = frame.light_colors[i];
            packed[i + 5] = frame.light_colors[i + 2];
            packed[i + 5][3] = frame.rim_falloff[i];
        }
        self.state.queue.write_buffer(&self.lighting_buffer, 0, bytemuck::cast_slice(&packed));
        self.shadows.set_contact_strength(preview_shadow::installed_contact_strength(&frame));
        Ok(())
    }
    pub fn clear_installed_lighting(&mut self) {
        self.shadows.set_contact_strength(None);
        self.state.queue.write_buffer(
            &self.lighting_buffer,
            0,
            bytemuck::cast_slice(&[[0f32; 4]; 9]),
        );
    }

    pub(crate) fn editor_floor_shadow_active(&self) -> bool {
        self.shadows.active()
    }

    pub fn set_room(&mut self, parts: Vec<RoomPart>) -> Result<(), String> {
        for part in &parts {
            if part.vertices.is_empty()
                || part.indices.is_empty()
                || part.indices.len() % 3 != 0
                || part
                    .indices
                    .iter()
                    .any(|&i| i as usize >= part.vertices.len())
                || part.vertices.iter().any(|v| {
                    v.position
                        .iter()
                        .chain(v.normal.iter())
                        .chain(v.uv.iter())
                        .chain(v.color.iter())
                        .any(|f| !f.is_finite())
                })
            {
                return Err("Original room geometry is invalid".into());
            }
            let [w, h] = part.texture_size;
            if w == 0
                || h == 0
                || w > self.state.device.limits().max_texture_dimension_2d
                || h > self.state.device.limits().max_texture_dimension_2d
                || w as u64 * h as u64 * 4 != part.rgba.len() as u64
                || part.tint.iter().any(|v| !v.is_finite())
            {
                return Err("Original room texture/material extent is invalid".into());
            }
        }
        self.shadows.set_room(&parts);
        self.shadows.set_contact_strength(None);
        let device = &self.state.device;
        let mut uploaded = Vec::new();
        for part in parts {
            let texture = device.create_texture_with_data(
                &self.state.queue,
                &wgpu::TextureDescriptor {
                    label: Some("Original CAS room texture"),
                    size: wgpu::Extent3d {
                        width: part.texture_size[0],
                        height: part.texture_size[1],
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8UnormSrgb,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                wgpu::util::TextureDataOrder::LayerMajor,
                &part.rgba,
            );
            let view = texture.create_view(&Default::default());
            let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("Native room sampler"),
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            });
            let parameters = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("Native room diffuse/opacity"),
                contents: bytemuck::cast_slice(&[part.tint, [0.; 4], [0.; 4]]),
                usage: wgpu::BufferUsages::UNIFORM,
            });
            let material = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Native room material"),
                layout: &self.material_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: parameters.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&view) },
                    wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(&sampler) },
                    wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&view) },
                    wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::Sampler(&sampler) },
                ],
            });
            uploaded.push(GpuRoomPart {
                vertices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("Native room vertices"),
                    contents: bytemuck::cast_slice(&part.vertices),
                    usage: wgpu::BufferUsages::VERTEX,
                }),
                indices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("Native room indices"),
                    contents: bytemuck::cast_slice(&part.indices),
                    usage: wgpu::BufferUsages::INDEX,
                }),
                count: part.indices.len() as u32,
                material,
                _parameters: parameters,
            });
        }
        self.room_parts = uploaded;
        Ok(())
    }
    pub fn set_parts(&mut self, parts: Vec<MeshPart>) -> Result<(), String> {
        self.set_parts_with_pivot(parts, false)
    }

    pub fn set_wardrobe_parts(&mut self, parts: Vec<MeshPart>) -> Result<(), String> {
        self.set_parts_with_pivot(parts, true)
    }

    fn set_parts_with_pivot(&mut self, parts: Vec<MeshPart>, wardrobe: bool) -> Result<(), String> {
        // Validate the complete replacement before changing the currently visible scene.
        for part in &parts {
            let [w, h] = part.texture_size;
            if part.vertices.is_empty()
                || part.indices.is_empty()
                || part.indices.len() % 3 != 0
                || part
                    .indices
                    .iter()
                    .any(|&i| i as usize >= part.vertices.len())
            {
                return Err("Invalid triangle topology".into());
            }
            if w == 0
                || h == 0
                || w > self.state.device.limits().max_texture_dimension_2d
                || h > self.state.device.limits().max_texture_dimension_2d
                || u64::from(w) * u64::from(h) * 4 != part.rgba.len() as u64
            {
                return Err("Invalid texture dimensions or extent".into());
            }
            if part.vertices.iter().any(|v| {
                v.position
                    .iter()
                    .chain(v.normal.iter())
                    .chain(v.uv.iter())
                    .chain(v.weights.iter())
                    .chain(v.tangent.iter())
                    .any(|x| !x.is_finite())
                    || v.joints.iter().any(|&j| j >= 256)
                    || v.weights.iter().any(|&w| !(0.0..=1.0).contains(&w))
                    || v.weights.iter().sum::<f32>() <= 0.
            }) {
                return Err("Invalid vertex or skin data".into());
            }
            if let Some(normal) = &part.normal_map {
                normal.validate(self.state.device.limits().max_texture_dimension_2d)?;
            }
            if let Some(ambient) = &part.ambient_map {
                ambient.validate(part.vertices.len(), self.state.device.limits().max_texture_dimension_2d)?;
            }
        }
        let device = &self.state.device;
        let mut uploaded = Vec::with_capacity(parts.len());
        let mut minimum = [f32::INFINITY; 3];
        let mut maximum = [f32::NEG_INFINITY; 3];
        let mut triangles = 0_u64;
        let mut textures = std::collections::HashMap::new();
        let mut normal_textures = std::collections::HashMap::new();
        let mut ambient_textures = std::collections::HashMap::new();
        let ambient_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("CAS source ambient sampler state 10"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        // State 7 clamps U/V and linearly filters the represented source mip.
        let normal_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("CAS normal mip-zero sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        for part in parts {
            triangles += (part.indices.len() / 3) as u64;
            for v in &part.vertices {
                for k in 0..3 {
                    minimum[k] = minimum[k].min(v.position[k]);
                    maximum[k] = maximum[k].max(v.position[k]);
                }
            }
            let key = (part.rgba.as_ptr() as usize, part.texture_size);
            let view = textures.entry(key).or_insert_with(|| {
                let texture = device.create_texture_with_data(
                    &self.state.queue,
                    &wgpu::TextureDescriptor {
                        label: Some("CAS diffuse sRGB"),
                        size: wgpu::Extent3d {
                            width: part.texture_size[0],
                            height: part.texture_size[1],
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: wgpu::TextureFormat::Rgba8UnormSrgb,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING,
                        view_formats: &[],
                    },
                    wgpu::util::TextureDataOrder::LayerMajor,
                    &part.rgba,
                );
                texture.create_view(&Default::default())
            });
            let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("CAS material sampler"),
                address_mode_u: wgpu::AddressMode::Repeat,
                address_mode_v: wgpu::AddressMode::Repeat,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            });
            let color_shift = [0f32, 0., 0., 1.];
            let (normal_view, normal_transform, mut material_options) = match &part.normal_map {
                Some(normal) => {
                    let key = (normal.rgba.as_ptr() as usize, normal.size);
                    let normal_view = normal_textures.entry(key).or_insert_with(|| {
                        device.create_texture_with_data(
                            &self.state.queue,
                            &wgpu::TextureDescriptor {
                                label: Some("CAS encoded normal map"),
                                size: wgpu::Extent3d { width: normal.size[0], height: normal.size[1], depth_or_array_layers: 1 },
                                mip_level_count: 1,
                                sample_count: 1,
                                dimension: wgpu::TextureDimension::D2,
                                format: wgpu::TextureFormat::Rgba8Unorm,
                                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                                view_formats: &[],
                            },
                            wgpu::util::TextureDataOrder::LayerMajor,
                            &normal.rgba,
                        ).create_view(&Default::default())
                    });
                    (&*normal_view, normal.uv_transform, [normal.scale, 1., 0., 0.])
                }
                None => (&*view, [0.; 4], [0.; 4]),
            };
            let (ambient_view, ambient_uv) = match &part.ambient_map {
                Some(ambient) => {
                    material_options[2] = 1.;
                    let key = (ambient.rgba.as_ptr() as usize, ambient.size, ambient.levels);
                    let view = ambient_textures.entry(key).or_insert_with(|| {
                        device.create_texture_with_data(
                            &self.state.queue,
                            &wgpu::TextureDescriptor {
                                label: Some("Installed CAS ambient intensity"),
                                size: wgpu::Extent3d {
                                    width: ambient.size[0],
                                    height: ambient.size[1],
                                    depth_or_array_layers: 1,
                                },
                                mip_level_count: ambient.levels,
                                sample_count: 1,
                                dimension: wgpu::TextureDimension::D2,
                                format: wgpu::TextureFormat::Rgba8Unorm,
                                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                                view_formats: &[],
                            },
                            wgpu::util::TextureDataOrder::LayerMajor,
                            &ambient.rgba,
                        ).create_view(&Default::default())
                    });
                    let uv = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("Packed source GEOM UV1"),
                        contents: bytemuck::cast_slice(&ambient.packed_uv1),
                        usage: wgpu::BufferUsages::VERTEX,
                    });
                    (&*view, uv)
                }
                None => (&*view, device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("Unused ambient UV stream"),
                    size: (part.vertices.len() * std::mem::size_of::<[i16; 2]>()) as u64,
                    usage: wgpu::BufferUsages::VERTEX,
                    mapped_at_creation: false,
                })),
            };
            let color_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("CAS source color shifts"),
                contents: bytemuck::cast_slice(&[color_shift, normal_transform, material_options]),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            });
            let material = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("CAS diffuse"),
                layout: &self.material_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: color_buffer.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(normal_view) },
                    wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(&normal_sampler) },
                    wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(ambient_view) },
                    wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::Sampler(&ambient_sampler) },
                ],
            });
            uploaded.push(GpuPart {
                color_buffer,
                color_shift,
                vertex_count: part.vertices.len(),
                ambient_uv,
                vertices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("CAS vertices"),
                    contents: bytemuck::cast_slice(&part.vertices),
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                }),
                indices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("CAS indices"),
                    contents: bytemuck::cast_slice(&part.indices),
                    usage: wgpu::BufferUsages::INDEX,
                }),
                count: part.indices.len() as u32,
                material,
            });
        }
        let mut pivot = [0.; 3];
        if minimum[0].is_finite() {
            self.camera.frame(minimum, maximum);
            if wardrobe {
                pivot = self.camera.target;
            }
        }
        // Keep the asset pivot independent of later user camera pans.
        self.model_pivot = pivot;
        self.portrait_bounds = if wardrobe { None } else { portrait_render::Bounds::new(minimum, maximum) };
        self.portrait_subject = None;
        self.shadows.set_subject(if wardrobe {
            None
        } else {
            preview_shadow::Subject::new(minimum, maximum, triangles)
        });
        self.parts = uploaded;
        self.state.queue.write_buffer(
            &self.palette_buffer,
            0,
            bytemuck::cast_slice(&[IDENTITY; 256]),
        );
        Ok(())
    }

    pub fn set_part_color_shift(
        &mut self,
        index: usize,
        shift: external_cas_material::color::PackedColorShift,
    ) -> Result<(), String> {
        if !shift.preview_supported() {
            return Err(
                "Stored color shift has an unqualified preview range; original bits are preserved"
                    .into(),
            );
        }
        let part = self
            .parts
            .get_mut(index)
            .ok_or("Color target mesh is unavailable")?;
        self.portrait_subject = None;
        part.color_shift = shift.hue_saturation_value_opacity();
        self.state.queue.write_buffer(
            &part.color_buffer,
            0,
            bytemuck::cast_slice(&part.color_shift),
        );
        self.shadows.invalidate();
        Ok(())
    }
    pub fn set_item_color_shift(
        &mut self,
        shift: external_cas_material::color::PackedColorShift,
    ) -> Result<(), String> {
        if !shift.preview_supported() {
            return Err(
                "Stored color shift has an unqualified preview range; original bits are preserved"
                    .into(),
            );
        }
        for index in 0..self.parts.len() {
            self.set_part_color_shift(index, shift)?;
        }
        Ok(())
    }
    pub fn set_skin_vertices(&mut self, parts: &[Vec<Vertex>]) -> Result<(), String> {
        if parts.len() != self.parts.len()
            || parts
                .iter()
                .zip(&self.parts)
                .any(|(v, p)| v.len() != p.vertex_count)
        {
            return Err("Skin binding does not match the visible geometry".into());
        }
        if parts.iter().flatten().any(|v| {
            v.joints.iter().any(|&j| j >= 256)
                || v.weights
                    .iter()
                    .any(|w| !w.is_finite() || !(0.0..=1.0).contains(w))
                || v.weights.iter().sum::<f32>() <= 0.
        }) {
            return Err("Invalid skin binding".into());
        }
        for (vertices, part) in parts.iter().zip(&self.parts) {
            self.state
                .queue
                .write_buffer(&part.vertices, 0, bytemuck::cast_slice(vertices));
        }
        self.shadows.invalidate();
        Ok(())
    }
    pub fn set_palette(&mut self, matrices: &[[f32; 16]]) -> Result<(), String> {
        if matrices.is_empty()
            || matrices.len() > 256
            || matrices.iter().flatten().any(|v| !v.is_finite())
        {
            return Err("Invalid bone palette".into());
        }
        let mut palette = [IDENTITY; 256];
        for (dst, src) in palette.iter_mut().zip(matrices) {
            *dst = std::array::from_fn(|c| std::array::from_fn(|r| src[c * 4 + r]));
        }
        self.state
            .queue
            .write_buffer(&self.palette_buffer, 0, bytemuck::cast_slice(&palette));
        self.shadows.invalidate();
        Ok(())
    }
    pub fn reset_pose(&mut self) {
        self.state.queue.write_buffer(
            &self.palette_buffer,
            0,
            bytemuck::cast_slice(&[IDENTITY; 256]),
        );
        self.shadows.invalidate();
    }

    /// Bind only after installing the qualifying whole-Sim mesh. The caller
    /// supplies the current native outfit or the verified base Everyday index 0.
    pub(crate) fn bind_editor_portrait_subject(&mut self, identity: &character_view::Identity) {
        self.portrait_subject = self.portrait_bounds.is_some()
            .then(|| (identity.clone(), self.rendered_frames));
        self.shadows.set_loaded_sim();
    }

    /// Draw one isolated headshot for a freshly presented native Sim. The
    /// main camera, pose, room, presentation target and frame count are untouched.
    pub(crate) fn queue_editor_portrait(
        &mut self,
        cache_root: PathBuf,
        key: PortraitKey,
        receipt: &character_view::Receipt,
        presented: &character_view::Identity,
        rig: &external_cas_animation::Rig,
        source_ui: bool,
    ) -> Result<Option<mpsc::Receiver<Result<Option<crate::hub::source_portrait::Portrait>, String>>>, String> {
        if self.portrait_attempts.contains(&key)
            || self.portrait_busy.load(Ordering::Acquire)
            || self.portrait_subject.as_ref().is_none_or(|(identity, before)| {
                identity != presented || self.rendered_frames <= *before
            })
        {
            return Ok(None);
        }
        let Some(bounds) = self.portrait_bounds else {
            return Ok(None);
        };
        if self.portrait_attempts.len() == 32 {
            self.portrait_attempts.pop_front();
        }
        self.portrait_attempts.push_back(key.clone());
        let rig_digest = crate::hash_string(&rig.sha256);
        if !receipt.source_pins.iter().any(|pin| {
            pin.payload_sha256 == rig_digest
                && pin.key.parse::<external_cas_assets::ResourceKey>()
                    .is_ok_and(|key| key.type_id == external_cas_assets::dbpf::RIG)
        }) {
            return Err("The portrait rig does not match the displayed Sim source receipt.".into());
        }
        let projection = portrait_render::head_projection(rig, bounds)?;
        let next_serial = self.portrait_serial.checked_add(1)
            .ok_or("The editor portrait render serial is exhausted.")?;
        let device = &self.state.device;
        let surface = SimPortraitTarget::begin(device, key, receipt, presented, self.portrait_serial)?;
        self.draw_portrait_target(&surface, projection);
        self.portrait_serial = next_serial;

        let device = device.clone();
        let queue = self.state.queue.clone();
        let identity = presented.clone();
        let source_pins = (source_ui && receipt.age.is_some_and(|age|age!=1)
            && receipt.selected_form.as_ref().is_some_and(|form|!form.alternate))
            .then(||receipt.source_pins.clone());
        let busy = self.portrait_busy.clone();
        let (send, receive) = mpsc::sync_channel(1);
        busy.store(true, Ordering::Release);
        let spawned = std::thread::Builder::new().name("external-cas-editor-portrait".into()).spawn(move || {
            struct Release(Arc<AtomicBool>);
            impl Drop for Release {
                fn drop(&mut self) { self.0.store(false, Ordering::Release); }
            }
            let _release = Release(busy);
            let result = surface.complete(&device, &queue, &identity, next_serial)
                .and_then(|frame| {
                    let portrait=source_pins.map(|pins|
                        crate::hub::source_portrait::Portrait::from_render(&frame,identity,pins));
                    portrait_cache::store_verified(&cache_root,frame)?;
                    portrait.transpose()
                });
            let _ = send.send(result);
        });
        if let Err(error) = spawned {
            self.portrait_busy.store(false, Ordering::Release);
            return Err(error.to_string());
        }
        Ok(Some(receive))
    }

    fn draw_portrait_target(&self, surface: &SimPortraitTarget, projection: [[f32; 4]; 4]) {
        let device = &self.state.device;
        let depth = target(device, surface.dimensions(), true).0;
        let camera = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("CAS isolated portrait camera"),
            contents: bytemuck::bytes_of(&CameraUniform { view_projection: projection, eye: [0.; 4] }),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let model = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("CAS isolated portrait bind transform"),
            contents: bytemuck::cast_slice(&IDENTITY),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        // The landmarks and geometry share the prepared bind pose. Animation
        // and user orbit cannot move the crop onto the body.
        let palette = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("CAS isolated portrait rest palette"),
            contents: bytemuck::cast_slice(&[IDENTITY; 256]),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let scene = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("CAS isolated portrait geometry bindings"),
            layout: &self.pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: camera.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: palette.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: model.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: self.lighting_buffer.as_entire_binding() },
            ],
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("CAS editor-only headshot draw"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("CAS isolated headshot"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: surface.view(),
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &depth,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.),
                        store: wgpu::StoreOp::Discard,
                    }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            self.draw_subject(&mut pass, &scene);
        }
        self.state.queue.submit([encoder.finish()]);
    }

    fn draw_subject(&self, pass: &mut wgpu::RenderPass<'_>, scene: &wgpu::BindGroup) {
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, scene, &[]);
        for part in &self.parts {
            if part.color_shift[3] < 1. {
                continue;
            }
            pass.set_bind_group(1, &part.material, &[]);
            pass.set_vertex_buffer(0, part.vertices.slice(..));
            pass.set_vertex_buffer(1, part.ambient_uv.slice(..));
            pass.set_index_buffer(part.indices.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(0..part.count, 0, 0..1);
        }
        // Explicit opacity preview. Full source material-family and
        // per-triangle transparency ordering remain separate fidelity gates.
        pass.set_pipeline(&self.translucent_pipeline);
        for part in &self.parts {
            if part.color_shift[3] >= 1. {
                continue;
            }
            pass.set_bind_group(1, &part.material, &[]);
            pass.set_vertex_buffer(0, part.vertices.slice(..));
            pass.set_vertex_buffer(1, part.ambient_uv.slice(..));
            pass.set_index_buffer(part.indices.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(0..part.count, 0, 0..1);
        }
    }

    pub fn render(&mut self, size: [u32; 2]) -> Result<(), String> {
        let limit = self.state.device.limits().max_texture_dimension_2d;
        let size = size.map(|n| n.clamp(1, limit));
        if size != self.size {
            self.size = size;
            let (color, ui_color) = target(&self.state.device, size, false);
            self.color = color;
            self.ui_color = ui_color.expect("color target has a presentation view");
            self.depth = target(&self.state.device, size, true).0;
            self.state
                .renderer
                .write()
                .update_egui_texture_from_wgpu_texture(
                    &self.state.device,
                    &self.ui_color,
                    wgpu::FilterMode::Linear,
                    self.texture_id,
                );
        }
        let mut camera = self.camera.for_ui(size, self.source_area)?
            .material_uniform(size[0] as f32 / size[1] as f32)?;
        if !self.source_ambient_lighting {
            camera.eye[3] = 0.;
        }
        for column in &mut camera.view_projection {
            column[0] += self.framing_offset * column[3];
        }
        self.state
            .queue
            .write_buffer(&self.camera_buffer, 0, bytemuck::bytes_of(&camera));
        let actor_root = self.camera.actor_root();
        if self.last_actor_root != actor_root {
            self.shadows.invalidate();
            self.last_actor_root = actor_root;
        }
        let model = placed_appearance_matrix(self.model_yaw, self.model_pivot, actor_root);
        self.state
            .queue
            .write_buffer(&self.model_buffer, 0, bytemuck::cast_slice(&model));
        let mut encoder =
            self.state
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("CAS viewport commands"),
                });
        self.shadows.encode(
            &preview_shadow::Inputs {
                device: &self.state.device,
                queue: &self.state.queue,
                camera: &self.camera_buffer,
                scene: &self.scene_binding,
                scene_layout: &self.pipeline.get_bind_group_layout(0),
                materials: &self.material_layout,
                parts: &self.parts,
            },
            &mut encoder,
            self.model_yaw,
        );
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("CAS viewport"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.color,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.105,
                            g: 0.117,
                            b: 0.124,
                            a: 1.,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.depth,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            if self.room_parts.is_empty() {
                pass.set_pipeline(&self.room_pipeline);
                pass.draw(0..3, 0..1);
            } else {
                pass.set_pipeline(&self.source_room_pipeline);
                pass.set_bind_group(0, &self.scene_binding, &[]);
                for part in &self.room_parts {
                    pass.set_bind_group(1, &part.material, &[]);
                    pass.set_vertex_buffer(0, part.vertices.slice(..));
                    pass.set_index_buffer(part.indices.slice(..), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(0..part.count, 0, 0..1);
                }
            }
            self.shadows.draw(&mut pass);
            self.draw_subject(&mut pass, &self.scene_binding);
        }
        self.state.queue.submit([encoder.finish()]);
        self.rendered_frames += 1;
        Ok(())
    }
    /// Actual viewport projection for original world-bound UI controls. The
    /// caller converts the screen fraction through the source stage transform.
    /// Share the GPU's pivot and yaw with scene-bound controls.
    pub(crate) fn model_world(&self, point:[f64;3])->[f64;3] {
        let model = placed_appearance_matrix(self.model_yaw, self.model_pivot, self.camera.actor_root());
        std::array::from_fn(|row| f64::from(model[3][row])+
            (0..3).map(|axis| f64::from(model[axis][row])*point[axis]).sum::<f64>())
    }
    pub(crate) fn project_world(&self,point:[f64;3])->Result<Option<[f64;2]>,String>{
        projected_screen_fraction(self.camera.for_ui(self.size,self.source_area)?,self.framing_offset,point,self.size)
    }
    pub(crate) fn project_world_with_view_offset(&self,point:[f64;3],offset:[f64;3])->Result<Option<[f64;2]>,String>{
        projected_screen_fraction_with_view_offset(self.camera.for_ui(self.size,self.source_area)?,self.framing_offset,point,offset,self.size)
    }
}
impl Drop for Viewport {
    fn drop(&mut self) {
        self.state.renderer.write().free_texture(&self.texture_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a headless native DX12 adapter"]
    fn ambient_preview_draw_uses_uv1_and_preserves_the_legacy_path() {
        use eframe::{egui::epaint::mutex::RwLock, egui_wgpu::{Renderer, RendererOptions, SurfaceConfig}};
        use external_cas_scene::cas_camera::SourceCasCameraProfile;
        use std::{future::Future, task::{Context, Poll, Waker}, time::{Duration, Instant}};

        fn wait<T>(future: impl Future<Output = T>) -> T {
            let mut future = std::pin::pin!(future);
            let mut context = Context::from_waker(Waker::noop());
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                if let Poll::Ready(result) = future.as_mut().poll(&mut context) {
                    return result;
                }
                assert!(Instant::now() < deadline, "Offscreen adapter initialization timed out");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::DX12,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter = wait(instance.request_adapter(&Default::default())).unwrap();
        let (device, queue) = wait(adapter.request_device(&Default::default())).unwrap();
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let renderer = Arc::new(RwLock::new(Renderer::new(&device, format, RendererOptions::default())));
        let mut viewport = Viewport::new(RenderState {
            adapter, instance, device: device.clone(), queue: queue.clone(), target_format: format,
            #[cfg(not(target_arch = "wasm32"))]
            available_adapters: vec![],
            renderer, surface_config: SurfaceConfig::LOW_LATENCY,
        });
        let parts = |ambient_u: [f32; 3]| vec![MeshPart {
            vertices: [[-2., -2., 0.], [2., -2., 0.], [0., 2., 0.]].map(|position| Vertex {
                position, normal: [0., 0., 1.], uv: [0.9, 0.5], joints: [0; 4],
                weights: [1., 0., 0., 0.], tangent: [0.; 3],
            }).to_vec(),
            indices: vec![0, 1, 2], rgba: vec![255; 4].into(), texture_size: [1, 1], normal_map: None,
            ambient_map: Some(PreviewAmbient {
                rgba: vec![0, 0, 0, 0, 0, 0, 0, 255, 0, 0, 0, 128].into(),
                size: [2, 1], levels: 2,
                packed_uv1: ambient_u.map(|u| {
                    external_cas_assets::gpu_vertex::pack_initial_uv([u, 0.5], 1).unwrap()
                }).to_vec(),
            }),
        }];
        let mut packed = [[0f32; 4]; 9];
        packed[0] = [0.25, 0.75, 1., 0.];
        packed[5][3] = 1.;
        packed[6][3] = 1.;
        queue.write_buffer(&viewport.lighting_buffer, 0, bytemuck::cast_slice(&packed));
        let mut channel = |enabled, ambient_u| {
            viewport.set_parts(parts(ambient_u)).unwrap();
            viewport.camera = Camera::from_source_profile(SourceCasCameraProfile {
                target: [0.; 3], distance: 3.95, fov_degrees: 44.,
                orbital_rotation_degrees: 180., pitch_degrees: 0.,
            }).unwrap();
            viewport.source_ambient_lighting = enabled;
            viewport.render([8, 8]).unwrap();
            let readback = device.create_buffer(&wgpu::BufferDescriptor {
                label: None, size: 4, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let mut encoder = device.create_command_encoder(&Default::default());
            encoder.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture: viewport.color.texture(), mip_level: 0,
                    origin: wgpu::Origin3d { x: 4, y: 4, z: 0 }, aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyBufferInfo { buffer: &readback, layout: Default::default() },
                wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            );
            let ticket = queue.submit([encoder.finish()]);
            let (send, receive) = mpsc::sync_channel(1);
            readback.slice(..).map_async(wgpu::MapMode::Read, move |result| { let _ = send.send(result); });
            device.poll(wgpu::PollType::Wait { submission_index: Some(ticket), timeout: Some(Duration::from_secs(10)) }).unwrap();
            receive.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
            readback.slice(..).get_mapped_range().unwrap()[0]
        };
        let legacy = channel(false, [0.1; 3]);
        let dark = channel(true, [0.1; 3]);
        let bright = channel(true, [0.9; 3]);
        let mirrored_bright = channel(true, [-0.9; 3]);
        let seam_bright = channel(true, [-0.9, 0.9, 0.9]);
        if let Some(error) = wait(scope.pop()) {
            panic!("Ambient viewport validation error: {error}");
        }
        assert!(legacy.abs_diff(188) <= 1 && dark.abs_diff(137) <= 1 && bright.abs_diff(225) <= 1,
            "Legacy {legacy}, source UV1 dark {dark}, source UV1 bright {bright}");
        assert_eq!(mirrored_bright, bright, "Authored negative U must reflect before sampling");
        assert_eq!(seam_bright, bright, "Signed UV1 must fold at vertices before interpolation");
    }

    #[test]
    fn wardrobe_yaw_keeps_the_off_origin_pivot_fixed() {
        let mut camera = Camera::default();
        camera.frame([24., -1., 4.], [26., 1., 6.]);
        let pivot = camera.target;
        let homogeneous = [pivot[0], pivot[1], pivot[2], 1.];
        for yaw in [0., 0.4, std::f32::consts::FRAC_PI_2, -std::f32::consts::FRAC_PI_2] {
            let matrix = appearance_matrix(yaw, pivot);
            let resulting: [f32; 4] =
                std::array::from_fn(|r| (0..4).map(|c| matrix[c][r] * homogeneous[c]).sum());
            for (actual, expected) in resulting.into_iter().zip(homogeneous) {
                assert!((actual - expected).abs() < 1e-5);
            }
        }
    }

    #[test]
    fn origin_anchored_model_yaw_retains_the_prior_transform() {
        for yaw in [0.0_f32, 0.4, std::f32::consts::PI] {
            let (s, c) = yaw.sin_cos();
            let old = [
                [c, 0., -s, 0.],
                [0., 1., 0., 0.],
                [s, 0., c, 0.],
                [0., 0., 0., 1.],
            ];
            assert_eq!(
                appearance_matrix(yaw, [0.; 3]).map(|v| v.map(f32::to_bits)),
                old.map(|v| v.map(f32::to_bits))
            );
        }
    }

    #[test]
    #[ignore = "requires the authorized installed CAS room and tuning"]
    fn installed_actor_anchor_matches_qa23_root_without_moving_the_camera() {
        use external_cas_room::{RoomRequest, SourceUiCameraArea::Personality};
        use std::sync::{Arc, atomic::AtomicBool};

        let game = std::env::var_os("EXTERNAL_CAS_CAMERA_GAME_ROOT")
            .expect("explicit authorized installed game root");
        let request = RoomRequest::installed_base(game);
        let cancel = AtomicBool::new(false);
        let mut room = crate::room_view::RoomState::default();
        room.source = Some(Arc::new(external_cas_room::load(&request, &cancel, |_| {}).unwrap()));
        room.tuning = Some(Arc::new(external_cas_room::load_cas_tuning(&request, &cancel, |_| {}).unwrap()));
        let profile = room.default_source_profile(Some(16), Some(1)).unwrap().profile;
        let unplaced = Camera::from_source_profile(profile).unwrap();
        let default = room.source_camera_with_diagnostic_actor_root(Some(16), Some(1), false).unwrap();
        assert!(default.actor_root().is_none());
        let placed = room.source_camera_with_diagnostic_actor_root(Some(16), Some(1), true).unwrap();
        let size = [2560, 1385];
        let aspect = size[0] as f32 / size[1] as f32;
        assert_eq!(unplaced.matrix(aspect).unwrap(), placed.matrix(aspect).unwrap());
        assert_eq!(
            unplaced.for_ui(size, Some(Personality)).unwrap().matrix(aspect).unwrap(),
            placed.for_ui(size, Some(Personality)).unwrap().matrix(aspect).unwrap(),
        );
        assert!(room.source_camera_with_diagnostic_actor_root(Some(32), Some(1), true).unwrap().actor_root().is_none());
        let root = placed.actor_root().unwrap();
        assert_eq!(root[1], 0.);
        let model = placed_appearance_matrix(0., [0.; 3], Some(root));
        let root_world = [model[3][0], model[3][1], model[3][2]].map(f64::from);
        let camera = placed.for_ui(size, Some(Personality)).unwrap();
        let initial = projected_screen_fraction(camera, 0., [0.; 3], size).unwrap().unwrap();
        let corrected = projected_screen_fraction(camera, 0., root_world, size).unwrap().unwrap();
        let native_root_x = 1405.973_451_327_433_6; // QA23 paired frame glyph midpoint.
        let pixel_x = |normalized| normalized * f64::from(size[0]);
        let old_error = (pixel_x(initial[0]) - native_root_x).abs();
        let new_error = (pixel_x(corrected[0]) - native_root_x).abs();
        assert!(old_error > 20. && new_error < 0.15);
        eprintln!("QA23 root X error {old_error:.3}px -> {new_error:.3}px; camera matrix retained, room-local actor root {root:?}");
    }
    #[test]
    fn world_bound_controls_follow_rendered_camera_aspect_and_homogeneous_offset() {
        let source=Camera::from_source_profile(external_cas_scene::cas_camera::SourceCasCameraProfile{
            target:[1.,2.,3.],fov_degrees:50.,distance:4.,orbital_rotation_degrees:90.,pitch_degrees:5.,
        }).unwrap();
        for camera in [Camera::default(),source] {
          let target=camera.target.map(f64::from);
          for size in [[1440,900],[900,1440],[3840,1080]] {
            let right=projected_screen_fraction_with_view_offset(camera,0.,target,[0.15,0.,0.],size).unwrap().unwrap();
            let left=projected_screen_fraction_with_view_offset(camera,0.,target,[-0.15,0.,0.],size).unwrap().unwrap();
            assert!(right[0]>0.5 && left[0]<0.5);
            assert!((right[0]+left[0]-1.).abs()<1e-6);
            let up=projected_screen_fraction_with_view_offset(camera,0.,target,[0.,0.15,0.],size).unwrap().unwrap();
            assert!(up[1]<0.5);
            let point=projected_screen_fraction(camera,0.,target,size).unwrap().unwrap();
            assert!((point[0]-0.5).abs()<1e-6&&(point[1]-0.5).abs()<1e-6);
            let shifted=projected_screen_fraction(camera,0.2,target,size).unwrap().unwrap();
            assert!((shifted[0]-0.6).abs()<1e-6&&(shifted[1]-0.5).abs()<1e-6);
          }
        }
        let camera=Camera::default();let target=camera.target.map(f64::from);
        let behind=[target[0],target[1]+f64::from(camera.distance*camera.pitch.sin()*2.),target[2]+f64::from(camera.distance*camera.pitch.cos()*2.)];
        assert!(projected_screen_fraction(camera,0.,behind,[1440,900]).unwrap().is_none());
        assert!(projected_screen_fraction(camera,0.,[f64::NAN,0.,0.],[1440,900]).is_err());
        assert!(projected_screen_fraction(camera,0.,target,[0,900]).is_err());
    }
    #[test]
    fn original_menu_camera_pan_is_temporary_and_tracks_overlay_projection() {
        use external_cas_room::SourceUiCameraArea::*;
        let camera = Camera { source_cas: true, ..Camera::default() };
        let target=camera.target.map(f64::from);
        for size in [[2560,1385], [1400,840]] {
            let at = |area| {
                let framed=camera.for_ui(size,area).unwrap();
                let point=projected_screen_fraction(framed,0.,target,size).unwrap().unwrap();
                let anchor=projected_screen_fraction_with_view_offset(framed,0.,target,[0.;3],size).unwrap().unwrap();
                assert_eq!(point,anchor);
                point[0]*f64::from(size[0])
            };
            let center=at(None);
            for _ in 0..4 {
                assert!((at(Some(Personality))-center-130.).abs()<0.005);
                assert!((at(Some(ClothingCatalog))-center+125.).abs()<0.005);
                assert_eq!(at(None),center);
            }
        }
        assert!(camera.for_ui([250,800],Some(ClothingCatalog)).is_err());
        assert_eq!(Camera::default().for_ui([2560,1385],Some(Personality)).unwrap().target,camera.target);
    }
    #[test]
    fn frame_projects_center_inside_frustum_and_preserves_depth_order() {
        let mut camera = Camera::default();
        camera.frame([-0.5, -0.2, 0.], [0.5, 0.2, 1.9]);
        for aspect in [0.3, 1., 3.] {
            let matrix = camera.matrix(aspect).unwrap();
            let point = [camera.target[0], camera.target[1], camera.target[2], 1.];
            let clip: [f32; 4] =
                std::array::from_fn(|r| (0..4).map(|c| matrix[c][r] * point[c]).sum());
            assert!(clip[3] > 0.);
            assert!((clip[0] / clip[3]).abs() < 0.0001);
            assert!((clip[1] / clip[3]).abs() < 0.0001);
            assert!((0.0..1.0).contains(&(clip[2] / clip[3])));
        }
    }
    #[test]
    fn original_camera_rows_reach_wgsl_column_layout_and_invalid_source_is_refused() {
        use external_cas_scene::cas_camera::*;
        let profile = SourceCasCameraProfile {
            target: [0.04, 0.9, 0.12],
            fov_degrees: 44.,
            distance: 3.95,
            orbital_rotation_degrees: 177.,
            pitch_degrees: 5.,
        };
        let camera = Camera::from_source_profile(profile).unwrap();
        assert!(camera.source_cas);
        for aspect in [0.3, 1., 16. / 9., 3.] {
            let matrix = camera.matrix(aspect).unwrap();
            let clip: [f32; 4] = std::array::from_fn(|r| {
                (0..4)
                    .map(|c| {
                        matrix[c][r] * [camera.target[0], camera.target[1], camera.target[2], 1.][c]
                    })
                    .sum()
            });
            assert!(clip[3] > 0.);
            assert!((clip[0] / clip[3]).abs() < 1e-5);
            assert!((clip[1] / clip[3]).abs() < 1e-5);
            assert!((0.0..1.0).contains(&(clip[2] / clip[3])));
        }
        assert!(
            Camera::from_source_profile(SourceCasCameraProfile {
                distance: 0.,
                ..profile
            })
            .is_err()
        );
        let mut invalid = camera;
        invalid.fov_degrees = f32::NAN;
        assert!(invalid.matrix(1.).is_err());
    }
}
