//! Movement against known vanilla numbers, in a small hand-built world.

use super::*;
use crate::player::Pose;
use horizon_protocol::{
    chunk::{ChunkData, LightData, Paletted, Section, Strategy},
    packets::play,
};
use crate::tags::BlockTags;
use sb_world::BlockTable;

const STONE: i32 = 1;
const SLAB: i32 = 2;
const WATER: i32 = 3;
const LADDER: i32 = 4;
const COBWEB: i32 = 5;

fn table() -> BlockTable {
    BlockTable::from_blocks_json(
        br#"{
        "minecraft:air": {"states": [{"default": true, "id": 0}]},
        "minecraft:stone": {"states": [{"default": true, "id": 1}]},
        "minecraft:stone_slab": {"states": [{"default": true, "id": 2}]},
        "minecraft:water": {"states": [{"default": true, "id": 3, "properties": {"level": "0"}}]},
        "minecraft:ladder": {"states": [{"default": true, "id": 4, "properties": {"facing": "north"}}]},
        "minecraft:cobweb": {"states": [{"default": true, "id": 5}]}
    }"#,
    )
    .unwrap()
}

/// Exporter-shaped facts for the three blocks, with vanilla's player attributes.
fn facts(t: &BlockTable) -> BlockFacts {
    let json = r#"{"format":1,"version":"test",
        "shapes":[[],[[0.0,0.0,0.0,1.0,1.0,1.0]],[[0.0,0.0,0.0,1.0,0.5,1.0]]],
        "attributes":[
          [0,"minecraft:air_drag_modifier",1.0,0.0,2048.0,1.0],
          [9,"minecraft:bounciness",0.0,0.0,1.0,0.0],
          [17,"minecraft:friction_modifier",1.0,0.0,2048.0,1.0],
          [18,"minecraft:gravity",0.08,-1.0,1.0,0.08],
          [19,"minecraft:jump_strength",0.41999998688697815,0.0,32.0,0.41999998688697815],
          [25,"minecraft:movement_efficiency",0.0,0.0,1.0,0.0],
          [26,"minecraft:movement_speed",0.7,0.0,1024.0,0.10000000149011612],
          [37,"minecraft:water_movement_efficiency",0.0,0.0,1.0,0.0],
          [31,"minecraft:sneaking_speed",0.3,0.0,1.0,0.3],
          [33,"minecraft:step_height",0.6,0.0,10.0,0.6]],
        "states":[[0,0,1,0.6,1.0,1.0,0.0,0],[1,1,10,0.6,1.0,1.0,0.0,63],[2,2,2,0.6,1.0,1.0,0.0,1],
                  [0,0,4,0.6,1.0,1.0,0.0,0],[0,0,0,0.6,1.0,1.0,0.0,0],[0,1,0,0.6,1.0,1.0,0.0,0]]}"#;
    BlockFacts::from_json(json.as_bytes(), t).unwrap()
}

/// A world from y 0 to 32 with stone at y 0..4 over chunks -2..=2, plus
/// whatever `extra` places (x, y, z, state) in chunk-local coordinates of
/// chunk (0, 0).
fn world(extra: &[(usize, usize, usize, i32)]) -> World {
    let mut w = World::new(0, 32, 2, 0);
    for cx in -2..=2 {
        for cz in -2..=2 {
            let mut bottom = [0i32; 4096];
            for (i, v) in bottom.iter_mut().enumerate() {
                if i >> 8 < 4 {
                    *v = STONE;
                }
            }
            if (cx, cz) == (0, 0) {
                for &(x, y, z, s) in extra {
                    bottom[(y << 8) | (z << 4) | x] = s;
                }
            }
            let biomes = Paletted::from_values(&[0; 64], Strategy::Biomes, 1);
            let sections = vec![
                Section { non_empty: 1, fluids: 0, states: Paletted::from_values(&bottom, Strategy::Blocks, 2), biomes: biomes.clone() },
                Section { non_empty: 0, fluids: 0, states: Paletted::from_values(&[0; 4096], Strategy::Blocks, 2), biomes },
            ];
            let packet = play::Clientbound::LevelChunkWithLight(play::LevelChunkWithLight {
                x: cx,
                z: cz,
                chunk: ChunkData { heightmaps: vec![], buffer: ChunkData::from_sections(&sections), block_entities: vec![] },
                light: LightData {
                    sky_mask: vec![], block_mask: vec![], empty_sky_mask: vec![], empty_block_mask: vec![], sky: vec![], block: vec![],
                },
            });
            w.apply(&packet).unwrap();
        }
    }
    w
}

fn tags(t: &BlockTable) -> BlockTags {
    BlockTags::from_names(t)
}

fn player_at(x: f64, y: f64, z: f64) -> Player {
    let mut p = Player::new(1);
    p.position = Vec3::new(x, y, z);
    p
}

const FORWARD: Keys = Keys { forward: true, backward: false, left: false, right: false, jump: false, shift: false, sprint: false };

#[test]
fn falling_follows_vanillas_sequence_and_lands_on_the_floor() {
    let t = table();
    let (f, w, tg) = (facts(&t), world(&[]), tags(&t));
    let mut p = player_at(8.5, 10.0, 8.5);
    p.tick(Keys::default(), &w, &f, &tg).unwrap();
    assert_eq!(p.position.y, 10.0);
    // Vanilla multiplies by the float 0.98F widened to double.
    let drag = f64::from(0.98f32);
    assert_eq!(p.velocity.y, -0.08 * drag);
    p.tick(Keys::default(), &w, &f, &tg).unwrap();
    assert_eq!(p.position.y, 10.0 + -0.08 * drag);
    assert_eq!(p.velocity.y, (-0.08 * drag - 0.08) * drag);
    for _ in 0..60 {
        p.tick(Keys::default(), &w, &f, &tg).unwrap();
    }
    assert_eq!(p.position.y, 4.0, "standing on the stone");
    assert!(p.ground.on_ground);
    assert_eq!(p.ground.supporting_block, Some(BlockPos::new(8, 3, 8)));
    assert_eq!(p.fall_distance, 0.0);
}

#[test]
fn walking_and_sprinting_reach_vanillas_speeds() {
    let t = table();
    let (f, w, tg) = (facts(&t), world(&[]), tags(&t));
    for (sprint, expected) in [(false, 0.21585), (true, 0.28061)] {
        let mut p = player_at(-20.5, 4.0, -20.5);
        p.ground.on_ground = true;
        let keys = Keys { sprint, ..FORWARD };
        let mut last = p.position.z;
        let mut step = 0.0;
        for _ in 0..40 {
            p.tick(keys, &w, &f, &tg).unwrap();
            step = p.position.z - last;
            last = p.position.z;
        }
        assert_eq!(p.sprinting, sprint);
        assert!((step - expected).abs() < 2e-4, "sprint {sprint}: {step} blocks/tick");
        assert!(p.position.x == -20.5, "yaw 0 walks straight along +Z");
        assert_eq!(p.position.y, 4.0);
    }
}

#[test]
fn a_jump_peaks_at_vanillas_height() {
    let t = table();
    let (f, w, tg) = (facts(&t), world(&[]), tags(&t));
    let mut p = player_at(8.5, 4.0, 8.5);
    p.ground.on_ground = true;
    p.tick(Keys { jump: true, ..Keys::default() }, &w, &f, &tg).unwrap();
    assert!((p.velocity.y - (0.41999998688697815 - 0.08) * 0.98).abs() < 1e-7, "{}", p.velocity.y);
    let mut peak: f64 = 0.0;
    for _ in 0..30 {
        p.tick(Keys::default(), &w, &f, &tg).unwrap();
        peak = peak.max(p.position.y - 4.0);
    }
    assert!((peak - 1.2522).abs() < 1e-3, "peak {peak}");
    assert_eq!(p.position.y, 4.0);
}

#[test]
fn walking_steps_onto_a_slab_but_not_a_wall() {
    let t = table();
    let f = facts(&t);
    let tg = tags(&t);
    // A slab row at z = 12 (on top of the stone, y 4), and a stone wall at x = 4.
    let mut extra = Vec::new();
    for x in 0..16 {
        extra.push((x, 4, 12, SLAB));
    }
    let w = world(&extra);
    let mut p = player_at(8.5, 4.0, 8.5);
    p.ground.on_ground = true;
    // Walk until standing over the middle of the slab row (z 12..13).
    while p.position.z < 12.5 {
        p.tick(FORWARD, &w, &f, &tg).unwrap();
    }
    assert_eq!(p.position.y, 4.5, "stepped up onto the slab");
    assert!(p.ground.on_ground);

    let mut extra = Vec::new();
    for z in 0..16 {
        for y in 4..8 {
            extra.push((4, y, z, STONE));
        }
    }
    let w = world(&extra);
    let mut p = player_at(8.5, 4.0, 8.5);
    p.yaw = 90.0; // facing -X
    p.ground.on_ground = true;
    for _ in 0..40 {
        p.tick(FORWARD, &w, &f, &tg).unwrap();
    }
    assert!((p.position.x - 5.3).abs() < 1e-9, "stopped against the wall: {}", p.position.x);
    assert!(p.collision.horizontal);
}

#[test]
fn server_attribute_updates_change_speed() {
    let t = table();
    let (f, w, tg) = (facts(&t), world(&[]), tags(&t));
    let mut p = player_at(-20.5, 4.0, -20.5);
    p.ground.on_ground = true;
    // SkyBlock-style speed boost: +100% on movement_speed.
    p.set_attribute(26, 0.10000000149011612, vec![("skyblock:speed".into(), 1.0, 1)]);
    assert!((p.attribute(&f, "minecraft:movement_speed") - 0.2).abs() < 1e-8);
    let mut last = p.position.z;
    let mut step = 0.0;
    for _ in 0..40 {
        p.tick(FORWARD, &w, &f, &tg).unwrap();
        step = p.position.z - last;
        last = p.position.z;
    }
    assert!((step - 2.0 * 0.21585).abs() < 5e-4, "{step}");
}

#[test]
fn shapes_are_built_from_boxes() {
    use crate::facts::shape_from_boxes;
    use horizon_core::geometry::Axis;
    assert!(shape_from_boxes(&[]).is_empty());
    assert!(shape_from_boxes(&[[0.0, 0.0, 0.0, 1.0, 1.0, 1.0]]).is_block());
    let stairs = shape_from_boxes(&[[0.0, 0.0, 0.0, 1.0, 0.5, 1.0], [0.0, 0.5, 0.0, 1.0, 1.0, 0.5]]);
    assert_eq!(stairs.max(Axis::Y), 1.0);
    // Falling onto the stair's low half stops at 0.5, onto its high half at 1.
    let body = |z: f64| Aabb::new(Vec3::new(0.2, 2.0, z), Vec3::new(0.4, 3.0, z + 0.2));
    assert!((stairs.collide(Axis::Y, body(0.7), -5.0) - -1.5).abs() < 1e-9);
    assert!((stairs.collide(Axis::Y, body(0.1), -5.0) - -1.0).abs() < 1e-9);
}

/// A pool of water 8 deep (y 4..12) over the stone, in chunk (0, 0).
fn pool() -> Vec<(usize, usize, usize, i32)> {
    let mut v = Vec::new();
    for x in 2..14 {
        for z in 2..14 {
            for y in 4..12 {
                v.push((x, y, z, WATER));
            }
        }
    }
    v
}

#[test]
fn still_water_sinks_at_vanillas_terminal_speed() {
    let t = table();
    let (f, w, tg) = (facts(&t), world(&pool()), tags(&t));
    let mut p = player_at(8.5, 9.0, 8.5);
    for _ in 0..40 {
        p.tick(Keys::default(), &w, &f, &tg).unwrap();
    }
    assert!(p.was_touching_water);
    // vy' = 0.8 vy - 0.08 / 16 settles at -0.025 per tick.
    assert!((p.velocity.y - -0.025).abs() < 1e-3, "{}", p.velocity.y);
    // Holding jump swims up: +0.04 a tick against the drag.
    let y = p.position.y;
    for _ in 0..20 {
        p.tick(Keys { jump: true, ..Keys::default() }, &w, &f, &tg).unwrap();
    }
    assert!(p.position.y > y + 0.5, "rose from {y} to {}", p.position.y);
}

#[test]
fn sprinting_under_water_swims_in_a_small_box() {
    let t = table();
    let (f, w, tg) = (facts(&t), world(&pool()), tags(&t));
    let mut p = player_at(4.5, 5.0, 4.5);
    p.pitch = 30.0;
    let keys = Keys { sprint: true, ..FORWARD };
    for _ in 0..20 {
        p.tick(keys, &w, &f, &tg).unwrap();
    }
    assert!(p.swimming, "sprinting with the head under water starts a swim");
    assert_eq!(p.pose, Pose::Swimming);
    assert_eq!(p.height(), 0.6);
    // Swimming is faster than walking under water.
    let z = p.position.z;
    p.tick(keys, &w, &f, &tg).unwrap();
    assert!(p.position.z - z > 0.1, "{}", p.position.z - z);
}

#[test]
fn ladders_climb_at_vanillas_speed() {
    let t = table();
    let f = facts(&t);
    let tg = tags(&t);
    // A stone wall at z = 10 with a ladder column in front of it (z = 9).
    let mut extra = Vec::new();
    for y in 4..16 {
        extra.push((8, y, 10, STONE));
        extra.push((8, y, 9, LADDER));
    }
    let w = world(&extra);
    let mut p = player_at(8.5, 4.0, 9.5);
    p.ground.on_ground = true;
    let mut last = p.position.y;
    let mut step = 0.0;
    for _ in 0..20 {
        p.tick(FORWARD, &w, &f, &tg).unwrap();
        step = p.position.y - last;
        last = p.position.y;
    }
    // (0.2 - 0.08) * 0.98: vanilla's 2.35 blocks a second.
    assert!((step - 0.1176).abs() < 1e-3, "{step}");
    // Sneaking holds on: no sliding down.
    for _ in 0..5 {
        p.tick(Keys { shift: true, ..Keys::default() }, &w, &f, &tg).unwrap();
    }
    let y = p.position.y;
    for _ in 0..10 {
        p.tick(Keys { shift: true, ..Keys::default() }, &w, &f, &tg).unwrap();
    }
    assert!((p.position.y - y).abs() < 1e-6, "slid from {y} to {}", p.position.y);
}

#[test]
fn a_one_block_gap_makes_the_player_crawl() {
    let t = table();
    let f = facts(&t);
    let tg = tags(&t);
    // A ceiling at y 5 over the whole chunk: one block of headroom.
    let mut extra = Vec::new();
    for x in 0..16 {
        for z in 0..16 {
            extra.push((x, 5, z, STONE));
        }
    }
    let w = world(&extra);
    let mut p = player_at(8.5, 4.0, 8.5);
    p.ground.on_ground = true;
    p.pose = Pose::Swimming;
    p.tick(Keys::default(), &w, &f, &tg).unwrap();
    assert_eq!(p.pose, Pose::Swimming, "neither standing nor crouching fits");
    assert!(!p.crouching);
}

#[test]
fn cobwebs_slow_the_player_to_a_crawl() {
    let t = table();
    let (f, tg) = (facts(&t), tags(&t));
    let mut extra = Vec::new();
    for x in 0..16 {
        for y in 4..6 {
            extra.push((x, y, 11, COBWEB));
        }
    }
    let w = world(&extra);
    let mut p = player_at(8.5, 4.0, 8.5);
    p.ground.on_ground = true;
    while p.position.z < 10.9 {
        p.tick(FORWARD, &w, &f, &tg).unwrap();
    }
    // Inside the web: each move is a quarter as long.
    let mut steps = Vec::new();
    for _ in 0..10 {
        let z = p.position.z;
        p.tick(FORWARD, &w, &f, &tg).unwrap();
        steps.push(p.position.z - z);
    }
    let last = *steps.last().unwrap();
    assert!(last < 0.06 && last > 0.0, "{steps:?}");
}
