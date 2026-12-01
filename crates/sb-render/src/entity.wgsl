// Entities as instanced boxes: each instance is one box standing on its
// feet position (camera-relative), rotated by its yaw.

struct Camera {
    view_proj: mat4x4<f32>,
    origin: vec4<i32>,
    frac_fog: vec4<f32>,
    sky: vec4<f32>,
};

struct EntityBox {
    // xyz: feet position relative to the camera, w: yaw in radians.
    pos_yaw: vec4<f32>,
    // x: width, y: height, z: colour (RGBA8 bits), w: depth (0: the width).
    size_color: vec4<f32>,
};

@group(0) @binding(0) var<uniform> cam: Camera;
@group(0) @binding(1) var<storage, read> boxes: array<EntityBox>;

struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) color: vec3<f32>,
    @location(1) dist: f32,
};

// 36 vertices: 6 faces x 2 triangles, as corner indices of a unit cube
// (bit 0 = x, bit 1 = y, bit 2 = z), counter-clockwise from outside.
const INDEX = array<u32, 36>(
    0u, 4u, 6u, 0u, 6u, 2u,   // -X
    1u, 3u, 7u, 1u, 7u, 5u,   // +X
    0u, 1u, 5u, 0u, 5u, 4u,   // -Y
    2u, 6u, 7u, 2u, 7u, 3u,   // +Y
    0u, 2u, 3u, 0u, 3u, 1u,   // -Z
    4u, 5u, 7u, 4u, 7u, 6u,   // +Z
);
const SHADE = array<f32, 6>(0.78, 0.78, 0.5, 1.0, 0.64, 0.64);

@vertex
fn vs(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> Out {
    let b = boxes[ii];
    let corner = INDEX[vi];
    let unit = vec3<f32>(f32(corner & 1u), f32((corner >> 1u) & 1u), f32((corner >> 2u) & 1u));
    let w = b.size_color.x;
    let d = select(w, b.size_color.w, b.size_color.w > 0.0);
    let local = vec3<f32>((unit.x - 0.5) * w, unit.y * b.size_color.y, (unit.z - 0.5) * d);
    let s = sin(b.pos_yaw.w);
    let c = cos(b.pos_yaw.w);
    let rotated = vec3<f32>(local.x * c - local.z * s, local.y, local.x * s + local.z * c);
    let rel = b.pos_yaw.xyz + rotated;
    var out: Out;
    out.pos = cam.view_proj * vec4(rel, 1.0);
    let rgba = bitcast<u32>(b.size_color.z);
    let base = pow(vec3<f32>(
        f32(rgba & 255u), f32((rgba >> 8u) & 255u), f32((rgba >> 16u) & 255u)
    ) / 255.0, vec3(2.2));
    out.color = base * SHADE[vi / 6u];
    out.dist = length(rel);
    return out;
}

@fragment
fn fs(in: Out) -> @location(0) vec4<f32> {
    let fog = clamp((in.dist - cam.frac_fog.w * 0.6) / (cam.frac_fog.w * 0.4), 0.0, 1.0);
    return vec4(mix(in.color, cam.sky.rgb, fog), 1.0);
}
