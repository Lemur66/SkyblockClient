//! SkyblockClient's world renderer.
//!
//! Section meshes live in two GPU arenas: greedy quads ([`sb_mesh::Quad`],
//! 8 bytes) and shaped faces ([`sb_mesh::Detail`], 16 bytes). Each frame the
//! renderer culls sections against the view frustum, skips each section's
//! face groups that point away from the camera, and draws: opaque quads,
//! opaque details, then translucent quads and details back to front. Each of
//! those is one `multi_draw_indirect` call where the GPU supports it. The
//! vertex shaders expand quads into triangles (vertex pulling).

pub mod palette;
pub mod ui;

use glam::{DVec3, IVec3, Mat4, Vec3, Vec4};
use sb_mesh::{Detail, SectionMesh};
use sb_world::world::SectionKey;
use std::collections::HashMap;
use wgpu::util::DeviceExt;

pub const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
/// Section slots addressable from a quad (16 bits).
const MAX_SLOTS: usize = 1 << 16;

/// A first-person camera. Yaw 0 looks toward +Z, increasing turns toward -X;
/// positive pitch looks down (Minecraft's conventions).
#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub pos: DVec3,
    pub yaw: f32,
    pub pitch: f32,
    /// Vertical field of view, radians.
    pub fov_y: f32,
    pub aspect: f32,
    /// Fog end, in blocks.
    pub fog: f32,
}

impl Camera {
    pub fn forward(&self) -> Vec3 {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        Vec3::new(-sy * cp, -sp, cy * cp)
    }

    /// Projection times rotation; translation is applied in the shader
    /// (camera-relative positions). Reverse-Z, infinite far plane.
    pub fn view_proj(&self) -> Mat4 {
        let view = Mat4::look_to_rh(Vec3::ZERO, self.forward(), Vec3::Y);
        let proj = Mat4::perspective_infinite_reverse_rh(self.fov_y, self.aspect, 0.05);
        proj * view
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct CameraUniform {
    view_proj: [[f32; 4]; 4],
    origin: [i32; 4],
    frac_fog: [f32; 4],
    sky: [f32; 4],
}

/// The four side planes of the frustum (camera-relative). Behind the camera
/// they exclude each other, so no near plane is needed.
struct Frustum([Vec4; 4]);

impl Frustum {
    fn new(m: Mat4) -> Self {
        let (r0, r1, r3) = (m.row(0), m.row(1), m.row(3));
        Self([r3 + r0, r3 - r0, r3 + r1, r3 - r1])
    }
    /// Whether the box may be visible.
    fn sees(&self, min: Vec3, max: Vec3) -> bool {
        self.0.iter().all(|p| {
            // The box corner furthest along the plane normal.
            let v = Vec3::new(
                if p.x >= 0.0 { max.x } else { min.x },
                if p.y >= 0.0 { max.y } else { min.y },
                if p.z >= 0.0 { max.z } else { min.z },
            );
            p.truncate().dot(v) + p.w >= 0.0
        })
    }
}

struct Entry {
    slot: u16,
    origin: IVec3,
    /// Quad arena: opaque quads by face (counts), then translucent quads.
    quad_start: u32,
    counts: [u32; 6],
    clear: u32,
    /// Detail arena: opaque details, then translucent details.
    detail_start: u32,
    detail: u32,
    detail_clear: u32,
}

/// First-fit allocator over quad indices: free (start, len) ranges, sorted.
#[derive(Debug, PartialEq)]
struct Ranges {
    free: Vec<(u32, u32)>,
    capacity: u32,
}

impl Ranges {
    fn new(capacity: u32) -> Self {
        Self { free: vec![(0, capacity)], capacity }
    }
    fn alloc(&mut self, len: u32) -> Option<u32> {
        let i = self.free.iter().position(|&(_, l)| l >= len)?;
        let (start, l) = self.free[i];
        if l == len {
            self.free.remove(i);
        } else {
            self.free[i] = (start + len, l - len);
        }
        Some(start)
    }
    fn release(&mut self, start: u32, len: u32) {
        let i = self.free.partition_point(|&(s, _)| s < start);
        self.free.insert(i, (start, len));
        // Merge with the following, then the preceding range.
        if i + 1 < self.free.len() && self.free[i].0 + self.free[i].1 == self.free[i + 1].0 {
            self.free[i].1 += self.free[i + 1].1;
            self.free.remove(i + 1);
        }
        if i > 0 && self.free[i - 1].0 + self.free[i - 1].1 == self.free[i].0 {
            self.free[i - 1].1 += self.free[i].1;
            self.free.remove(i);
        }
    }
    /// Add `extra` free space at the end.
    fn extend(&mut self, extra: u32) {
        let old = self.capacity;
        self.capacity += extra;
        self.release(old, extra);
    }
    fn used(&self) -> u32 {
        self.capacity - self.free.iter().map(|&(_, l)| l).sum::<u32>()
    }
}

/// One GPU buffer of fixed-size elements with an allocator.
struct Arena {
    buffer: wgpu::Buffer,
    ranges: Ranges,
    element: u64,
    label: &'static str,
}

impl Arena {
    fn new(device: &wgpu::Device, label: &'static str, element: u64, capacity: u32) -> Self {
        Self { buffer: arena_buffer(device, label, element, capacity), ranges: Ranges::new(capacity), element, label }
    }

    /// Allocate `len` elements, growing (and copying) the buffer if needed.
    /// Returns whether the buffer was replaced.
    fn alloc(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, len: u32) -> (u32, bool) {
        let mut grew = false;
        loop {
            if let Some(s) = self.ranges.alloc(len) {
                return (s, grew);
            }
            let old = self.ranges.capacity;
            let new = (old * 2).max(old + len);
            let buffer = arena_buffer(device, self.label, self.element, new);
            let mut enc = device.create_command_encoder(&Default::default());
            enc.copy_buffer_to_buffer(&self.buffer, 0, &buffer, 0, u64::from(old) * self.element);
            queue.submit([enc.finish()]);
            self.buffer = buffer;
            self.ranges.extend(new - old);
            grew = true;
        }
    }
}

fn arena_buffer(device: &wgpu::Device, label: &str, element: u64, capacity: u32) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: u64::from(capacity) * element,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    })
}

/// An entity to draw: a box standing on `feet`, `yaw` in degrees
/// (Minecraft's convention), colour as RGBA8 bits.
#[derive(Clone, Copy, Debug)]
pub struct EntityBox {
    pub feet: DVec3,
    pub width: f32,
    pub height: f32,
    pub yaw: f32,
    pub color: u32,
    /// Size along Z before turning; 0: the same as `width` (a square base).
    pub depth: f32,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct EntityGpu {
    pos_yaw: [f32; 4],
    size_color: [f32; 4],
}

/// What the last frame drew.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameStats {
    pub sections: u32,
    pub sections_visible: u32,
    /// Quads and details drawn.
    pub quads: u32,
    pub draws: u32,
    pub entities: u32,
}

pub struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    opaque: wgpu::RenderPipeline,
    detail: wgpu::RenderPipeline,
    clear: wgpu::RenderPipeline,
    detail_clear: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    bind_group: wgpu::BindGroup,
    camera: wgpu::Buffer,
    sections_buf: wgpu::Buffer,
    colors: wgpu::Buffer,
    flags: wgpu::Buffer,
    quads: Arena,
    details: Arena,
    indirect: wgpu::Buffer,
    indirect_capacity: u32,
    multi_draw: bool,
    entries: HashMap<SectionKey, Entry>,
    free_slots: Vec<u16>,
    draws: Vec<wgpu::util::DrawIndirectArgs>,
    depth: Option<(wgpu::TextureView, u32, u32)>,
    entity_pipeline: wgpu::RenderPipeline,
    entity_layout: wgpu::BindGroupLayout,
    entity_buffer: wgpu::Buffer,
    entity_capacity: u32,
    entity_group: wgpu::BindGroup,
    /// Sky and fog colour, sRGB.
    pub sky: [f32; 3],
}

/// Features to request: first-instance indirect draws when the adapter has them.
pub fn wanted_features(adapter: &wgpu::Adapter) -> wgpu::Features {
    adapter.features() & wgpu::Features::INDIRECT_FIRST_INSTANCE
}

/// Limits to request: the adapter's own storage-buffer size, so the arena
/// can grow past the default 128 MiB.
pub fn wanted_limits(adapter: &wgpu::Adapter) -> wgpu::Limits {
    let a = adapter.limits();
    wgpu::Limits {
        max_storage_buffer_binding_size: a.max_storage_buffer_binding_size,
        max_buffer_size: a.max_buffer_size,
        ..wgpu::Limits::default()
    }
}

/// Per-block flags for the shaders: bit 0 = fluid (lowered top).
pub fn block_flags(table: &sb_world::BlockTable) -> Vec<u32> {
    table
        .blocks()
        .iter()
        .map(|b| u32::from(matches!(&*b.name, "minecraft:water" | "minecraft:lava")))
        .collect()
}

impl Renderer {
    /// `colors`: one RGBA8 per block index ([`palette::colors`]); `flags`:
    /// one per block index ([`block_flags`]).
    pub fn new(
        device: wgpu::Device,
        queue: wgpu::Queue,
        target: wgpu::TextureFormat,
        colors: &[u32],
        flags: &[u32],
    ) -> Self {
        let multi_draw = device.features().contains(wgpu::Features::INDIRECT_FIRST_INSTANCE);
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("world"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });
        let storage = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::VERTEX,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("world"),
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
                storage(1),
                storage(2),
                storage(3),
                storage(4),
                storage(5),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("world"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = |label: &str, vs: &str, fs: &str, translucent: bool, cull: bool| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(vs),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fs),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: target,
                        blend: translucent.then_some(wgpu::BlendState::ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    front_face: wgpu::FrontFace::Ccw,
                    cull_mode: cull.then_some(wgpu::Face::Back),
                    ..Default::default()
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    // Translucent surfaces test depth but do not write it.
                    depth_write_enabled: Some(!translucent),
                    // Reverse-Z.
                    depth_compare: Some(wgpu::CompareFunction::Greater),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let opaque = pipeline("opaque", "vs_quad", "fs_opaque", false, true);
        let detail = pipeline("detail", "vs_detail", "fs_opaque", false, false);
        let clear = pipeline("clear", "vs_quad", "fs_clear", true, true);
        let detail_clear = pipeline("detail clear", "vs_detail", "fs_clear", true, false);
        let camera = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("camera"),
            size: std::mem::size_of::<CameraUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sections_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("section origins"),
            size: (MAX_SLOTS * 16) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let init = |label, data: &[u32]| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents: bytemuck::cast_slice(if data.is_empty() { &[0u32] } else { data }),
                usage: wgpu::BufferUsages::STORAGE,
            })
        };
        let colors = init("block colors", colors);
        let flags = init("block flags", flags);
        let quads = Arena::new(&device, "quad arena", 8, 1 << 20);
        let details = Arena::new(&device, "detail arena", 16, 1 << 18);
        let indirect_capacity = 4096;
        let indirect = indirect_buffer(&device, indirect_capacity);
        let bind_group = bind_group(&device, &layout, [&camera, &quads.buffer, &sections_buf, &colors, &details.buffer, &flags]);

        // Entities: their own small pipeline and bind group.
        let entity_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("entities"),
            source: wgpu::ShaderSource::Wgsl(include_str!("entity.wgsl").into()),
        });
        let entity_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("entities"),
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
                storage(1),
            ],
        });
        let entity_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("entities"),
            bind_group_layouts: &[Some(&entity_layout)],
            immediate_size: 0,
        });
        let entity_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("entities"),
            layout: Some(&entity_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &entity_shader,
                entry_point: Some("vs"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &entity_shader,
                entry_point: Some("fs"),
                targets: &[Some(wgpu::ColorTargetState { format: target, blend: None, write_mask: wgpu::ColorWrites::ALL })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: Some(wgpu::Face::Back),
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Greater),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let entity_capacity = 1024;
        let entity_buffer = entity_buffer(&device, entity_capacity);
        let entity_group = entity_group(&device, &entity_layout, &camera, &entity_buffer);
        Self {
            device,
            queue,
            opaque,
            detail,
            clear,
            detail_clear,
            layout,
            bind_group,
            camera,
            sections_buf,
            colors,
            flags,
            quads,
            details,
            indirect,
            indirect_capacity,
            multi_draw,
            entries: HashMap::new(),
            free_slots: (0..MAX_SLOTS as u32).rev().map(|s| s as u16).collect(),
            draws: Vec::new(),
            depth: None,
            entity_pipeline,
            entity_layout,
            entity_buffer,
            entity_capacity,
            entity_group,
            sky: [0.62, 0.78, 0.96],
        }
    }

    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    /// Whether frames are drawn with one multi-draw call per pass.
    pub fn uses_multi_draw(&self) -> bool {
        self.multi_draw
    }

    /// Quads and details currently stored on the GPU.
    pub fn quads_stored(&self) -> u32 {
        self.quads.ranges.used() + self.details.ranges.used()
    }

    /// Bytes of mesh data on the GPU.
    pub fn bytes_stored(&self) -> u64 {
        u64::from(self.quads.ranges.used()) * 8 + u64::from(self.details.ranges.used()) * 16
    }

    /// Replace a section's mesh (an empty mesh removes it). `origin` is the
    /// section's lowest block corner in world coordinates.
    pub fn set_section(&mut self, key: SectionKey, origin: IVec3, mesh: &SectionMesh) {
        self.remove_section(key);
        if mesh.is_empty() {
            return;
        }
        let Some(slot) = self.free_slots.pop() else { return };
        let slot_bits = u32::from(slot) << 16;
        let mut counts = [0u32; 6];
        let mut last = 0;
        let mut quad_data: Vec<[u32; 2]> = Vec::with_capacity(mesh.quads.len() + mesh.clear.len());
        for q in &mesh.quads {
            let f = q.face() as usize;
            debug_assert!(f >= last, "quads must be grouped by face");
            last = f;
            counts[f] += 1;
            quad_data.push([q.0 as u32, (q.0 >> 32) as u32 & 0xffff | slot_bits]);
        }
        for q in &mesh.clear {
            quad_data.push([q.0 as u32, (q.0 >> 32) as u32 & 0xffff | slot_bits]);
        }
        let detail_data: Vec<[u32; 4]> = mesh
            .detail
            .iter()
            .chain(&mesh.detail_clear)
            .map(|d: &Detail| [d.0[0], d.0[1], d.0[2], d.0[3] & 0xffff | slot_bits])
            .collect();
        let mut rebind = false;
        let quad_start = if quad_data.is_empty() {
            0
        } else {
            let (s, grew) = self.quads.alloc(&self.device, &self.queue, quad_data.len() as u32);
            rebind |= grew;
            self.queue.write_buffer(&self.quads.buffer, u64::from(s) * 8, bytemuck::cast_slice(&quad_data));
            s
        };
        let detail_start = if detail_data.is_empty() {
            0
        } else {
            let (s, grew) = self.details.alloc(&self.device, &self.queue, detail_data.len() as u32);
            rebind |= grew;
            self.queue.write_buffer(&self.details.buffer, u64::from(s) * 16, bytemuck::cast_slice(&detail_data));
            s
        };
        if rebind {
            self.bind_group = bind_group(
                &self.device,
                &self.layout,
                [&self.camera, &self.quads.buffer, &self.sections_buf, &self.colors, &self.details.buffer, &self.flags],
            );
        }
        self.queue.write_buffer(
            &self.sections_buf,
            u64::from(slot) * 16,
            bytemuck::cast_slice(&[origin.x, origin.y, origin.z, 0]),
        );
        self.entries.insert(key, Entry {
            slot,
            origin,
            quad_start,
            counts,
            clear: mesh.clear.len() as u32,
            detail_start,
            detail: mesh.detail.len() as u32,
            detail_clear: mesh.detail_clear.len() as u32,
        });
    }

    pub fn remove_section(&mut self, key: SectionKey) {
        if let Some(e) = self.entries.remove(&key) {
            let quads = e.counts.iter().sum::<u32>() + e.clear;
            if quads > 0 {
                self.quads.ranges.release(e.quad_start, quads);
            }
            let details = e.detail + e.detail_clear;
            if details > 0 {
                self.details.ranges.release(e.detail_start, details);
            }
            self.free_slots.push(e.slot);
        }
    }

    /// Remove every section of a chunk column.
    pub fn remove_column(&mut self, x: i32, z: i32) {
        let keys: Vec<_> = self.entries.keys().filter(|k| k.x == x && k.z == z).copied().collect();
        for k in keys {
            self.remove_section(k);
        }
    }

    fn depth_view(&mut self, width: u32, height: u32) -> wgpu::TextureView {
        if let Some((view, w, h)) = &self.depth
            && (*w, *h) == (width, height)
        {
            return view.clone();
        }
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("depth"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        self.depth = Some((view.clone(), width, height));
        view
    }

    fn push_draw(draws: &mut Vec<wgpu::util::DrawIndirectArgs>, start: u32, count: u32) {
        if count == 0 {
            return;
        }
        // Extend the previous draw when the ranges touch.
        match draws.last_mut() {
            Some(d) if d.first_instance + d.instance_count == start => d.instance_count += count,
            _ => draws.push(wgpu::util::DrawIndirectArgs {
                vertex_count: 6,
                instance_count: count,
                first_vertex: 0,
                first_instance: start,
            }),
        }
    }

    /// Draw the world into `target` (`width` x `height`).
    pub fn render(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        width: u32,
        height: u32,
        camera: &Camera,
    ) -> FrameStats {
        self.render_with(encoder, target, width, height, camera, &[])
    }

    /// Draw the world and `entities`.
    pub fn render_with(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        width: u32,
        height: u32,
        camera: &Camera,
        entities: &[EntityBox],
    ) -> FrameStats {
        let cam_block = camera.pos.floor();
        let origin = cam_block.as_ivec3();
        let frac = (camera.pos - cam_block).as_vec3();
        let view_proj = camera.view_proj();
        self.queue.write_buffer(
            &self.camera,
            0,
            bytemuck::bytes_of(&CameraUniform {
                view_proj: view_proj.to_cols_array_2d(),
                origin: [origin.x, origin.y, origin.z, 0],
                frac_fog: [frac.x, frac.y, frac.z, camera.fog],
                sky: [linear(self.sky[0]), linear(self.sky[1]), linear(self.sky[2]), 1.0],
            }),
        );

        // Cull, then build the four draw lists: opaque quads, opaque details,
        // translucent quads and translucent details (far to near).
        let frustum = Frustum::new(view_proj);
        let fog2 = (camera.fog + 28.0) * (camera.fog + 28.0);
        let mut stats = FrameStats { sections: self.entries.len() as u32, ..Default::default() };
        let mut visible: Vec<(f32, &Entry)> = Vec::new();
        for e in self.entries.values() {
            let min = (e.origin - origin).as_vec3() - frac;
            let max = min + Vec3::splat(16.0);
            let center = min + Vec3::splat(8.0);
            let d2 = center.length_squared();
            if d2 > fog2 || !frustum.sees(min, max) {
                continue;
            }
            visible.push((d2, e));
        }
        stats.sections_visible = visible.len() as u32;
        self.draws.clear();
        let mut lists = [0usize; 4];
        for &(_, e) in &visible {
            let min = (e.origin - origin).as_vec3() - frac;
            let max = min + Vec3::splat(16.0);
            // Face groups that can face the camera, which sits at 0. A -X
            // face is seen from smaller x, so only if some -X face plane lies
            // above 0 (max.x > 0); a +X face only if one lies below 0.
            let facing = [max.x > 0.0, min.x < 0.0, max.y > 0.0, min.y < 0.0, max.z > 0.0, min.z < 0.0];
            let mut start = e.quad_start;
            for (f, &see) in facing.iter().enumerate() {
                let n = e.counts[f];
                if see {
                    Self::push_draw(&mut self.draws, start, n);
                    stats.quads += n;
                }
                start += n;
            }
        }
        lists[0] = self.draws.len();
        for &(_, e) in &visible {
            Self::push_draw(&mut self.draws, e.detail_start, e.detail);
            stats.quads += e.detail;
        }
        lists[1] = self.draws.len();
        visible.sort_by(|a, b| b.0.total_cmp(&a.0));
        for &(_, e) in &visible {
            let start = e.quad_start + e.counts.iter().sum::<u32>();
            Self::push_draw(&mut self.draws, start, e.clear);
            stats.quads += e.clear;
        }
        lists[2] = self.draws.len();
        for &(_, e) in &visible {
            Self::push_draw(&mut self.draws, e.detail_start + e.detail, e.detail_clear);
            stats.quads += e.detail_clear;
        }
        lists[3] = self.draws.len();
        stats.draws = self.draws.len() as u32;

        if self.multi_draw && !self.draws.is_empty() {
            if self.draws.len() as u32 > self.indirect_capacity {
                self.indirect_capacity = (self.draws.len() as u32).next_power_of_two();
                self.indirect = indirect_buffer(&self.device, self.indirect_capacity);
            }
            let bytes: Vec<u8> = self.draws.iter().flat_map(|d| d.as_bytes().to_vec()).collect();
            self.queue.write_buffer(&self.indirect, 0, &bytes);
        }

        // Entities, camera-relative, within the fog.
        let fog2 = f64::from(camera.fog * camera.fog);
        let gpu_entities: Vec<EntityGpu> = entities
            .iter()
            .filter(|e| (e.feet - camera.pos).length_squared() < fog2)
            .map(|e| {
                let rel = (e.feet - camera.pos).as_vec3();
                // Minecraft yaw: 0 faces +Z, turning toward -X.
                let yaw = -e.yaw.to_radians();
                EntityGpu {
                    pos_yaw: [rel.x, rel.y, rel.z, yaw],
                    size_color: [e.width, e.height, f32::from_bits(e.color), e.depth],
                }
            })
            .collect();
        stats.entities = gpu_entities.len() as u32;
        if !gpu_entities.is_empty() {
            if gpu_entities.len() as u32 > self.entity_capacity {
                self.entity_capacity = (gpu_entities.len() as u32).next_power_of_two();
                self.entity_buffer = entity_buffer(&self.device, self.entity_capacity);
                self.entity_group = entity_group(&self.device, &self.entity_layout, &self.camera, &self.entity_buffer);
            }
            self.queue.write_buffer(&self.entity_buffer, 0, bytemuck::cast_slice(&gpu_entities));
        }

        let depth = self.depth_view(width, height);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("world"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: f64::from(linear(self.sky[0])),
                        g: f64::from(linear(self.sky[1])),
                        b: f64::from(linear(self.sky[2])),
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &depth,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0.0), store: wgpu::StoreOp::Store }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_bind_group(0, &self.bind_group, &[]);
        let pipelines = [&self.opaque, &self.detail, &self.clear, &self.detail_clear];
        let mut from = 0;
        for (i, (pipeline, &to)) in pipelines.iter().zip(&lists).enumerate() {
            // Entities after the opaque world, before anything translucent.
            if i == 2 && !gpu_entities.is_empty() {
                pass.set_pipeline(&self.entity_pipeline);
                pass.set_bind_group(0, &self.entity_group, &[]);
                pass.draw(0..36, 0..gpu_entities.len() as u32);
                pass.set_bind_group(0, &self.bind_group, &[]);
            }
            if to > from {
                pass.set_pipeline(pipeline);
                if self.multi_draw {
                    pass.multi_draw_indirect(&self.indirect, from as u64 * 16, (to - from) as u32);
                } else {
                    for d in &self.draws[from..to] {
                        pass.draw(0..6, d.first_instance..d.first_instance + d.instance_count);
                    }
                }
            }
            from = to;
        }
        stats
    }
}

/// sRGB to linear (approximate gamma 2.2), for colours given as sRGB.
fn linear(c: f32) -> f32 {
    c.powf(2.2)
}

fn entity_buffer(device: &wgpu::Device, capacity: u32) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("entities"),
        size: u64::from(capacity) * std::mem::size_of::<EntityGpu>() as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn entity_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    camera: &wgpu::Buffer,
    entities: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("entities"),
        layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: camera.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: entities.as_entire_binding() },
        ],
    })
}

fn indirect_buffer(device: &wgpu::Device, capacity: u32) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("draws"),
        size: u64::from(capacity) * 16,
        usage: wgpu::BufferUsages::INDIRECT | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn bind_group(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, buffers: [&wgpu::Buffer; 6]) -> wgpu::BindGroup {
    let entries: Vec<_> = buffers
        .iter()
        .enumerate()
        .map(|(i, b)| wgpu::BindGroupEntry { binding: i as u32, resource: b.as_entire_binding() })
        .collect();
    device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("world"), layout, entries: &entries })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frustum_keeps_what_is_ahead_and_drops_what_is_behind() {
        let cam = Camera { pos: DVec3::ZERO, yaw: 0.0, pitch: 0.0, fov_y: 1.2, aspect: 16.0 / 9.0, fog: 200.0 };
        assert!(cam.forward().z > 0.99);
        let f = Frustum::new(cam.view_proj());
        assert!(f.sees(Vec3::new(-1.0, -1.0, 10.0), Vec3::new(1.0, 1.0, 12.0)));
        assert!(!f.sees(Vec3::new(-1.0, -1.0, -12.0), Vec3::new(1.0, 1.0, -10.0)));
        assert!(!f.sees(Vec3::new(100.0, -1.0, 10.0), Vec3::new(102.0, 1.0, 12.0)));
        // A box around the camera is always kept.
        assert!(f.sees(Vec3::splat(-1.0), Vec3::splat(1.0)));
    }

    #[test]
    fn minecraft_yaw_convention() {
        let cam = |yaw: f32, pitch: f32| Camera {
            pos: DVec3::ZERO,
            yaw,
            pitch,
            fov_y: 1.0,
            aspect: 1.0,
            fog: 100.0,
        };
        let f = cam(std::f32::consts::FRAC_PI_2, 0.0).forward();
        assert!(f.x < -0.99, "yaw 90 degrees looks toward -X: {f}");
        assert!(cam(0.0, 0.5).forward().y < 0.0, "positive pitch looks down");
    }

    #[test]
    fn ranges_allocate_free_and_merge() {
        let mut r = Ranges::new(100);
        assert_eq!(r.alloc(10), Some(0));
        assert_eq!(r.alloc(20), Some(10));
        assert_eq!(r.alloc(30), Some(30));
        assert_eq!(r.used(), 60);
        assert_eq!(r.alloc(41), None);
        // Free the middle, then the first: they merge into one range.
        r.release(10, 20);
        r.release(0, 10);
        assert_eq!(r.free, vec![(0, 30), (60, 40)]);
        // Freeing the last merges everything back.
        r.release(30, 30);
        assert_eq!(r, Ranges::new(100));
        r.extend(50);
        assert_eq!(r.free, vec![(0, 150)]);
    }
}
