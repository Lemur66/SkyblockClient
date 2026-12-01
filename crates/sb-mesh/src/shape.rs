//! How each block state is drawn and whether it hides its neighbours' faces.
//!
//! Version 1 decides from the block name. The data generator does not report
//! collision or render shapes, so this is a heuristic, kept in one place so it
//! can be replaced with real shape data later.

use sb_world::{BlockTable, StateId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Shape {
    /// Nothing to draw.
    Empty = 0,
    /// A full opaque cube: hides any face against it.
    Solid = 1,
    /// A full cube drawn opaque that does not hide its neighbours (leaves):
    /// faces against the same block are hidden.
    Cutout = 2,
    /// A full see-through cube (glass, ice): drawn in the translucent pass,
    /// faces against the same block hidden.
    Glass = 3,
    /// Water and lava: translucent, top lowered a little, faces against the
    /// same fluid hidden.
    Fluid = 4,
    /// Anything smaller than a block, drawn from its outline boxes.
    Detail = 5,
    /// Plants: two crossed diagonal quads.
    Cross = 6,
}

impl Shape {
    /// The shape stored in a packed mesher cell.
    #[inline]
    pub fn from_cell(cell: u32) -> Self {
        Self::from_u32(cell >> 16)
    }
    fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Solid,
            2 => Self::Cutout,
            3 => Self::Glass,
            4 => Self::Fluid,
            5 => Self::Detail,
            6 => Self::Cross,
            _ => Self::Empty,
        }
    }
}

/// Per-state shape and block index, flattened for the mesher's inner loop.
pub struct Shapes {
    shape: Box<[Shape]>,
    block: Box<[u16]>,
    /// Per state: index into `boxes` (outline boxes, block-local).
    outline: Box<[u32]>,
    boxes: Vec<Vec<[f32; 6]>>,
    /// Per block index: drawn in the translucent pass.
    translucent: Box<[bool]>,
}

const PARTIAL_SUFFIXES: &[&str] = &[
    "_stairs", "_slab", "_fence", "_fence_gate", "_wall", "_pane", "_door", "_trapdoor", "_button",
    "_pressure_plate", "_sign", "_hanging_sign", "_banner", "_carpet", "_torch", "_sapling", "_flower",
    "_tulip", "_bars", "_rail", "_head", "_skull", "_candle", "_coral", "_coral_fan", "_bed",
    "_mushroom", "_roots", "_sprouts", "_vines", "_vine", "_bush", "_grass", "_fern", "_plant",
    "_pot", "_chain", "_lantern", "_campfire", "_anvil", "_cake", "_shelf", "_lamp_post",
];

const PARTIAL_NAMES: &[&str] = &[
    "torch", "ladder", "lever", "rail", "redstone_wire", "repeater", "comparator", "tripwire",
    "tripwire_hook", "short_grass", "tall_grass", "fern", "large_fern", "dead_bush", "dandelion",
    "poppy", "blue_orchid", "allium", "azure_bluet", "oxeye_daisy", "cornflower",
    "lily_of_the_valley", "wither_rose", "sunflower", "lilac", "rose_bush", "peony", "sugar_cane",
    "kelp", "kelp_plant", "seagrass", "tall_seagrass", "lily_pad", "cactus", "cobweb", "snow",
    "flower_pot", "chest", "trapped_chest", "ender_chest", "enchanting_table", "brewing_stand",
    "cauldron", "hopper", "end_rod", "lightning_rod", "bell", "grindstone", "stonecutter", "lectern",
    "daylight_detector", "conduit", "scaffolding", "bamboo", "sweet_berry_bush", "cocoa", "wheat",
    "carrots", "potatoes", "beetroots", "nether_wart", "melon_stem", "pumpkin_stem", "chorus_plant",
    "chorus_flower", "big_dripleaf", "small_dripleaf", "spore_blossom", "hanging_roots",
    "glow_lichen", "sculk_vein", "pointed_dripstone", "amethyst_cluster", "dirt_path", "farmland",
    "pink_petals", "decorated_pot", "pitcher_plant", "torchflower", "frogspawn", "sea_pickle",
    "turtle_egg", "sniffer_egg", "heavy_core", "end_portal_frame", "barrier", "light",
    "structure_void", "moss_carpet", "leaf_litter", "firefly_bush", "bush", "cactus_flower",
];

const CLEAR_SUFFIXES: &[&str] = &["_glass", "_leaves", "_ice"];
const CLEAR_NAMES: &[&str] = &[
    "glass", "ice", "frosted_ice", "slime_block", "honey_block", "spawner", "trial_spawner", "vault",
    "beacon", "tinted_glass", "mangrove_roots",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OldShape {
    Empty,
    Opaque,
    Clear,
    Fluid,
    Partial,
}

fn classify(name: &str) -> OldShape {
    let short = name.strip_prefix("minecraft:").unwrap_or(name);
    match short {
        "air" | "cave_air" | "void_air" => return OldShape::Empty,
        "water" | "lava" | "bubble_column" => return OldShape::Fluid,
        _ => {}
    }
    if CLEAR_NAMES.contains(&short) || CLEAR_SUFFIXES.iter().any(|s| short.ends_with(s)) {
        return OldShape::Clear;
    }
    if PARTIAL_NAMES.contains(&short) || PARTIAL_SUFFIXES.iter().any(|s| short.ends_with(s)) {
        return OldShape::Partial;
    }
    OldShape::Opaque
}

const TRANSLUCENT_SUFFIXES: &[&str] = &["_glass", "_glass_pane", "_ice"];
const TRANSLUCENT_NAMES: &[&str] = &[
    "glass", "glass_pane", "ice", "frosted_ice", "slime_block", "honey_block", "water", "bubble_column",
];
const INVISIBLE: &[&str] = &["barrier", "light", "structure_void"];
const CROSS_WORDS: &[&str] = &[
    "grass", "fern", "flower", "sapling", "tulip", "bush", "roots", "sprouts", "rose", "daisy", "orchid", "allium",
    "bluet", "poppy", "dandelion", "cornflower", "lily_of_the_valley", "seagrass", "kelp", "sugar_cane", "wheat",
    "carrots", "potatoes", "beetroots", "mushroom", "fungus", "nether_wart", "cobweb", "torchflower", "pitcher",
    "bamboo_sapling", "propagule", "berry", "eyeblossom", "cactus_flower", "short_dry_grass", "tall_dry_grass",
];

fn short(name: &str) -> &str {
    name.strip_prefix("minecraft:").unwrap_or(name)
}

fn is_translucent(name: &str) -> bool {
    let s = short(name);
    TRANSLUCENT_NAMES.contains(&s) || TRANSLUCENT_SUFFIXES.iter().any(|x| s.ends_with(x))
}

fn is_cross(name: &str) -> bool {
    let s = short(name);
    !s.ends_with("_block") && !s.ends_with("_stem") && !s.contains("potted") && CROSS_WORDS.iter().any(|w| s.contains(w))
}

const UNIT: [f32; 6] = [0.0, 0.0, 0.0, 1.0, 1.0, 1.0];

/// Exporter flags (see `tools/exporter`).
pub const FLAG_AIR: u8 = 1;
pub const FLAG_FLUID: u8 = 4;
pub const FLAG_SOLID_RENDER: u8 = 8;

impl Shapes {
    /// From block names only (no exported facts): shaped blocks become cubes.
    pub fn new(table: &BlockTable) -> Self {
        let n = table.state_count();
        let mut shape = Vec::with_capacity(n);
        let mut block = Vec::with_capacity(n);
        for s in 0..n {
            let b = table.block_index(s as StateId).unwrap_or(0);
            let name = &*table.blocks()[usize::from(b)].name;
            block.push(b);
            shape.push(match classify(name) {
                OldShape::Empty => Shape::Empty,
                OldShape::Opaque => Shape::Solid,
                OldShape::Clear if is_translucent(name) => Shape::Glass,
                OldShape::Clear => Shape::Cutout,
                OldShape::Fluid => Shape::Fluid,
                OldShape::Partial => Shape::Cutout,
            });
        }
        Self {
            shape: shape.into(),
            block: block.into(),
            outline: vec![0; n].into(),
            boxes: vec![vec![UNIT]],
            translucent: table.blocks().iter().map(|b| is_translucent(&b.name)).collect(),
        }
    }

    /// From the exporter's facts: `boxes` is every distinct outline shape,
    /// `state(id)` gives a state's flags and outline shape index.
    pub fn from_facts(table: &BlockTable, boxes: &[Vec<[f64; 6]>], state: impl Fn(StateId) -> (u8, usize)) -> Self {
        let n = table.state_count();
        let boxes: Vec<Vec<[f32; 6]>> =
            boxes.iter().map(|bs| bs.iter().map(|b| b.map(|v| v as f32)).collect()).collect();
        let mut shape = Vec::with_capacity(n);
        let mut block = Vec::with_capacity(n);
        let mut outline = Vec::with_capacity(n);
        for s in 0..n {
            let b = table.block_index(s as StateId).unwrap_or(0);
            let name = &*table.blocks()[usize::from(b)].name;
            let (flags, o) = state(s as StateId);
            let o = o.min(boxes.len().saturating_sub(1));
            let shape_boxes = boxes.get(o).map_or(&[][..], Vec::as_slice);
            let sh = match short(name) {
                "water" | "lava" | "bubble_column" => Shape::Fluid,
                n if INVISIBLE.contains(&n) => Shape::Empty,
                _ if flags & FLAG_AIR != 0 || shape_boxes.is_empty() => Shape::Empty,
                _ if flags & FLAG_SOLID_RENDER != 0 => Shape::Solid,
                _ if shape_boxes == [UNIT] && is_translucent(name) => Shape::Glass,
                _ if shape_boxes == [UNIT] => Shape::Cutout,
                _ if is_cross(name) => Shape::Cross,
                _ => Shape::Detail,
            };
            block.push(b);
            shape.push(sh);
            outline.push(o as u32);
        }
        Self {
            shape: shape.into(),
            block: block.into(),
            outline: outline.into(),
            boxes,
            translucent: table.blocks().iter().map(|b| is_translucent(&b.name)).collect(),
        }
    }

    #[inline]
    pub fn shape(&self, state: StateId) -> Shape {
        self.shape.get(usize::from(state)).copied().unwrap_or(Shape::Solid)
    }

    #[inline]
    pub fn block(&self, state: StateId) -> u16 {
        self.block.get(usize::from(state)).copied().unwrap_or(0)
    }

    /// A state's outline boxes, block-local.
    pub fn boxes(&self, state: StateId) -> &[[f32; 6]] {
        let o = self.outline.get(usize::from(state)).copied().unwrap_or(0) as usize;
        self.boxes.get(o).map_or(&[], Vec::as_slice)
    }

    /// Whether a block (by index) is drawn in the translucent pass.
    pub fn translucent(&self, block: u16) -> bool {
        self.translucent.get(usize::from(block)).copied().unwrap_or(false)
    }

    /// Whether the face of `here` toward `next` is drawn.
    #[inline]
    pub fn face_visible(&self, here: StateId, next: StateId) -> bool {
        cell_face_visible(self.cell(here), self.cell(next))
    }

    /// A state as the mesher's packed cell: block index in the low 16 bits,
    /// shape above.
    #[inline]
    pub fn cell(&self, state: StateId) -> u32 {
        u32::from(self.block(state)) | (self.shape(state) as u32) << 16
    }
}

/// [`Shapes::face_visible`] on packed cells, for the greedy kinds (solid,
/// cutout, glass, fluid). Detail and cross blocks are meshed separately.
#[inline]
pub fn cell_face_visible(here: u32, next: u32) -> bool {
    let (a, b) = (Shape::from_u32(here >> 16), Shape::from_u32(next >> 16));
    match a {
        Shape::Empty | Shape::Detail | Shape::Cross => false,
        _ if b == Shape::Solid => false,
        // The same see-through block, or the same fluid, next door: hidden.
        Shape::Cutout | Shape::Glass | Shape::Fluid if a == b && here & 0xffff == next & 0xffff => false,
        // A fluid under or beside a glass block of its own kind is drawn; a
        // solid face behind water is drawn (seen through it).
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_common_blocks() {
        for (name, shape) in [
            ("minecraft:air", OldShape::Empty),
            ("minecraft:stone", OldShape::Opaque),
            ("minecraft:grass_block", OldShape::Opaque),
            ("minecraft:oak_log", OldShape::Opaque),
            ("minecraft:oak_leaves", OldShape::Clear),
            ("minecraft:glass", OldShape::Clear),
            ("minecraft:red_stained_glass", OldShape::Clear),
            ("minecraft:glass_pane", OldShape::Partial),
            ("minecraft:water", OldShape::Fluid),
            ("minecraft:oak_stairs", OldShape::Partial),
            ("minecraft:stone_slab", OldShape::Partial),
            ("minecraft:short_grass", OldShape::Partial),
            ("minecraft:torch", OldShape::Partial),
            ("minecraft:wall_torch", OldShape::Partial),
            ("minecraft:chest", OldShape::Partial),
        ] {
            assert_eq!(classify(name), shape, "{name}");
        }
        assert!(is_cross("minecraft:short_grass") && is_cross("minecraft:poppy") && is_cross("minecraft:oak_sapling"));
        assert!(!is_cross("minecraft:grass_block") && !is_cross("minecraft:potted_poppy") && !is_cross("minecraft:mushroom_stem"));
        assert!(is_translucent("minecraft:water") && is_translucent("minecraft:red_stained_glass_pane"));
        assert!(!is_translucent("minecraft:oak_leaves"));
    }
}
