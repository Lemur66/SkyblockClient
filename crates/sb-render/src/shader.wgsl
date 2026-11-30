// World renderer: each instance is one 8-byte quad from sb-mesh, expanded
// to two triangles here (vertex pulling). Positions are camera-relative so
// large coordinates keep full float precision.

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

struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) color: vec3<f32>,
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
// Light per face: -X, +X, -Y, +Y, -Z, +Z.
const SHADE = array<f32, 6>(0.78, 0.78, 0.5, 1.0, 0.64, 0.64);

@vertex
fn vs(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> Out {
    let q = quads[ii];
    let lo = q.x;
    let hi = q.y;
    let p = vec3<f32>(f32(lo & 15u), f32((lo >> 4u) & 15u), f32((lo >> 8u) & 15u));
    let w = f32(((lo >> 12u) & 15u) + 1u);
    let h = f32(((lo >> 16u) & 15u) + 1u);
    let face = (lo >> 20u) & 7u;
    let block = hi & 0xffffu;
    let slot = hi >> 16u;

    // Normal axis n, u axis, v axis (see sb_mesh::Face::axes).
    var n = 0u; var u = 2u; var v = 1u;
    if face >= 4u { n = 2u; u = 0u; v = 1u; } else if face >= 2u { n = 1u; u = 0u; v = 2u; }
    // cross(u, v) points along -X, -Y and +Z: flip the winding of the
    // faces that point the other way.
    let flip = face == 1u || face == 3u || face == 4u;
    var c = CORNERS[vi];
    if flip { c = FLIP[vi]; }

    var local = p;
    if (face & 1u) == 1u { local[n] += 1.0; }
    local[u] += c.x * w;
    local[v] += c.y * h;

    let rel_origin = sections[slot].xyz - cam.origin.xyz;
    let rel = vec3<f32>(rel_origin) + local - cam.frac_fog.xyz;

    var out: Out;
    out.pos = cam.view_proj * vec4(rel, 1.0);
    let rgba = colors[block];
    // The palette is sRGB; light in linear space (the target is sRGB).
    let base = pow(vec3<f32>(
        f32(rgba & 255u), f32((rgba >> 8u) & 255u), f32((rgba >> 16u) & 255u)
    ) / 255.0, vec3(2.2));
    out.color = base * SHADE[face];
    out.dist = length(rel);
    return out;
}

@fragment
fn fs(in: Out) -> @location(0) vec4<f32> {
    let fog = clamp((in.dist - cam.frac_fog.w * 0.6) / (cam.frac_fog.w * 0.4), 0.0, 1.0);
    return vec4(mix(in.color, cam.sky.rgb, fog), 1.0);
}
