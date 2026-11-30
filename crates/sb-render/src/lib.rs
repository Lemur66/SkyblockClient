//! SkyblockClient's world renderer.
//!
//! Section meshes ([`sb_mesh::Quad`]s, 8 bytes each) live in one GPU buffer
//! (the arena). Each frame the renderer culls sections against the view
//! frustum, skips each section's face groups that point away from the
//! camera, and draws everything left with one `multi_draw_indirect` call
//! where the GPU supports it (one draw per visible range otherwise). The
//! vertex shader expands each quad into two triangles.

pub mod palette;

use glam::{DVec3, IVec3, Mat4, Vec3, Vec4};
use sb_mesh::Quad;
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
    start: u32,
    /// Quads per face, in [`sb_mesh::FACES`] order (the mesher emits them in that order).
    counts: [u32; 6],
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

struct Arena {
    buffer: wgpu::Buffer,
    ranges: Ranges,
}

fn arena_buffer(device: &wgpu::Device, capacity: u32) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("quad arena"),
        size: u64::from(capacity) * 8,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    })
}

/// What the last frame drew.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameStats {
    pub sections: u32,
    pub sections_visible: u32,
    pub quads: u32,
    pub draws: u32,
}

pub struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    bind_group: wgpu::BindGroup,
    camera: wgpu::Buffer,
    sections_buf: wgpu::Buffer,
    colors: wgpu::Buffer,
    arena: Arena,
    indirect: wgpu::Buffer,
    indirect_capacity: u32,
    multi_draw: bool,
    entries: HashMap<SectionKey, Entry>,
    free_slots: Vec<u16>,
    draws: Vec<wgpu::util::DrawIndirectArgs>,
    depth: Option<(wgpu::TextureView, u32, u32)>,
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

impl Renderer {
    /// `colors`: one RGBA8 per block index ([`palette::colors`]).
    pub fn new(
        device: wgpu::Device,
        queue: wgpu::Queue,
        target: wgpu::TextureFormat,
        colors: &[u32],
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
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("world"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("world"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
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
                // Reverse-Z.
                depth_compare: Some(wgpu::CompareFunction::Greater),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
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
        let colors = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("block colors"),
            contents: bytemuck::cast_slice(if colors.is_empty() { &[0u32] } else { colors }),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let arena = Arena { buffer: arena_buffer(&device, 1 << 20), ranges: Ranges::new(1 << 20) };
        let indirect_capacity = 4096;
        let indirect = indirect_buffer(&device, indirect_capacity);
        let bind_group = bind_group(&device, &layout, &camera, &arena.buffer, &sections_buf, &colors);
        Self {
            device,
            queue,
            pipeline,
            layout,
            bind_group,
            camera,
            sections_buf,
            colors,
            arena,
            indirect,
            indirect_capacity,
            multi_draw,
            entries: HashMap::new(),
            free_slots: (0..MAX_SLOTS as u32).rev().map(|s| s as u16).collect(),
            draws: Vec::new(),
            depth: None,
            sky: [0.62, 0.78, 0.96],
        }
    }

    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    /// Whether frames are drawn with one multi-draw call.
    pub fn uses_multi_draw(&self) -> bool {
        self.multi_draw
    }

    /// Quads currently stored on the GPU.
    pub fn quads_stored(&self) -> u32 {
        self.arena.ranges.used()
    }

    /// Replace a section's mesh (empty `quads` removes it). `origin` is the
    /// section's lowest block corner in world coordinates.
    pub fn set_section(&mut self, key: SectionKey, origin: IVec3, quads: &[Quad]) {
        self.remove_section(key);
        if quads.is_empty() {
            return;
        }
        let Some(slot) = self.free_slots.pop() else { return };
        let len = quads.len() as u32;
        let start = loop {
            if let Some(s) = self.arena.ranges.alloc(len) {
                break s;
            }
            self.grow(len);
        };
        let mut counts = [0u32; 6];
        let mut data: Vec<[u32; 2]> = Vec::with_capacity(quads.len());
        let mut last = 0;
        for q in quads {
            let f = q.face() as usize;
            debug_assert!(f >= last, "quads must be grouped by face");
            last = f;
            counts[f] += 1;
            data.push([q.0 as u32, (q.0 >> 32) as u32 & 0xffff | u32::from(slot) << 16]);
        }
        self.queue.write_buffer(&self.arena.buffer, u64::from(start) * 8, bytemuck::cast_slice(&data));
        self.queue.write_buffer(
            &self.sections_buf,
            u64::from(slot) * 16,
            bytemuck::cast_slice(&[origin.x, origin.y, origin.z, 0]),
        );
        self.entries.insert(key, Entry { slot, origin, start, counts });
    }

    pub fn remove_section(&mut self, key: SectionKey) {
        if let Some(e) = self.entries.remove(&key) {
            self.arena.ranges.release(e.start, e.counts.iter().sum());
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

    /// Double the arena (or more, to fit `need`), copying what it holds.
    fn grow(&mut self, need: u32) {
        let old = self.arena.ranges.capacity;
        let new = (old * 2).max(old + need);
        let buffer = arena_buffer(&self.device, new);
        let mut enc = self.device.create_command_encoder(&Default::default());
        enc.copy_buffer_to_buffer(&self.arena.buffer, 0, &buffer, 0, u64::from(old) * 8);
        self.queue.submit([enc.finish()]);
        self.arena.buffer = buffer;
        self.arena.ranges.extend(new - old);
        self.bind_group =
            bind_group(&self.device, &self.layout, &self.camera, &self.arena.buffer, &self.sections_buf, &self.colors);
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

    /// Draw the world into `target` (`width` x `height`).
    pub fn render(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        width: u32,
        height: u32,
        camera: &Camera,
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

        // Cull, and build the draw list.
        let frustum = Frustum::new(view_proj);
        let fog2 = (camera.fog + 28.0) * (camera.fog + 28.0);
        let mut stats = FrameStats { sections: self.entries.len() as u32, ..Default::default() };
        self.draws.clear();
        for e in self.entries.values() {
            let min = (e.origin - origin).as_vec3() - frac;
            let max = min + Vec3::splat(16.0);
            let center = min + Vec3::splat(8.0);
            if center.length_squared() > fog2 || !frustum.sees(min, max) {
                continue;
            }
            stats.sections_visible += 1;
            // Face groups that can face the camera, which sits at 0. A -X
            // face is seen from smaller x, so only if some -X face plane lies
            // above 0 (max.x > 0); a +X face only if one lies below 0.
            let facing = [max.x > 0.0, min.x < 0.0, max.y > 0.0, min.y < 0.0, max.z > 0.0, min.z < 0.0];
            let mut start = e.start;
            for (f, &visible) in facing.iter().enumerate() {
                let n = e.counts[f];
                if n > 0 && visible {
                    // Extend the previous draw when the ranges touch.
                    match self.draws.last_mut() {
                        Some(d) if d.first_instance + d.instance_count == start => d.instance_count += n,
                        _ => self.draws.push(wgpu::util::DrawIndirectArgs {
                            vertex_count: 6,
                            instance_count: n,
                            first_vertex: 0,
                            first_instance: start,
                        }),
                    }
                    stats.quads += n;
                }
                start += n;
            }
        }
        stats.draws = self.draws.len() as u32;

        if self.multi_draw && !self.draws.is_empty() {
            if self.draws.len() as u32 > self.indirect_capacity {
                self.indirect_capacity = (self.draws.len() as u32).next_power_of_two();
                self.indirect = indirect_buffer(&self.device, self.indirect_capacity);
            }
            let bytes: Vec<u8> = self.draws.iter().flat_map(|d| d.as_bytes().to_vec()).collect();
            self.queue.write_buffer(&self.indirect, 0, &bytes);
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
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind_group, &[]);
        if self.multi_draw {
            if !self.draws.is_empty() {
                pass.multi_draw_indirect(&self.indirect, 0, self.draws.len() as u32);
            }
        } else {
            for d in &self.draws {
                pass.draw(0..6, d.first_instance..d.first_instance + d.instance_count);
            }
        }
        stats
    }
}

/// sRGB to linear (approximate gamma 2.2), for colours given as sRGB.
fn linear(c: f32) -> f32 {
    c.powf(2.2)
}

fn indirect_buffer(device: &wgpu::Device, capacity: u32) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("draws"),
        size: u64::from(capacity) * 16,
        usage: wgpu::BufferUsages::INDIRECT | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    camera: &wgpu::Buffer,
    arena: &wgpu::Buffer,
    sections: &wgpu::Buffer,
    colors: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("world"),
        layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: camera.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: arena.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 2, resource: sections.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 3, resource: colors.as_entire_binding() },
        ],
    })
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
