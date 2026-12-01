//! Block colours: SkyblockClient's own flat-colour look, before textures.
//!
//! Common terrain gets hand-picked colours; everything else gets a muted
//! colour derived from its name, so different blocks stay distinguishable.

use sb_world::BlockTable;

/// RGBA8 packed as `r | g << 8 | b << 16 | a << 24`, one per block index.
/// Alpha below 255 only matters for blocks drawn in the translucent pass.
pub fn colors(table: &BlockTable) -> Vec<u32> {
    table.blocks().iter().map(|b| pack(color(&b.name), alpha(&b.name))).collect()
}

fn pack([r, g, b]: [u8; 3], a: u8) -> u32 {
    u32::from(r) | u32::from(g) << 8 | u32::from(b) << 16 | u32::from(a) << 24
}

fn alpha(name: &str) -> u8 {
    let short = name.strip_prefix("minecraft:").unwrap_or(name);
    match short {
        "water" | "bubble_column" => 150,
        "glass" | "glass_pane" => 70,
        "ice" | "frosted_ice" | "slime_block" | "honey_block" => 190,
        s if s.ends_with("stained_glass") || s.ends_with("stained_glass_pane") => 130,
        _ => 255,
    }
}

const NAMED: &[(&str, [u8; 3])] = &[
    ("grass_block", [104, 168, 72]),
    ("dirt", [134, 96, 67]),
    ("coarse_dirt", [119, 85, 59]),
    ("rooted_dirt", [144, 104, 77]),
    ("podzol", [91, 63, 24]),
    ("mud", [60, 57, 60]),
    ("stone", [125, 125, 125]),
    ("cobblestone", [110, 110, 110]),
    ("deepslate", [80, 80, 86]),
    ("tuff", [108, 109, 102]),
    ("granite", [149, 103, 85]),
    ("diorite", [188, 188, 188]),
    ("andesite", [136, 136, 136]),
    ("bedrock", [50, 50, 50]),
    ("gravel", [130, 124, 122]),
    ("sand", [219, 207, 163]),
    ("sandstone", [216, 203, 155]),
    ("red_sand", [190, 102, 33]),
    ("clay", [160, 166, 179]),
    ("snow_block", [248, 254, 254]),
    ("snow", [248, 254, 254]),
    ("ice", [145, 183, 253]),
    ("packed_ice", [141, 180, 250]),
    ("water", [52, 92, 196]),
    ("lava", [207, 92, 20]),
    ("oak_log", [109, 85, 50]),
    ("spruce_log", [58, 37, 16]),
    ("birch_log", [216, 215, 210]),
    ("jungle_log", [85, 67, 25]),
    ("acacia_log", [103, 96, 86]),
    ("dark_oak_log", [60, 46, 26]),
    ("oak_leaves", [72, 130, 46]),
    ("spruce_leaves", [56, 92, 56]),
    ("birch_leaves", [110, 150, 70]),
    ("jungle_leaves", [60, 140, 30]),
    ("acacia_leaves", [90, 130, 40]),
    ("dark_oak_leaves", [50, 110, 30]),
    ("short_grass", [96, 156, 64]),
    ("tall_grass", [96, 156, 64]),
    ("oak_planks", [162, 130, 78]),
    ("coal_ore", [105, 105, 105]),
    ("iron_ore", [136, 129, 122]),
    ("copper_ore", [124, 125, 120]),
    ("gold_ore", [143, 140, 125]),
    ("diamond_ore", [121, 141, 140]),
    ("glass", [200, 220, 230]),
    ("glass_pane", [200, 220, 230]),
    ("oak_slab", [162, 130, 78]),
    ("oak_stairs", [162, 130, 78]),
    ("oak_fence", [162, 130, 78]),
    ("cobblestone_stairs", [110, 110, 110]),
    ("stone_slab", [125, 125, 125]),
    ("stone_bricks", [122, 121, 122]),
    ("bricks", [150, 97, 83]),
    ("torch", [255, 200, 90]),
    ("wall_torch", [255, 200, 90]),
    ("poppy", [200, 40, 30]),
    ("dandelion", [240, 210, 40]),
    ("fern", [88, 140, 60]),
    ("seagrass", [50, 130, 70]),
    ("kelp", [70, 120, 40]),
    ("kelp_plant", [70, 120, 40]),
    ("sugar_cane", [140, 180, 90]),
    ("lily_pad", [40, 120, 40]),
];

fn color(name: &str) -> [u8; 3] {
    let short = name.strip_prefix("minecraft:").unwrap_or(name);
    if let Some((_, c)) = NAMED.iter().find(|(n, _)| *n == short) {
        return *c;
    }
    // Derived: hue from a hash of the name, muted saturation.
    let mut h: u32 = 2166136261;
    for b in short.bytes() {
        h = (h ^ u32::from(b)).wrapping_mul(16777619);
    }
    let hue = (h % 360) as f32;
    let light = 0.45 + ((h >> 9) % 20) as f32 / 100.0;
    hsl(hue, 0.35, light)
}

fn hsl(h: f32, s: f32, l: f32) -> [u8; 3] {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = l - c / 2.0;
    let (r, g, b) = match h as u32 / 60 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    [((r + m) * 255.0) as u8, ((g + m) * 255.0) as u8, ((b + m) * 255.0) as u8]
}

/// An entity's colour by type name, RGBA8 bits: players blue, hostile mobs
/// red, passive animals green, villagers and NPC-likes tan, items yellow,
/// everything else grey.
pub fn entity_color(name: &str) -> u32 {
    let short = name.strip_prefix("minecraft:").unwrap_or(name);
    const HOSTILE: &[&str] = &[
        "zombie", "skeleton", "creeper", "spider", "enderman", "witch", "slime", "blaze", "ghast", "wither",
        "phantom", "drowned", "husk", "stray", "pillager", "vindicator", "evoker", "ravager", "silverfish",
        "endermite", "guardian", "shulker", "hoglin", "piglin", "zoglin", "magma_cube", "vex", "warden", "breeze",
        "bogged", "creaking", "cave_spider", "zombified_piglin", "elder_guardian", "wither_skeleton", "parched",
    ];
    const PASSIVE: &[&str] = &[
        "cow", "pig", "sheep", "chicken", "horse", "donkey", "mule", "rabbit", "wolf", "cat", "fox", "bee",
        "goat", "llama", "panda", "parrot", "turtle", "axolotl", "frog", "camel", "sniffer", "armadillo", "ocelot",
        "mooshroom", "polar_bear", "dolphin", "squid", "glow_squid", "cod", "salmon", "tropical_fish", "bat",
        "strider", "allay", "happy_ghast", "nautilus",
    ];
    let rgb = match short {
        "player" => [70, 120, 220],
        "villager" | "wandering_trader" => [190, 150, 110],
        "armor_stand" => [200, 180, 140],
        "item" | "experience_orb" => [240, 210, 60],
        s if HOSTILE.contains(&s) => [200, 60, 50],
        s if PASSIVE.contains(&s) => [90, 180, 90],
        _ => [150, 150, 150],
    };
    pack(rgb, 255)
}
