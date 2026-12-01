// 2D overlay: instanced rectangles in screen pixels, alpha-blended.

struct Screen {
    size: vec4<f32>,
};

struct Rect {
    // x, y (top-left, pixels), width, height
    xywh: vec4<f32>,
    // x: colour (RGBA8 bits, sRGB)
    color: vec4<u32>,
};

@group(0) @binding(0) var<uniform> screen: Screen;
@group(0) @binding(1) var<storage, read> rects: array<Rect>;

struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) color: vec4<f32>,
};

const CORNERS = array<vec2<f32>, 6>(
    vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(1.0, 1.0),
    vec2(0.0, 0.0), vec2(1.0, 1.0), vec2(0.0, 1.0),
);

@vertex
fn vs(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> Out {
    let r = rects[ii];
    let c = CORNERS[vi];
    let p = r.xywh.xy + c * r.xywh.zw;
    var out: Out;
    out.pos = vec4(p.x / screen.size.x * 2.0 - 1.0, 1.0 - p.y / screen.size.y * 2.0, 0.0, 1.0);
    let rgba = r.color.x;
    let srgb = vec3<f32>(f32(rgba & 255u), f32((rgba >> 8u) & 255u), f32((rgba >> 16u) & 255u)) / 255.0;
    out.color = vec4(pow(srgb, vec3(2.2)), f32(rgba >> 24u) / 255.0);
    return out;
}

@fragment
fn fs(in: Out) -> @location(0) vec4<f32> {
    return in.color;
}
