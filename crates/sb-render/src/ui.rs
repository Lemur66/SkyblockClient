//! The 2D overlay: rectangles and SkyblockClient's own 5x7 pixel font.

/// A rectangle in screen pixels; colour as RGBA8 bits (sRGB, straight alpha).
#[derive(Clone, Copy, Debug)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub color: u32,
}

/// `0xRRGGBB` and an alpha as RGBA8 bits.
pub const fn rgba(rgb: u32, a: u8) -> u32 {
    (rgb >> 16 & 0xff) | (rgb & 0xff00) | (rgb & 0xff) << 16 | (a as u32) << 24
}

/// The font: 95 printable ASCII glyphs, 5 wide and 7 tall.
pub struct Font {
    glyphs: Vec<[u8; 7]>,
}

pub const GLYPH_W: f32 = 5.0;
pub const GLYPH_H: f32 = 7.0;
/// Advance per character, in font pixels.
pub const ADVANCE: f32 = 6.0;

impl Default for Font {
    fn default() -> Self {
        Self::new()
    }
}

impl Font {
    pub fn new() -> Self {
        let mut glyphs = vec![[0u8; 7]; 95];
        for line in include_str!("font.txt").lines() {
            let mut chars = line.chars();
            let Some(c) = chars.next() else { continue };
            let rows: Vec<&str> = line[c.len_utf8() + 1..].split('/').collect();
            let i = (c as usize).wrapping_sub(32);
            if i < 95 && rows.len() == 7 {
                for (r, row) in rows.iter().enumerate() {
                    glyphs[i][r] = row.bytes().fold(0, |acc, b| acc << 1 | u8::from(b == b'#'));
                }
            }
        }
        Self { glyphs }
    }

    /// Width of `s` at `scale` in pixels.
    pub fn width(&self, s: &str, scale: f32) -> f32 {
        s.chars().count() as f32 * ADVANCE * scale
    }

    /// Draw `s` with its top-left at (x, y); returns the width drawn.
    /// Characters outside ASCII draw as a small diamond.
    pub fn text(&self, out: &mut Vec<Rect>, x: f32, y: f32, scale: f32, s: &str, color: u32) -> f32 {
        let mut pen = x;
        for c in s.chars() {
            let glyph = match (c as usize).checked_sub(32) {
                Some(i) if i < 95 => self.glyphs[i],
                _ if c == ' ' => [0; 7],
                _ => [0, 0b00100, 0b01110, 0b11111, 0b01110, 0b00100, 0],
            };
            for (r, bits) in glyph.iter().enumerate() {
                // Merge each row's lit pixels into runs.
                let mut col = 0;
                while col < 5 {
                    if bits >> (4 - col) & 1 == 0 {
                        col += 1;
                        continue;
                    }
                    let start = col;
                    while col < 5 && bits >> (4 - col) & 1 == 1 {
                        col += 1;
                    }
                    out.push(Rect {
                        x: pen + start as f32 * scale,
                        y: y + r as f32 * scale,
                        w: (col - start) as f32 * scale,
                        h: scale,
                        color,
                    });
                }
            }
            pen += ADVANCE * scale;
        }
        pen - x
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct RectGpu {
    xywh: [f32; 4],
    color: [u32; 4],
}

/// Draws [`Rect`]s over a finished frame.
pub struct Overlay {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    screen: wgpu::Buffer,
    buffer: wgpu::Buffer,
    capacity: u32,
    group: wgpu::BindGroup,
}

impl Overlay {
    pub fn new(device: &wgpu::Device, target: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("overlay"),
            source: wgpu::ShaderSource::Wgsl(include_str!("overlay.wgsl").into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("overlay"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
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
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("overlay"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("overlay"),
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
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let screen = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("overlay screen"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let capacity = 4096;
        let buffer = rect_buffer(device, capacity);
        let group = group(device, &layout, &screen, &buffer);
        Self { pipeline, layout, screen, buffer, capacity, group }
    }

    /// Draw `rects` over `target` (keeping what is there).
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        width: u32,
        height: u32,
        rects: &[Rect],
    ) {
        if rects.is_empty() {
            return;
        }
        if rects.len() as u32 > self.capacity {
            self.capacity = (rects.len() as u32).next_power_of_two();
            self.buffer = rect_buffer(device, self.capacity);
            self.group = group(device, &self.layout, &self.screen, &self.buffer);
        }
        let data: Vec<RectGpu> =
            rects.iter().map(|r| RectGpu { xywh: [r.x, r.y, r.w, r.h], color: [r.color, 0, 0, 0] }).collect();
        queue.write_buffer(&self.screen, 0, bytemuck::cast_slice(&[width as f32, height as f32, 0.0, 0.0]));
        queue.write_buffer(&self.buffer, 0, bytemuck::cast_slice(&data));
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("overlay"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.group, &[]);
        pass.draw(0..6, 0..rects.len() as u32);
    }
}

fn rect_buffer(device: &wgpu::Device, capacity: u32) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("overlay rects"),
        size: u64::from(capacity) * std::mem::size_of::<RectGpu>() as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn group(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, screen: &wgpu::Buffer, rects: &wgpu::Buffer) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("overlay"),
        layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: screen.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: rects.as_entire_binding() },
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_printable_character_has_a_glyph() {
        let f = Font::new();
        for c in 33u8..127 {
            assert!(f.glyphs[usize::from(c - 32)].iter().any(|&r| r != 0), "{}", c as char);
        }
        let mut out = Vec::new();
        let w = f.text(&mut out, 0.0, 0.0, 2.0, "Hi", 0xffffffff);
        assert_eq!(w, 24.0);
        assert!(!out.is_empty());
        assert_eq!(rgba(0xff8800, 255), 0xff0088ff);
    }
}
