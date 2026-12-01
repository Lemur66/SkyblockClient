//! Section meshing.
//!
//! Each 16^3 section becomes a list of [`Quad`]s: rectangles of block faces
//! that are visible (not hidden by an opaque neighbour), merged greedily so a
//! flat floor of one block is a single quad. Quads are 8 bytes and carry the
//! block (material) they belong to; the renderer expands them on the GPU.

pub mod shape;

use sb_world::{
    BlockTable, StateId,
    section::{self, SIZE},
    world::{SectionKey, World},
};
pub use shape::{Shape, Shapes};

/// A face smaller than a block, or a plant's diagonal, packed in 16 bytes.
/// Positions and sizes are in 1/32 block, relative to the section origin.
///
/// | word | bits 0-15 | bits 16-31 |
/// |------|-----------|------------|
/// | 0    | x         | y          |
/// | 1    | z         | width (u)  |
/// | 2    | height (v)| face: 0-5 axis faces as [`Face`], 6/7 diagonals |
/// | 3    | block     | (section slot, filled by the renderer) |
///
/// An axis face lies on the plane at its stored coordinate along the
/// normal. Diagonal 6 runs from (x, z) to (x + w, z + w); 7 from (x, z + w)
/// to (x + w, z).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub struct Detail(pub [u32; 4]);

impl Detail {
    pub fn new(pos: [u32; 3], w: u32, h: u32, face: u32, block: u16) -> Self {
        Self([pos[0] | pos[1] << 16, pos[2] | w << 16, h | face << 16, u32::from(block)])
    }
    pub fn face(self) -> u32 {
        self.0[2] >> 16 & 7
    }
    pub fn block(self) -> u16 {
        self.0[3] as u16
    }
}

/// Everything one section draws.
#[derive(Default, Debug)]
pub struct SectionMesh {
    /// Opaque greedy quads, grouped by face in [`FACES`] order.
    pub quads: Vec<Quad>,
    /// Translucent greedy quads (glass, water).
    pub clear: Vec<Quad>,
    /// Opaque shaped faces and plants.
    pub detail: Vec<Detail>,
    /// Translucent shaped faces (glass panes).
    pub detail_clear: Vec<Detail>,
}

impl SectionMesh {
    pub fn is_empty(&self) -> bool {
        self.quads.is_empty() && self.clear.is_empty() && self.detail.is_empty() && self.detail_clear.is_empty()
    }
    pub fn clear(&mut self) {
        self.quads.clear();
        self.clear.clear();
        self.detail.clear();
        self.detail_clear.clear();
    }
    /// Quads and details in total.
    pub fn len(&self) -> usize {
        self.quads.len() + self.clear.len() + self.detail.len() + self.detail_clear.len()
    }
}

/// Padded section: 16^3 plus a one-block border from the neighbours.
pub const P: usize = 18;
pub const PADDED: usize = P * P * P;

#[inline]
fn pidx(x: usize, y: usize, z: usize) -> usize {
    (y * P + z) * P + x
}

/// Face directions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Face {
    NegX = 0,
    PosX = 1,
    NegY = 2,
    PosY = 3,
    NegZ = 4,
    PosZ = 5,
}

pub const FACES: [Face; 6] = [Face::NegX, Face::PosX, Face::NegY, Face::PosY, Face::NegZ, Face::PosZ];

impl Face {
    /// Unit offset of the face's normal.
    pub fn normal(self) -> [i32; 3] {
        match self {
            Face::NegX => [-1, 0, 0],
            Face::PosX => [1, 0, 0],
            Face::NegY => [0, -1, 0],
            Face::PosY => [0, 1, 0],
            Face::NegZ => [0, 0, -1],
            Face::PosZ => [0, 0, 1],
        }
    }
    /// (normal axis, u axis, v axis) as indices into [x, y, z].
    /// X faces span (z, y); Y faces span (x, z); Z faces span (x, y).
    pub fn axes(self) -> (usize, usize, usize) {
        match self {
            Face::NegX | Face::PosX => (0, 2, 1),
            Face::NegY | Face::PosY => (1, 0, 2),
            Face::NegZ | Face::PosZ => (2, 0, 1),
        }
    }
}

/// One merged rectangle of faces, packed into 64 bits:
///
/// | bits  | field                                   |
/// |-------|-----------------------------------------|
/// | 0-3   | x of the first block (0-15)             |
/// | 4-7   | y                                       |
/// | 8-11  | z                                       |
/// | 12-15 | width - 1 along the face's u axis       |
/// | 16-19 | height - 1 along the face's v axis      |
/// | 20-22 | face ([`Face`])                         |
/// | 32-47 | block index (material)                  |
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct Quad(pub u64);

impl Quad {
    pub fn new(pos: [usize; 3], w: usize, h: usize, face: Face, block: u16) -> Self {
        debug_assert!(pos.iter().all(|&p| p < 16) && (1..=16).contains(&w) && (1..=16).contains(&h));
        Self(
            pos[0] as u64
                | (pos[1] as u64) << 4
                | (pos[2] as u64) << 8
                | ((w - 1) as u64) << 12
                | ((h - 1) as u64) << 16
                | (face as u64) << 20
                | u64::from(block) << 32,
        )
    }
    pub fn pos(self) -> [usize; 3] {
        [(self.0 & 15) as usize, (self.0 >> 4 & 15) as usize, (self.0 >> 8 & 15) as usize]
    }
    pub fn size(self) -> (usize, usize) {
        ((self.0 >> 12 & 15) as usize + 1, (self.0 >> 16 & 15) as usize + 1)
    }
    pub fn face(self) -> Face {
        FACES[(self.0 >> 20 & 7) as usize]
    }
    pub fn block(self) -> u16 {
        (self.0 >> 32) as u16
    }
    /// Blocks covered.
    pub fn area(self) -> usize {
        let (w, h) = self.size();
        w * h
    }
}

impl std::fmt::Debug for Quad {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (w, h) = self.size();
        write!(f, "Quad({:?} {:?} {w}x{h} block {})", self.face(), self.pos(), self.block())
    }
}

/// Reusable buffers for meshing one section at a time on one thread.
pub struct Mesher {
    states: Box<[StateId; PADDED]>,
    /// Per padded cell: block index in the low 16 bits, [`Shape`] above.
    cells: Box<[u32; PADDED]>,
    center: Box<[StateId; SIZE]>,
    mask: [u32; 256],
    mask_clear: [u32; 256],
    /// The center section is all air: nothing to draw.
    empty: bool,
}

impl Default for Mesher {
    fn default() -> Self {
        Self {
            states: Box::new([0; PADDED]),
            cells: Box::new([0; PADDED]),
            center: Box::new([0; SIZE]),
            mask: [0; 256],
            mask_clear: [0; 256],
            empty: true,
        }
    }
}

impl Mesher {
    /// Fill the padded buffer for `key` from the world. Missing neighbours
    /// count as air.
    pub fn gather(&mut self, world: &World, key: SectionKey) {
        let s = &mut *self.states;
        s.fill(0);
        self.empty = true;
        let Some(center) = world.section(key) else { return };
        // All-air sections (most of the sky) have nothing to draw. Air is
        // state 0 in every version's registry.
        if center.is_uniform(0) {
            return;
        }
        self.empty = false;
        center.unpack(&mut self.center);
        for y in 0..16 {
            for z in 0..16 {
                let from = section::index(0, y, z);
                let to = pidx(1, y + 1, z + 1);
                s[to..to + 16].copy_from_slice(&self.center[from..from + 16]);
            }
        }
        // The border: the 26 neighbours' outer layers.
        for dy in -1i32..=1 {
            for dz in -1i32..=1 {
                for dx in -1i32..=1 {
                    if (dx, dy, dz) == (0, 0, 0) {
                        continue;
                    }
                    let n = SectionKey { x: key.x + dx, sy: key.sy + dy, z: key.z + dz };
                    let Some(neighbour) = world.section(n) else { continue };
                    let range = |d: i32| match d {
                        -1 => (15usize..16, 0usize),
                        0 => (0..16, 1),
                        _ => (0..1, 17),
                    };
                    let (xs, xo) = range(dx);
                    let (ys, yo) = range(dy);
                    let (zs, zo) = range(dz);
                    for y in ys.clone() {
                        for z in zs.clone() {
                            for x in xs.clone() {
                                let px = if dx == 0 { x + xo } else { xo };
                                let py = if dy == 0 { y + yo } else { yo };
                                let pz = if dz == 0 { z + zo } else { zo };
                                s[pidx(px, py, pz)] = neighbour.get(section::index(x, y, z));
                            }
                        }
                    }
                }
            }
        }
    }

    /// The gathered section as a standalone buffer, to mesh on another
    /// thread with [`Mesher::mesh_from`]. `None` when there is nothing to draw.
    pub fn snapshot(&self) -> Option<Box<[StateId; PADDED]>> {
        (!self.empty).then(|| self.states.clone())
    }

    /// Mesh a buffer made by [`Mesher::snapshot`].
    pub fn mesh_from(&mut self, states: &[StateId; PADDED], shapes: &Shapes, out: &mut SectionMesh) {
        self.states.copy_from_slice(states);
        self.empty = false;
        self.mesh(shapes, out);
    }

    /// Fill the padded buffer directly (tests). `f(x, y, z)` with each of
    /// x, y, z in -1..=16.
    pub fn gather_with(&mut self, f: impl Fn(i32, i32, i32) -> StateId) {
        self.empty = false;
        for y in 0..P {
            for z in 0..P {
                for x in 0..P {
                    self.states[pidx(x, y, z)] = f(x as i32 - 1, y as i32 - 1, z as i32 - 1);
                }
            }
        }
    }

    /// Mesh the gathered section, appending to `out`.
    pub fn mesh(&mut self, shapes: &Shapes, out: &mut SectionMesh) {
        if self.empty {
            return;
        }
        let mut any_detail = false;
        for (cell, &state) in self.cells.iter_mut().zip(self.states.iter()) {
            *cell = shapes.cell(state);
            any_detail |= matches!(Shape::from_cell(*cell), Shape::Detail | Shape::Cross);
        }
        let s = &*self.cells;
        for face in FACES {
            let (n, u, v) = face.axes();
            let normal = face.normal();
            let step = normal[0] + normal[1] * (P * P) as i32 + normal[2] * P as i32;
            for layer in 0..16 {
                // Visible faces in this layer: block index + 1, or 0; opaque
                // and translucent kinds in separate masks.
                let (mut any, mut any_clear) = (false, false);
                for vv in 0..16 {
                    for uu in 0..16 {
                        let mut c = [0usize; 3];
                        c[n] = layer + 1;
                        c[u] = uu + 1;
                        c[v] = vv + 1;
                        let here = pidx(c[0], c[1], c[2]);
                        let cell = s[here];
                        let next = s[(here as i32 + step) as usize];
                        let (mut m, mut mc) = (0, 0);
                        if shape::cell_face_visible(cell, next) {
                            if matches!(Shape::from_cell(cell), Shape::Glass | Shape::Fluid) {
                                any_clear = true;
                                mc = (cell & 0xffff) + 1;
                            } else {
                                any = true;
                                m = (cell & 0xffff) + 1;
                            }
                        }
                        self.mask[vv * 16 + uu] = m;
                        self.mask_clear[vv * 16 + uu] = mc;
                    }
                }
                let quad = |uu: usize, vv: usize, w: usize, h: usize, m: u32| {
                    let mut pos = [0usize; 3];
                    pos[n] = layer;
                    pos[u] = uu;
                    pos[v] = vv;
                    Quad::new(pos, w, h, face, (m - 1) as u16)
                };
                if any {
                    greedy(&mut self.mask, |a, b, c, d, m| out.quads.push(quad(a, b, c, d, m)));
                }
                if any_clear {
                    greedy(&mut self.mask_clear, |a, b, c, d, m| out.clear.push(quad(a, b, c, d, m)));
                }
            }
        }
        if any_detail {
            self.mesh_details(shapes, out);
        }
    }

    /// Shaped blocks from their outline boxes, and plants as crosses.
    fn mesh_details(&self, shapes: &Shapes, out: &mut SectionMesh) {
        let s = &*self.cells;
        for y in 0..16 {
            for z in 0..16 {
                for x in 0..16 {
                    let here = pidx(x + 1, y + 1, z + 1);
                    let cell = s[here];
                    let kind = Shape::from_cell(cell);
                    if !matches!(kind, Shape::Detail | Shape::Cross) {
                        continue;
                    }
                    let block = (cell & 0xffff) as u16;
                    let state = self.states[here];
                    let boxes = shapes.boxes(state);
                    let list = if shapes.translucent(block) { &mut out.detail_clear } else { &mut out.detail };
                    let base = [x as u32 * 32, y as u32 * 32, z as u32 * 32];
                    let q = |v: f32| (v.clamp(0.0, 1.0) * 32.0).round() as u32;
                    if kind == Shape::Cross {
                        let top = boxes.iter().map(|b| b[4]).fold(0.0f32, f32::max).max(0.5);
                        for diagonal in [6, 7] {
                            list.push(Detail::new(base, 32, q(top), diagonal, block));
                        }
                        continue;
                    }
                    for b in boxes {
                        let (min, max) = ([q(b[0]), q(b[1]), q(b[2])], [q(b[3]), q(b[4]), q(b[5])]);
                        for face in FACES {
                            let (n, u, v) = face.axes();
                            let positive = face as u8 & 1 == 1;
                            let plane = if positive { max[n] } else { min[n] };
                            // A face on the block's own boundary is hidden by a
                            // solid neighbour.
                            if plane == if positive { 32 } else { 0 } {
                                let nn = face.normal();
                                let next = s[(here as i32 + nn[0] + nn[1] * (P * P) as i32 + nn[2] * P as i32) as usize];
                                if Shape::from_cell(next) == Shape::Solid {
                                    continue;
                                }
                            }
                            let (w, h) = (max[u] - min[u], max[v] - min[v]);
                            if w == 0 || h == 0 {
                                continue;
                            }
                            let mut pos = [0u32; 3];
                            pos[n] = base[n] + plane;
                            pos[u] = base[u] + min[u];
                            pos[v] = base[v] + min[v];
                            list.push(Detail::new(pos, w, h, face as u32, block));
                        }
                    }
                }
            }
        }
    }
}

/// Merge equal non-zero cells of a 16x16 mask into rectangles, row by row:
/// grow each run along u, then extend it along v while every row matches.
/// Consumes the mask.
fn greedy(mask: &mut [u32; 256], mut emit: impl FnMut(usize, usize, usize, usize, u32)) {
    for v in 0..16 {
        let mut u = 0;
        while u < 16 {
            let m = mask[v * 16 + u];
            if m == 0 {
                u += 1;
                continue;
            }
            let mut w = 1;
            while u + w < 16 && mask[v * 16 + u + w] == m {
                w += 1;
            }
            let mut h = 1;
            'grow: while v + h < 16 {
                for k in 0..w {
                    if mask[(v + h) * 16 + u + k] != m {
                        break 'grow;
                    }
                }
                h += 1;
            }
            for row in v..v + h {
                mask[row * 16 + u..row * 16 + u + w].fill(0);
            }
            emit(u, v, w, h, m);
            u += w;
        }
    }
}

/// Mesh one section of `world` with a fresh mesher (convenience).
pub fn mesh_section(world: &World, shapes: &Shapes, key: SectionKey) -> SectionMesh {
    let mut m = Mesher::default();
    m.gather(world, key);
    let mut out = SectionMesh::default();
    m.mesh(shapes, &mut out);
    out
}

/// Mesh every loaded section of `world` on `threads` worker threads.
/// Sections with no visible faces are left out.
pub fn mesh_all(world: &World, shapes: &Shapes, threads: usize) -> Vec<(SectionKey, SectionMesh)> {
    let keys: Vec<SectionKey> = world
        .columns()
        .flat_map(|((x, z), c)| (0..c.sections.len() as i32).map(move |sy| SectionKey { x, sy, z }))
        .collect();
    if keys.is_empty() {
        return Vec::new();
    }
    let per = keys.len().div_ceil(threads.max(1));
    std::thread::scope(|s| {
        let handles: Vec<_> = keys
            .chunks(per)
            .map(|part| {
                s.spawn(move || {
                    let mut m = Mesher::default();
                    let mut out = Vec::new();
                    for &k in part {
                        m.gather(world, k);
                        let mut mesh = SectionMesh::default();
                        m.mesh(shapes, &mut mesh);
                        if !mesh.is_empty() {
                            out.push((k, mesh));
                        }
                    }
                    out
                })
            })
            .collect();
        handles.into_iter().flat_map(|h| h.join().expect("mesher thread")).collect()
    })
}

/// Shapes for a block table (see [`shape`]).
pub fn shapes(table: &BlockTable) -> Shapes {
    Shapes::new(table)
}

#[cfg(test)]
mod tests;
