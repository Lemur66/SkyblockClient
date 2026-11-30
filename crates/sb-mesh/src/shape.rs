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
    Empty,
    /// A full opaque cube: hides any face against it.
    Opaque,
    /// A full cube you can see through (glass, leaves, ice): hides faces of
    /// the same block only.
    Clear,
    /// Water and lava.
    Fluid,
    /// Anything smaller than a full block (stairs, slabs, plants, torches...).
    /// Drawn as a cube for now; never hides neighbours.
    Partial,
}

/// Per-state shape and block index, flattened for the mesher's inner loop.
pub struct Shapes {
    shape: Box<[Shape]>,
    block: Box<[u16]>,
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

fn classify(name: &str) -> Shape {
    let short = name.strip_prefix("minecraft:").unwrap_or(name);
    match short {
        "air" | "cave_air" | "void_air" => return Shape::Empty,
        "water" | "lava" | "bubble_column" => return Shape::Fluid,
        _ => {}
    }
    if CLEAR_NAMES.contains(&short) || CLEAR_SUFFIXES.iter().any(|s| short.ends_with(s)) {
        return Shape::Clear;
    }
    if PARTIAL_NAMES.contains(&short) || PARTIAL_SUFFIXES.iter().any(|s| short.ends_with(s)) {
        return Shape::Partial;
    }
    Shape::Opaque
}

impl Shapes {
    pub fn new(table: &BlockTable) -> Self {
        let block_shapes: Vec<Shape> = table.blocks().iter().map(|b| classify(&b.name)).collect();
        let n = table.state_count();
        let mut shape = Vec::with_capacity(n);
        let mut block = Vec::with_capacity(n);
        for s in 0..n {
            let b = table.block_index(s as StateId).unwrap_or(0);
            block.push(b);
            shape.push(block_shapes[usize::from(b)]);
        }
        Self { shape: shape.into(), block: block.into() }
    }

    #[inline]
    pub fn shape(&self, state: StateId) -> Shape {
        self.shape.get(usize::from(state)).copied().unwrap_or(Shape::Opaque)
    }

    #[inline]
    pub fn block(&self, state: StateId) -> u16 {
        self.block.get(usize::from(state)).copied().unwrap_or(0)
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

/// [`Shapes::face_visible`] on packed cells.
#[inline]
pub fn cell_face_visible(here: u32, next: u32) -> bool {
    const EMPTY: u32 = Shape::Empty as u32;
    const OPAQUE: u32 = Shape::Opaque as u32;
    const CLEAR: u32 = Shape::Clear as u32;
    const FLUID: u32 = Shape::Fluid as u32;
    let (a, b) = (here >> 16, next >> 16);
    if a == EMPTY || b == OPAQUE {
        return false;
    }
    // Glass next to the same glass, water next to water: hidden.
    if (a == CLEAR || a == FLUID) && a == b {
        return here & 0xffff != next & 0xffff;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_common_blocks() {
        for (name, shape) in [
            ("minecraft:air", Shape::Empty),
            ("minecraft:stone", Shape::Opaque),
            ("minecraft:grass_block", Shape::Opaque),
            ("minecraft:oak_log", Shape::Opaque),
            ("minecraft:oak_leaves", Shape::Clear),
            ("minecraft:glass", Shape::Clear),
            ("minecraft:red_stained_glass", Shape::Clear),
            ("minecraft:glass_pane", Shape::Partial),
            ("minecraft:water", Shape::Fluid),
            ("minecraft:oak_stairs", Shape::Partial),
            ("minecraft:stone_slab", Shape::Partial),
            ("minecraft:short_grass", Shape::Partial),
            ("minecraft:torch", Shape::Partial),
            ("minecraft:wall_torch", Shape::Partial),
            ("minecraft:chest", Shape::Partial),
        ] {
            assert_eq!(classify(name), shape, "{name}");
        }
    }
}
