// World renderer. Greedy quads (8 bytes) and shaped faces (16 bytes) are
// expanded to two triangles each here (vertex pulling). Positions are
// camera-relative so large coordinates keep full float precision.

struct Camera {
    view_proj: mat4x4<f32>,
    // xyz: camera block position (integer part), w: unused.
    origin: vec4<i32>,
    // xyz: fractional camera position, w: fog distance in blocks.
    frac_fog: vec4<f32>,
    sky: vec4<f32>,
};

@group(0) @binding(0) var<uniform> cam: Camera;
@group(0) @binding(1) var<storage, read> quads: array<vec2<u32>>;
@group(0) @binding(2) var<storage, read> sections: array<vec4<i32>>;
@group(0) @binding(3) var<storage, read> colors: array<u32>;
@group(0) @binding(4) var<storage, read> details: array<vec4<u32>>;
// Per block: bit 0 = fluid (its top sits 2/16 below the block's top).
@group(0) @binding(5) var<storage, read> flags: array<u32>;

struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) dist: f32,
};

// Corners of the two triangles in (u, v), counter-clockwise when looking
// against cross(u, v); FLIP is the same corners in the other winding.
const CORNERS = array<vec2<f32>, 6>(
    vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(1.0, 1.0),
    vec2(0.0, 0.0), vec2(1.0, 1.0), vec2(0.0, 1.0),
);
const FLIP = array<vec2<f32>, 6>(
    vec2(0.0, 0.0), vec2(1.0, 1.0), vec2(1.0, 0.0),
    vec2(0.0, 0.0), vec2(0.0, 1.0), vec2(1.0, 1.0),
);
// Light per face: -X, +X, -Y, +Y, -Z, +Z, then the two plant diagonals.
const SHADE = array<f32, 8>(0.78, 0.78, 0.5, 1.0, 0.64, 0.64, 0.85, 0.85);

// Normal axis n, u axis, v axis (see sb_mesh::Face::axes).
fn axes(face: u32) -> vec3<u32> {
    if face >= 4u { return vec3(2u, 0u, 1u); }
    if face >= 2u { return vec3(1u, 0u, 2u); }
    return vec3(0u, 2u, 1u);
}

fn corner(face: u32, vi: u32) -> vec2<f32> {
    // cross(u, v) points along -X, -Y and +Z: flip the faces pointing the
    // other way so every face is counter-clockwise from outside.
    if face == 1u || face == 3u || face == 4u { return FLIP[vi]; }
    return CORNERS[vi];
}

fn finish(slot: u32, local: vec3<f32>, block: u32, face: u32) -> Out {
    let rel_origin = sections[slot].xyz - cam.origin.xyz;
    let rel = vec3<f32>(rel_origin) + local - cam.frac_fog.xyz;
    var out: Out;
    out.pos = cam.view_proj * vec4(rel, 1.0);
    let rgba = colors[block];
    // The palette is sRGB; light in linear space (the target is sRGB).
    let base = pow(vec3<f32>(
        f32(rgba & 255u), f32((rgba >> 8u) & 255u), f32((rgba >> 16u) & 255u)
    ) / 255.0, vec3(2.2));
    out.color = vec4(base * SHADE[face], f32(rgba >> 24u) / 255.0);
    out.dist = length(rel);
    return out;
}

@vertex
fn vs_quad(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> Out {
    let q = quads[ii];
    let lo = q.x;
    let hi = q.y;
    let p = vec3<f32>(f32(lo & 15u), f32((lo >> 4u) & 15u), f32((lo >> 8u) & 15u));
    let w = f32(((lo >> 12u) & 15u) + 1u);
    let h = f32(((lo >> 16u) & 15u) + 1u);
    let face = (lo >> 20u) & 7u;
    let block = hi & 0xffffu;
    let a = axes(face);
    let c = corner(face, vi);
    var local = p;
    if (face & 1u) == 1u { local[a.x] += 1.0; }
    local[a.y] += c.x * w;
    local[a.z] += c.y * h;
    // A fluid's surface: the top face, and the top edge of its sides.
    if (flags[block] & 1u) == 1u && (face == 3u || (a.z == 1u && c.y == 1.0)) {
        local.y -= 0.125;
    }
    return finish(hi >> 16u, local, block, face);
}

@vertex
fn vs_detail(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> Out {
    let d = details[ii];
    let p = vec3<f32>(f32(d.x & 0xffffu), f32(d.x >> 16u), f32(d.y & 0xffffu)) / 32.0;
    let w = f32(d.y >> 16u) / 32.0;
    let h = f32(d.z & 0xffffu) / 32.0;
    let face = (d.z >> 16u) & 7u;
    let block = d.w & 0xffffu;
    var local = p;
    if face < 6u {
        let a = axes(face);
        let c = corner(face, vi);
        local[a.y] += c.x * w;
        local[a.z] += c.y * h;
    } else {
        // Plant diagonals, drawn from both sides (no culling).
        let c = CORNERS[vi];
        local.x += c.x * w;
        local.y += c.y * h;
        if face == 6u { local.z += c.x * w; } else { local.z += w - c.x * w; }
    }
    return finish(d.w >> 16u, local, block, face);
}

fn fogged(in: Out) -> vec3<f32> {
    let fog = clamp((in.dist - cam.frac_fog.w * 0.6) / (cam.frac_fog.w * 0.4), 0.0, 1.0);
    return mix(in.color.rgb, cam.sky.rgb, fog);
}

@fragment
fn fs_opaque(in: Out) -> @location(0) vec4<f32> {
    return vec4(fogged(in), 1.0);
}

@fragment
fn fs_clear(in: Out) -> @location(0) vec4<f32> {
    return vec4(fogged(in), in.color.a);
}
