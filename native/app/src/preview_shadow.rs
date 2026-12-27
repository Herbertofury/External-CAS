//! Optional geometry-based floor contact shadows for the native editor preview.
//! The installed DropShadow layout and runtime light basis remain separate.

use super::{GpuPart, RoomPart, Vertex};
use std::collections::BTreeMap;
use wgpu::util::DeviceExt;

const MAP_SIDE: u32 = 256;
const MAX_FLOOR_TRIANGLES: usize = 8192;
const MAX_CASTER_TRIANGLES: u64 = 150_000;
const PLANE_TOLERANCE: f32 = 0.003;

const CASTER: &str = r#"
@group(0) @binding(1) var<storage, read> palette: array<mat4x4<f32>>;
@group(0) @binding(2) var<uniform> model: mat4x4<f32>;
@group(1) @binding(0) var diffuse: texture_2d<f32>;
@group(1) @binding(1) var diffuse_sampler: sampler;
@group(1) @binding(2) var<uniform> material: vec4<f32>;
struct ContactShadow {
    origin_scale: vec4<f32>,
    floor_band: vec4<f32>,
}
@group(2) @binding(0) var<uniform> shadow: ContactShadow;
struct Vertex {
    @location(0) position: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) joints: vec4<u32>,
    @location(4) weights: vec4<f32>,
}
struct Projected {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) height: f32,
}
@vertex fn contact(v: Vertex) -> Projected {
    let w = v.weights / dot(v.weights, vec4<f32>(1.0));
    let skin = palette[v.joints.x]*w.x + palette[v.joints.y]*w.y
        + palette[v.joints.z]*w.z + palette[v.joints.w]*w.w;
    let p = (model * skin * vec4<f32>(v.position, 1.0)).xyz;
    // Keep the skinned footprint in world XZ; the native caster basis has
    // not been qualified for this preview. No key vector displaces it.
    let uv = (p.xz-shadow.origin_scale.xy) * shadow.origin_scale.zw;
    return Projected(vec4<f32>(uv.x*2.-1., 1.-uv.y*2., 0., 1.), v.uv, p.y-shadow.floor_band.x);
}
@fragment fn contact_mask(v: Projected) -> @location(0) f32 {
    if v.height < -shadow.floor_band.y || v.height >= shadow.floor_band.z || material.w <= 0. {
        discard;
    }
    // The preview's uploaded diffuse atlas has only its base mip.
    if textureSampleLevel(diffuse, diffuse_sampler, v.uv, 0.).a < 0.5 {
        discard;
    }
    let fade = 1. - smoothstep(0., shadow.floor_band.z, v.height);
    return material.w*fade;
}
"#;

const RECEIVER: &str = r#"
@group(0) @binding(0) var<uniform> camera: mat4x4<f32>;
struct ContactShadow {
    origin_scale: vec4<f32>,
    floor_band: vec4<f32>,
}
@group(0) @binding(1) var<uniform> shadow: ContactShadow;
@group(0) @binding(2) var occupancy: texture_2d<f32>;
@group(0) @binding(3) var occupancy_sampler: sampler;
struct Ground {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}
@vertex fn ground(@location(0) p: vec3<f32>) -> Ground {
    return Ground(camera * vec4<f32>(p, 1.), (p.xz-shadow.origin_scale.xy)*shadow.origin_scale.zw);
}
@fragment fn composite(v: Ground) -> @location(0) vec4<f32> {
    if any(v.uv < vec2<f32>(0.0)) || any(v.uv > vec2<f32>(1.0)) { discard; }
    let contact = textureSampleLevel(occupancy, occupancy_sampler, v.uv, 0.).r;
    let transmittance = 1. - shadow.floor_band.w * contact;
    return vec4<f32>(vec3<f32>(transmittance), 1.);
}
"#;

#[derive(Clone, Copy)]
pub(super) struct Subject {
    center: [f32; 2],
    sole: f32,
    height: f32,
}

impl Subject {
    pub(super) fn new(min: [f32; 3], max: [f32; 3], triangles: u64) -> Option<Self> {
        let height = max[1] - min[1];
        if !(0.05..=5.).contains(&height)
            || !(1..=MAX_CASTER_TRIANGLES).contains(&triangles)
            || min.into_iter().chain(max).any(|v| !v.is_finite())
        {
            return None;
        }
        Some(Self {
            center: [(min[0] + max[0]) * 0.5, (min[2] + max[2]) * 0.5],
            sole: min[1],
            height,
        })
    }
}

/// Retain the preview's installed-light contrast. This only depends on
/// observed color and ambient intensities, independently of the unqualified
/// runtime light-direction basis and native DropShadow caster.
pub(super) fn installed_contact_strength(
    frame: &external_cas_material::cas_lighting::SourceCasLightFrame,
) -> Option<f32> {
    let luma = |color: [f32; 4]| 0.2126 * color[0] + 0.7152 * color[1] + 0.0722 * color[2];
    let keys = [
        luma(frame.light_colors[0]).max(0.),
        luma(frame.light_colors[1]).max(0.),
    ];
    let strongest = keys[0].max(keys[1]);
    let ambient = (frame.ambient_intensity[0] + frame.ambient_intensity[1]) * 0.5;
    let total = ambient + keys[0] + keys[1];
    (total.is_finite() && total > 0. && strongest > 0.).then(|| (strongest / total).clamp(0., 1.))
}

type Triangle = [[f32; 3]; 3];

struct Floor {
    triangles: Vec<Triangle>,
    area: f32,
}

fn cross(a: [f32; 2], b: [f32; 2]) -> f32 {
    a[0] * b[1] - a[1] * b[0]
}

fn triangle_area(v: Triangle) -> f32 {
    cross(
        [v[1][0] - v[0][0], v[1][2] - v[0][2]],
        [v[2][0] - v[0][0], v[2][2] - v[0][2]],
    )
    .abs()
        * 0.5
}

fn floor_candidates(parts: &[RoomPart]) -> Vec<Floor> {
    let mut groups = BTreeMap::<(usize, i32), Floor>::new();
    let mut count = 0;
    for (index, part) in parts
        .iter()
        .enumerate()
        .filter(|(_, part)| part.tint[3] >= 0.95)
    {
        for tri in part.indices.chunks_exact(3) {
            let points =
                [tri[0], tri[1], tri[2]].map(|index| part.vertices[index as usize].position);
            let [a, b, c] = points.map(|point| point[1]);
            let area = triangle_area(points);
            if a.max(b).max(c) - a.min(b).min(c) > PLANE_TOLERANCE
                || !area.is_finite()
                || area < 1e-7
            {
                continue;
            }
            count += 1;
            if count > MAX_FLOOR_TRIANGLES {
                return Vec::new();
            }
            let bin = (((a + b + c) / 3.) / PLANE_TOLERANCE).round() as i32;
            let floor = groups.entry((index, bin)).or_insert_with(|| Floor {
                triangles: Vec::new(),
                area: 0.,
            });
            floor.triangles.push(points);
            floor.area += area;
        }
    }
    groups.into_values().collect()
}

fn floor_under(floors: &[Floor], subject: Subject) -> Option<(usize, f32)> {
    let mut selected: Option<(usize, f32)> = None;
    for (index, floor) in floors.iter().enumerate() {
        let Some(y) = floor
            .triangles
            .iter()
            .find_map(|tri| height_at(*tri, subject.center))
        else {
            continue;
        };
        let offset = (y - subject.sole).abs();
        if offset > (subject.height * 0.1).min(0.14) {
            continue;
        }
        if selected.is_none_or(|(old, old_y)| {
            let old_offset = (old_y - subject.sole).abs();
            offset + PLANE_TOLERANCE < old_offset
                || ((offset - old_offset).abs() <= PLANE_TOLERANCE && floor.area > floors[old].area)
        }) {
            selected = Some((index, y));
        }
    }
    selected
}

fn height_at(v: Triangle, point: [f32; 2]) -> Option<f32> {
    let u = [v[1][0] - v[0][0], v[1][2] - v[0][2]];
    let w = [v[2][0] - v[0][0], v[2][2] - v[0][2]];
    let p = [point[0] - v[0][0], point[1] - v[0][2]];
    let determinant = cross(u, w);
    let a = cross(p, w) / determinant;
    let b = cross(u, p) / determinant;
    if a >= -1e-5 && b >= -1e-5 && a + b <= 1.00001 {
        Some(v[0][1] + a * (v[1][1] - v[0][1]) + b * (v[2][1] - v[0][1]))
    } else {
        None
    }
}

fn parameters(subject: Subject, floor: f32, strength: f32) -> [[f32; 4]; 2] {
    let margin = (subject.height * 0.33).clamp(0.11, 1.25);
    let scale = (2. * margin).recip();
    [
        [
            subject.center[0] - margin,
            subject.center[1] - margin,
            scale,
            scale,
        ],
        [
            floor,
            (subject.height * 0.04).min(0.07),
            (subject.height * 0.075).min(0.14),
            strength,
        ],
    ]
}

#[derive(Default)]
pub(super) struct Shadows {
    floors: Vec<Floor>,
    subject: Option<Subject>,
    loaded_sim: bool,
    strength: Option<f32>,
    gpu: Option<Gpu>,
    floor_dirty: bool,
    selected_floor: Option<(usize, f32)>,
    masked_yaw: Option<u32>,
}

impl Shadows {
    pub(super) fn set_room(&mut self, parts: &[RoomPart]) {
        self.floors = floor_candidates(parts);
        self.floor_dirty = true;
        self.invalidate();
    }

    pub(super) fn set_subject(&mut self, subject: Option<Subject>) {
        self.subject = subject;
        self.loaded_sim = false;
        self.floor_dirty = true;
        self.invalidate();
    }

    pub(super) fn set_loaded_sim(&mut self) {
        self.loaded_sim = true;
    }

    pub(super) fn set_contact_strength(&mut self, strength: Option<f32>) {
        self.strength = strength;
        self.invalidate();
    }

    pub(super) fn invalidate(&mut self) {
        self.masked_yaw = None;
    }

    pub(super) fn encode(
        &mut self,
        viewport: &Inputs<'_>,
        encoder: &mut wgpu::CommandEncoder,
        yaw: f32,
    ) {
        if !self.loaded_sim || !yaw.is_finite() {
            return;
        }
        let (Some(subject), Some(strength)) = (self.subject, self.strength) else {
            return;
        };
        if self.masked_yaw == Some(yaw.to_bits()) {
            return;
        }
        if self.floor_dirty {
            self.selected_floor = floor_under(&self.floors, subject);
            if let Some(gpu) = &mut self.gpu {
                gpu.receiver = None;
            }
            self.floor_dirty = false;
        }
        let Some((index, plane)) = self.selected_floor else {
            return;
        };
        let floor = &self.floors[index];
        let gpu = self.gpu.get_or_insert_with(|| Gpu::new(viewport));
        if gpu.receiver.is_none() {
            let floor_buffer =
                viewport
                    .device
                    .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("Original room planar shadow receiver"),
                        contents: bytemuck::cast_slice(&floor.triangles),
                        usage: wgpu::BufferUsages::VERTEX,
                    });
            gpu.receiver = Some((floor_buffer, floor.triangles.len() as u32 * 3));
        }
        viewport.queue.write_buffer(
            &gpu.params,
            0,
            bytemuck::cast_slice(&parameters(subject, plane, strength)),
        );
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("CAS skinned geometry contact occupancy"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &gpu.mask,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&gpu.contact);
        pass.set_bind_group(0, viewport.scene, &[]);
        pass.set_bind_group(2, &gpu.caster_binding, &[]);
        for part in viewport.parts {
            pass.set_bind_group(1, &part.material, &[]);
            pass.set_vertex_buffer(0, part.vertices.slice(..));
            pass.set_index_buffer(part.indices.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(0..part.count, 0, 0..1);
        }
        self.masked_yaw = Some(yaw.to_bits());
    }

    pub(super) fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        if !self.active() {
            return;
        }
        let Some(gpu) = &self.gpu else { return };
        let Some((receiver, count)) = &gpu.receiver else {
            return;
        };
        pass.set_pipeline(&gpu.composite);
        pass.set_bind_group(0, &gpu.receiver_binding, &[]);
        pass.set_vertex_buffer(0, receiver.slice(..));
        pass.draw(0..*count, 0..1);
    }

    pub(super) fn active(&self) -> bool {
        self.loaded_sim && self.strength.is_some() && self.masked_yaw.is_some()
    }
}

pub(super) struct Inputs<'a> {
    pub device: &'a wgpu::Device,
    pub queue: &'a wgpu::Queue,
    pub camera: &'a wgpu::Buffer,
    pub scene: &'a wgpu::BindGroup,
    pub scene_layout: &'a wgpu::BindGroupLayout,
    pub materials: &'a wgpu::BindGroupLayout,
    pub parts: &'a [GpuPart],
}

struct Gpu {
    params: wgpu::Buffer,
    mask: wgpu::TextureView,
    contact: wgpu::RenderPipeline,
    composite: wgpu::RenderPipeline,
    caster_binding: wgpu::BindGroup,
    receiver_binding: wgpu::BindGroup,
    receiver: Option<(wgpu::Buffer, u32)>,
}

fn uniform(binding: u32, visibility: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

impl Gpu {
    fn new(input: &Inputs<'_>) -> Self {
        let device = input.device;
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("CAS floor shadow parameters"),
            size: 32,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let both = wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT;
        let caster_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("CAS caster parameters"),
            entries: &[uniform(0, both)],
        });
        let receiver_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("CAS floor receiver inputs"),
            entries: &[
                uniform(0, wgpu::ShaderStages::VERTEX),
                uniform(1, both),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("CAS shadow occupancy sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let mask = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("CAS local floor shadow occupancy"),
                size: wgpu::Extent3d {
                    width: MAP_SIDE,
                    height: MAP_SIDE,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::R8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());
        let caster_binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("CAS caster parameters"),
            layout: &caster_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: params.as_entire_binding(),
            }],
        });
        let receiver_binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("CAS floor receiver inputs"),
            layout: &receiver_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: input.camera.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: params.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&mask),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });
        let caster = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("CAS skinned floor projection"),
            source: wgpu::ShaderSource::Wgsl(CASTER.into()),
        });
        let receiver = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("CAS multiplicative floor shadow"),
            source: wgpu::ShaderSource::Wgsl(RECEIVER.into()),
        });
        let casting = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("CAS caster pipeline"),
            bind_group_layouts: &[
                Some(input.scene_layout),
                Some(input.materials),
                Some(&caster_layout),
            ],
            immediate_size: 0,
        });
        let receiving = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("CAS floor receiver pipeline"),
            bind_group_layouts: &[Some(&receiver_layout)],
            immediate_size: 0,
        });
        let caster_vertex = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Vertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x3,
                    offset: std::mem::offset_of!(Vertex, position) as u64,
                    shader_location: 0,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x2,
                    offset: std::mem::offset_of!(Vertex, uv) as u64,
                    shader_location: 2,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Uint16x4,
                    offset: std::mem::offset_of!(Vertex, joints) as u64,
                    shader_location: 3,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: std::mem::offset_of!(Vertex, weights) as u64,
                    shader_location: 4,
                },
            ],
        };
        let maximum = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::One,
            operation: wgpu::BlendOperation::Max,
        };
        let contact = pipeline(
            device,
            &casting,
            &caster,
            "contact",
            "contact_mask",
            &[Some(caster_vertex)],
            wgpu::ColorTargetState {
                format: wgpu::TextureFormat::R8Unorm,
                blend: Some(wgpu::BlendState {
                    color: maximum,
                    alpha: maximum,
                }),
                write_mask: wgpu::ColorWrites::ALL,
            },
            None,
        );
        let composite = pipeline(
            device,
            &receiving,
            &receiver,
            "ground",
            "composite",
            &[Some(wgpu::VertexBufferLayout {
                array_stride: 12,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &wgpu::vertex_attr_array![0 => Float32x3],
            })],
            wgpu::ColorTargetState {
                format: wgpu::TextureFormat::Rgba8UnormSrgb,
                blend: Some(wgpu::BlendState {
                    color: wgpu::BlendComponent {
                        src_factor: wgpu::BlendFactor::Dst,
                        dst_factor: wgpu::BlendFactor::Zero,
                        operation: wgpu::BlendOperation::Add,
                    },
                    alpha: wgpu::BlendComponent::REPLACE,
                }),
                write_mask: wgpu::ColorWrites::RED
                    | wgpu::ColorWrites::GREEN
                    | wgpu::ColorWrites::BLUE,
            },
            Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::LessEqual),
                stencil: Default::default(),
                bias: Default::default(),
            }),
        );
        Self {
            params,
            mask,
            contact,
            composite,
            caster_binding,
            receiver_binding,
            receiver: None,
        }
    }
}

fn pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    vertex: &str,
    fragment: &str,
    buffers: &[Option<wgpu::VertexBufferLayout<'_>>],
    target: wgpu::ColorTargetState,
    depth_stencil: Option<wgpu::DepthStencilState>,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(vertex),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some(vertex),
            buffers,
            compilation_options: Default::default(),
        },
        primitive: wgpu::PrimitiveState {
            cull_mode: None,
            ..Default::default()
        },
        depth_stencil,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(fragment),
            compilation_options: Default::default(),
            targets: &[Some(target)],
        }),
        multiview_mask: None,
        cache: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewport::RoomVertex;
    use external_cas_material::cas_lighting::{
        SourceCasKeyLight, SourceCasLightBasis, SourceCasLightingProfile, SourceCasRimLight,
        source_cas_light_frame,
    };

    fn surface(height: f32, opacity: f32, offset: f32) -> RoomPart {
        RoomPart {
            vertices: [
                [-2., height, -2.],
                [2., height, -2.],
                [2., height, 2.],
                [-2., height, 2.],
            ]
            .into_iter()
            .map(|mut position| {
                position[0] += offset;
                RoomVertex {
                    position,
                    normal: [0., 1., 0.],
                    uv: [0.; 2],
                    color: [1.; 4],
                }
            })
            .collect(),
            indices: vec![0, 1, 2, 0, 2, 3],
            rgba: vec![255; 4],
            texture_size: [1; 2],
            tint: [1., 1., 1., opacity],
        }
    }

    #[test]
    fn shadow_receiver_requires_actual_local_opaque_room_triangles_at_the_soles() {
        let subject = Subject::new([-0.35, 0.015, -0.1], [0.35, 1.8, 0.25], 1000).unwrap();
        let floors = floor_candidates(&[
            surface(0.0, 0.6, 0.), // translucent decorative plane
            surface(0.0, 1., 5.),  // floor patch elsewhere
            surface(0.9, 1., 0.),  // horizontal shelf above the feet
            surface(0.0, 1., 0.),
        ]);
        let (_, height) = floor_under(&floors, subject).unwrap();
        assert_eq!(height, 0.);
        assert!(floor_under(&floor_candidates(&[surface(0., 0.7, 0.)]), subject).is_none());
        assert!(floor_under(&floor_candidates(&[surface(0., 1., 5.)]), subject).is_none());
        assert!(floor_under(&floor_candidates(&[surface(0.8, 1., 0.)]), subject).is_none());
        assert!(Subject::new([-1., 0., -1.], [1., 1.8, 1.], MAX_CASTER_TRIANGLES + 1).is_none());
    }

    fn observed_default() -> SourceCasLightingProfile {
        let key = |height, angle_degrees, intensity| SourceCasKeyLight {
            enable: true,
            height,
            angle_degrees,
            color: [1.; 3],
            intensity,
            specular_intensity: 0.93,
        };
        let rim = SourceCasRimLight {
            enable: false,
            color: [0.; 3],
            intensity: 0.,
            falloff: 1.,
        };
        SourceCasLightingProfile {
            light_base_height: 0.,
            key_lights: [key(1.036, 25., 0.5), key(0.2, -70., 0.24)],
            rim_lights: [rim; 2],
            ambient_min: 0.4,
            ambient_max: 0.6,
        }
    }

    #[test]
    fn shadow_contact_uses_installed_contrast_without_directional_displacement() {
        let preview_basis = SourceCasLightBasis {
            row0: [-1., 0., 0., 0.],
            row2: [0., 0., 1., 0.],
        };
        let reflected_basis = SourceCasLightBasis {
            row0: [1., 0., 0., 0.],
            ..preview_basis
        };
        let normal = source_cas_light_frame(observed_default(), preview_basis).unwrap();
        let reflected = source_cas_light_frame(observed_default(), reflected_basis).unwrap();
        // The incomplete native caster basis can change directional cast
        // handedness. It must never shift the geometry-based contact pass.
        assert_ne!(normal.light_directions, reflected.light_directions);
        let strength = installed_contact_strength(&normal).unwrap();
        assert_eq!(installed_contact_strength(&reflected), Some(strength));
        assert!((strength - 0.4032).abs() < 0.0001);
        let subject = Subject::new([-0.35, 0.015, -0.1], [0.35, 1.8, 0.25], 1000).unwrap();
        let values = parameters(subject, 0., strength);
        let uv = std::array::from_fn::<_, 2, _>(|i| {
            (subject.center[i] - values[0][i]) * values[0][2 + i]
        });
        assert!(uv.into_iter().all(|value| (0.49..=0.51).contains(&value)));
        let mut off = observed_default();
        off.key_lights.iter_mut().for_each(|key| key.enable = false);
        assert!(
            installed_contact_strength(&source_cas_light_frame(off, preview_basis).unwrap())
                .is_none()
        );
    }

    #[test]
    #[ignore = "read-only test against the explicitly selected installed room"]
    fn shadow_installed_room_contains_a_source_floor_receiver() {
        use external_cas_room::RoomRequest;
        use std::sync::atomic::AtomicBool;
        let root = std::env::var_os("EXTERNAL_CAS_SHADOW_ROOM_ROOT").unwrap();
        let scene = external_cas_room::load(
            &RoomRequest::installed_base(std::path::PathBuf::from(root)),
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
        let (parts, _) = crate::room_view::project_room(&scene, &AtomicBool::new(false)).unwrap();
        let candidates = floor_candidates(&parts);
        let standing = Subject::new([-0.35, 0., -0.25], [0.35, 1.8, 0.25], 1000).unwrap();
        let (index, height) = floor_under(&candidates, standing).unwrap_or_else(|| {
            let evidence: Vec<_> = candidates
                .iter()
                .map(|floor| (floor.triangles.len(), floor.triangles[0][0][1], floor.area))
                .collect();
            panic!("No installed floor receiver below a centered Sim. Planes: {evidence:?}");
        });
        println!(
            "{} room meshes, {} floor triangles, source floor y={height}",
            parts.len(),
            candidates[index].triangles.len()
        );
    }

    #[test]
    #[ignore = "headless DX12 validation on the local software adapter"]
    fn shadow_gpu_validates_contact_and_multiplicative_receiver() {
        use std::{
            future::Future,
            sync::Arc,
            task::{Context, Poll, Wake, Waker},
            time::{Duration, Instant},
        };
        struct Park(std::thread::Thread);
        impl Wake for Park {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }
        }
        fn wait<T>(task: impl Future<Output = T>) -> T {
            let mut task = std::pin::pin!(task);
            let waker = Waker::from(Arc::new(Park(std::thread::current())));
            let mut context = Context::from_waker(&waker);
            let limit = Instant::now() + Duration::from_secs(10);
            loop {
                if let Poll::Ready(result) = task.as_mut().poll(&mut context) {
                    return result;
                }
                assert!(
                    Instant::now() < limit,
                    "Headless shadow validation timed out"
                );
                std::thread::park_timeout(Duration::from_millis(30));
            }
        }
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
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let scene_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[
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
                uniform(2, wgpu::ShaderStages::VERTEX),
            ],
        });
        let materials = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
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
                uniform(2, wgpu::ShaderStages::FRAGMENT),
            ],
        });
        let identity = super::super::IDENTITY;
        let camera = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(&[
                [1f32, 0., 0., 0.],
                [0., 0., 0., 0.],
                [0., -1., 0., 0.],
                [0., 0., 0.5, 1.],
            ]),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let model = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(&identity),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let palette = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(&identity),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        });
        let scene = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &scene_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: palette.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: model.as_entire_binding(),
                },
            ],
        });
        let constants = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(&[0f32, 0., 0., 1.]),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let texture = device
            .create_texture_with_data(
                &queue,
                &wgpu::TextureDescriptor {
                    label: None,
                    size: wgpu::Extent3d {
                        width: 1,
                        height: 1,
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
                &[255; 4],
            )
            .create_view(&Default::default());
        let sampler = device.create_sampler(&Default::default());
        let material = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &materials,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&texture),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: constants.as_entire_binding(),
                },
            ],
        });
        // A test-only raised square exercises projection, skinning and the
        // actual multiplicative floor pass without a window or image export.
        let points = [
            [-0.08, 0.015, -0.08],
            [0.08, 0.015, -0.08],
            [0.08, 0.015, 0.08],
            [-0.08, 0.015, 0.08],
        ];
        let vertices = points.map(|position| Vertex {
            position,
            normal: [0., 1., 0.],
            uv: [0.5; 2],
            joints: [0; 4],
            weights: [1., 0., 0., 0.],
            tangent: [0.; 3],
        });
        let parts = [GpuPart {
            color_buffer: constants,
            color_shift: [0., 0., 0., 1.],
            ambient_uv: device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: 32,
                usage: wgpu::BufferUsages::VERTEX,
                mapped_at_creation: false,
            }),
            vertices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: bytemuck::cast_slice(&vertices),
                usage: wgpu::BufferUsages::VERTEX,
            }),
            indices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: bytemuck::cast_slice(&[0_u32, 1, 2, 0, 2, 3]),
                usage: wgpu::BufferUsages::INDEX,
            }),
            count: 6,
            material,
            vertex_count: 4,
        }];
        let inputs = Inputs {
            device: &device,
            queue: &queue,
            camera: &camera,
            scene: &scene,
            scene_layout: &scene_layout,
            materials: &materials,
            parts: &parts,
        };
        let mut test = Shadows::default();
        test.set_room(&[surface(0., 1., 0.)]);
        test.set_subject(Subject::new([-0.3, 0., -0.2], [0.3, 1.8, 0.2], 2));
        test.set_contact_strength(Some(0.4));
        test.set_loaded_sim();
        let mut observe = |delta: f32| {
            let mut bones = identity;
            bones[3][0] = delta;
            queue.write_buffer(&palette, 0, bytemuck::cast_slice(&bones));
            test.invalidate();
            let size = wgpu::Extent3d {
                width: 64,
                height: 64,
                depth_or_array_layers: 1,
            };
            let make_target = |format, usage| {
                device.create_texture(&wgpu::TextureDescriptor {
                    label: None,
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats: &[],
                })
            };
            let image = make_target(
                wgpu::TextureFormat::Rgba8UnormSrgb,
                wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            );
            let view = image.create_view(&Default::default());
            let depth = make_target(
                wgpu::TextureFormat::Depth32Float,
                wgpu::TextureUsages::RENDER_ATTACHMENT,
            )
            .create_view(&Default::default());
            let result = device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: 64 * 256,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let mut commands = device.create_command_encoder(&Default::default());
            test.encode(&inputs, &mut commands, 0.);
            {
                let mut pass = commands.begin_render_pass(&wgpu::RenderPassDescriptor {
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color {
                                r: 0.5,
                                g: 0.5,
                                b: 0.5,
                                a: 1.,
                            }),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &depth,
                        stencil_ops: None,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(1.),
                            store: wgpu::StoreOp::Discard,
                        }),
                    }),
                    ..Default::default()
                });
                test.draw(&mut pass);
            }
            commands.copy_texture_to_buffer(
                image.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &result,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(256),
                        rows_per_image: None,
                    },
                },
                size,
            );
            let submission = queue.submit([commands.finish()]);
            let (sent, received) = std::sync::mpsc::sync_channel(1);
            result.slice(..).map_async(wgpu::MapMode::Read, move |r| {
                let _ = sent.send(r);
            });
            device
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(submission),
                    timeout: Some(Duration::from_secs(5)),
                })
                .unwrap();
            received
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            let bytes = result.slice(..).get_mapped_range().unwrap();
            let observed = [32, 43, 5, 27, 37].map(|column| bytes[32 * 256 + column * 4]);
            drop(bytes);
            result.unmap();
            observed
        };
        let original = observe(0.);
        let translated = observe(0.35);
        if let Some(error) = wait(scope.pop()) {
            panic!("Shadow pipelines must validate on the software adapter: {error}");
        }
        assert!(original[0] + 10 < original[2], "{original:?}");
        assert_eq!(original[1], original[2], "{original:?}");
        assert_eq!(
            original[3], original[2],
            "the former directional tail must be absent"
        );
        assert_eq!(
            original[4], original[2],
            "contact must not grow a rightward tail"
        );
        assert!(translated[1] + 10 < translated[2], "{translated:?}");
        assert_eq!(translated[0], translated[2], "{translated:?}");
    }
}
