use super::*;

const AIR: StateId = 0;
const STONE: StateId = 1;
const DIRT: StateId = 2;
const GLASS: StateId = 3;
const TORCH: StateId = 4;

fn table() -> BlockTable {
    BlockTable::from_blocks_json(
        br#"{
        "minecraft:air": {"states": [{"default": true, "id": 0}]},
        "minecraft:stone": {"states": [{"default": true, "id": 1}]},
        "minecraft:dirt": {"states": [{"default": true, "id": 2}]},
        "minecraft:glass": {"states": [{"default": true, "id": 3}]},
        "minecraft:torch": {"states": [{"default": true, "id": 4}]}
    }"#,
    )
    .unwrap()
}

/// Greedy quads, opaque then translucent, with name-only shapes.
fn mesh(f: impl Fn(i32, i32, i32) -> StateId) -> Vec<Quad> {
    let shapes = Shapes::new(&table());
    let mut m = Mesher::default();
    m.gather_with(f);
    let mut out = SectionMesh::default();
    m.mesh(&shapes, &mut out);
    out.quads.into_iter().chain(out.clear).collect()
}

/// Shapes from exporter-style facts: air, stone (solid), glass (cube, not
/// solid), a bottom slab, short grass (plant) and water.
fn fact_shapes() -> (BlockTable, Shapes) {
    let t = BlockTable::from_blocks_json(
        br#"{
        "minecraft:air": {"states": [{"default": true, "id": 0}]},
        "minecraft:stone": {"states": [{"default": true, "id": 1}]},
        "minecraft:glass": {"states": [{"default": true, "id": 2}]},
        "minecraft:stone_slab": {"states": [{"default": true, "id": 3}]},
        "minecraft:short_grass": {"states": [{"default": true, "id": 4}]},
        "minecraft:water": {"states": [{"default": true, "id": 5}]}
    }"#,
    )
    .unwrap();
    let boxes = vec![
        vec![],
        vec![[0.0, 0.0, 0.0, 1.0, 1.0, 1.0]],
        vec![[0.0, 0.0, 0.0, 1.0, 0.5, 1.0]],
        vec![[0.125, 0.0, 0.125, 0.875, 0.8125, 0.875]],
    ];
    let shapes = Shapes::from_facts(&t, &boxes, |s| match s {
        0 => (shape::FLAG_AIR, 0),
        1 => (shape::FLAG_SOLID_RENDER | 2, 1),
        2 => (0, 1),
        3 => (2, 2),
        4 => (0, 3),
        _ => (shape::FLAG_FLUID, 0),
    });
    (t, shapes)
}

fn mesh_facts(f: impl Fn(i32, i32, i32) -> StateId) -> SectionMesh {
    let (_, shapes) = fact_shapes();
    let mut m = Mesher::default();
    m.gather_with(f);
    let mut out = SectionMesh::default();
    m.mesh(&shapes, &mut out);
    out
}

#[test]
fn facts_classify_shapes() {
    let (_, s) = fact_shapes();
    assert_eq!([0, 1, 2, 3, 4, 5].map(|i| s.shape(i)), [
        Shape::Empty,
        Shape::Solid,
        Shape::Glass,
        Shape::Detail,
        Shape::Cross,
        Shape::Fluid
    ]);
}

#[test]
fn a_slab_is_drawn_from_its_box() {
    // A slab on stone: its bottom face is hidden by the stone, its top is a
    // half-height face, its sides half as tall.
    let out = mesh_facts(|x, y, z| match (x, y, z) {
        (4, 4, 4) => 3,
        (4, 3, 4) => 1,
        _ => 0,
    });
    let slab: Vec<_> = out.detail.iter().filter(|d| d.block() == 3).collect();
    assert_eq!(slab.len(), 5, "{slab:?}");
    let top = slab.iter().find(|d| d.face() == Face::PosY as u32).unwrap();
    // Plane at y = 4 + 0.5 blocks = 144/32; 32x32 (a full block wide).
    assert_eq!(top.0, [4 * 32 | 144 << 16, 4 * 32 | 32 << 16, 32 | 3 << 16, 3]);
    let side = slab.iter().find(|d| d.face() == Face::NegX as u32).unwrap();
    assert_eq!(side.0[2] & 0xffff, 16, "half a block tall");
}

#[test]
fn plants_are_crosses_and_glass_and_water_are_translucent() {
    let out = mesh_facts(|x, y, z| match (x, y, z) {
        (1, 1, 1) => 4,
        (3, 1, 1) => 2,
        (5, 1, 1) | (6, 1, 1) => 5,
        _ => 0,
    });
    let cross: Vec<_> = out.detail.iter().filter(|d| d.block() == 4).map(|d| d.face()).collect();
    assert_eq!(cross, [6, 7]);
    assert!(out.quads.is_empty(), "no opaque cubes");
    assert_eq!(out.clear.iter().filter(|q| q.block() == 2).count(), 6);
    // Two water blocks side by side: the face between them is hidden, the
    // rest merge into 6 quads.
    assert_eq!(out.clear.iter().filter(|q| q.block() == 5).count(), 6);
}

#[test]
fn solid_faces_behind_water_are_drawn() {
    let out = mesh_facts(|x, y, z| match (x, y, z) {
        (1, 1, 1) => 1,
        (2, 1, 1) => 5,
        _ => 0,
    });
    assert!(out.quads.iter().any(|q| q.block() == 1 && q.face() == Face::PosX));
    assert!(!out.clear.iter().any(|q| q.block() == 5 && q.face() == Face::NegX), "water hides nothing but its face against stone goes");
}

fn inside(x: i32, y: i32, z: i32) -> bool {
    (0..16).contains(&x) && (0..16).contains(&y) && (0..16).contains(&z)
}

#[test]
fn quads_pack_and_unpack() {
    let q = Quad::new([3, 15, 7], 16, 2, Face::PosZ, 1234);
    assert_eq!((q.pos(), q.size(), q.face(), q.block()), ([3, 15, 7], (16, 2), Face::PosZ, 1234));
    assert_eq!(std::mem::size_of::<Quad>(), 8);
}

#[test]
fn a_lone_block_has_six_faces() {
    let q = mesh(|x, y, z| if (x, y, z) == (4, 5, 6) { STONE } else { AIR });
    assert_eq!(q.len(), 6);
    assert!(q.iter().all(|q| q.pos() == [4, 5, 6] && q.size() == (1, 1) && q.block() == 1));
    let mut faces: Vec<u8> = q.iter().map(|q| q.face() as u8).collect();
    faces.sort();
    assert_eq!(faces, [0, 1, 2, 3, 4, 5]);
}

#[test]
fn an_empty_section_has_no_quads() {
    assert!(mesh(|_, _, _| AIR).is_empty());
}

#[test]
fn a_full_section_surrounded_by_stone_has_no_quads() {
    assert!(mesh(|_, _, _| STONE).is_empty());
}

#[test]
fn a_floor_merges_into_one_quad_per_face() {
    // y = 0 filled inside the section; air everywhere else, neighbours too.
    let q = mesh(|x, y, z| if inside(x, y, z) && y == 0 { STONE } else { AIR });
    assert_eq!(q.len(), 6, "{q:?}");
    let top = q.iter().find(|q| q.face() == Face::PosY).unwrap();
    assert_eq!((top.pos(), top.size()), ([0, 0, 0], (16, 16)));
    let side = q.iter().find(|q| q.face() == Face::NegX).unwrap();
    assert_eq!((side.pos(), side.size()), ([0, 0, 0], (16, 1)));
    // Total area: 2 * 256 + 4 * 16.
    assert_eq!(q.iter().map(|q| q.area()).sum::<usize>(), 576);
}

#[test]
fn different_blocks_do_not_merge() {
    let q = mesh(|x, y, z| match (inside(x, y, z), y, x < 8) {
        (true, 0, true) => STONE,
        (true, 0, false) => DIRT,
        _ => AIR,
    });
    let tops: Vec<_> = q.iter().filter(|q| q.face() == Face::PosY).collect();
    assert_eq!(tops.len(), 2);
    assert!(tops.iter().all(|q| q.size() == (8, 16)));
}

#[test]
fn neighbours_hide_border_faces() {
    // Stone fills the section and the neighbour below; air above.
    let q = mesh(|_, y, _| if y < 16 { STONE } else { AIR });
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].face(), Face::PosY);
    assert_eq!(q[0].pos()[1], 15);
}

#[test]
fn glass_hides_glass_but_not_stone() {
    // Glass at x 0..2 inside, stone at x 2, air elsewhere.
    let q = mesh(|x, y, z| match (x, y, z) {
        (0 | 1, 0, 0) => GLASS,
        (2, 0, 0) => STONE,
        _ => AIR,
    });
    // The glass-glass face between x 0 and 1 is hidden both ways.
    assert!(!q.iter().any(|q| q.block() == 3 && q.face() == Face::PosX && q.pos()[0] == 0));
    assert!(!q.iter().any(|q| q.block() == 3 && q.face() == Face::NegX && q.pos()[0] == 1));
    // The stone's face toward the glass is drawn (you can see through glass).
    assert!(q.iter().any(|q| q.block() == 1 && q.face() == Face::NegX && q.pos()[0] == 2));
    // The glass face toward the stone is hidden.
    assert!(!q.iter().any(|q| q.block() == 3 && q.face() == Face::PosX && q.pos()[0] == 1));
}

#[test]
fn partial_blocks_never_hide_neighbours() {
    let q = mesh(|x, y, z| match (x, y, z) {
        (0, 0, 0) => STONE,
        (1, 0, 0) => TORCH,
        _ => AIR,
    });
    assert!(q.iter().any(|q| q.block() == 1 && q.face() == Face::PosX));
}

#[test]
fn gather_reads_neighbouring_sections() {
    use sb_world::World;
    // Reuse the world tests' approach: a single loaded column, floor of stone.
    let mut w = World::new(0, 32, 16, 0);
    for x in -1..=1 {
        for z in -1..=1 {
            let mut v = [0i32; 4096];
            v.iter_mut().enumerate().for_each(|(i, s)| *s = if i >> 8 == 0 { 1 } else { 0 });
            let biomes = horizon_protocol_shim::biomes();
            let s = horizon_protocol_shim::section(&v, biomes.clone());
            let top = horizon_protocol_shim::section(&[0; 4096], biomes);
            w.apply(&horizon_protocol_shim::chunk(x, z, vec![s, top])).unwrap();
        }
    }
    let shapes = Shapes::new(&table());
    let q = mesh_section(&w, &shapes, SectionKey { x: 0, sy: 0, z: 0 }).quads;
    // With all eight neighbours loaded, the floor's sides are hidden: only
    // the top and the bottom (over the void) remain.
    let mut faces: Vec<_> = q.iter().map(|q| q.face() as u8).collect();
    faces.sort();
    assert_eq!(faces, [2, 3], "{q:?}");
}

/// Builds wire packets for the world test without a direct dependency in
/// the library.
mod horizon_protocol_shim {
    use sb_world::horizon_protocol::{
        chunk::{ChunkData, LightData, Paletted, Section, Strategy},
        packets::play,
    };
    pub fn biomes() -> Paletted {
        Paletted::from_values(&[0; 64], Strategy::Biomes, 1)
    }
    pub fn section(states: &[i32; 4096], biomes: Paletted) -> Section {
        Section {
            non_empty: 0,
            fluids: 0,
            states: Paletted::from_values(states, Strategy::Blocks, 16),
            biomes,
        }
    }
    pub fn chunk(x: i32, z: i32, sections: Vec<Section>) -> play::Clientbound {
        play::Clientbound::LevelChunkWithLight(play::LevelChunkWithLight {
            x,
            z,
            chunk: ChunkData {
                heightmaps: vec![],
                buffer: ChunkData::from_sections(&sections),
                block_entities: vec![],
            },
            light: LightData {
                sky_mask: vec![],
                block_mask: vec![],
                empty_sky_mask: vec![],
                empty_block_mask: vec![],
                sky: vec![],
                block: vec![],
            },
        })
    }
}
