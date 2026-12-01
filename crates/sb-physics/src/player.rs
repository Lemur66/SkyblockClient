//! The local player and its tick (Entity.baseTick's fluid phase,
//! LocalPlayer.aiStep through LivingEntity.travel, Player.updatePlayerPose).
//!
//! The movement maths is Horizon's `horizon-world` (travel in air, water and
//! lava, fluid heights and currents, move_entity, jump_from_ground,
//! resolve_world_movement with step-up, back_off_from_edge, ground support,
//! restitution); this file supplies the world those functions ask about:
//! block shapes and properties from [`BlockFacts`], tags from [`BlockTags`],
//! live chunks from [`World`], and the player's fields. The tick's order
//! follows Horizon's `horizon-client/src/motion.rs` and `motion/fluids.rs`
//! (LGPL-3.0-or-later).

use crate::{
    facts::BlockFacts,
    input,
    sprint::{Conditions, SprintState},
    tags::BlockTags,
};
use horizon_core::geometry::Direction;
use horizon_world::{
    entity_fluid::{
        CurrentTarget, EntityFluidInteraction, FluidInteractionWorld, FluidMembership, FluidSections, FluidTagId,
    },
    entity_fluid_tick::{self, EntityFluidTickWorld},
    fluid::{FluidHeightWorld, FluidKind, FluidState},
    fluid_flow::{self, FluidFlowWorld},
    living_fluid::{self, LivingFluidWorld, TravelFluidTag},
};
use horizon_core::{
    geometry::{Aabb, Vec3, VoxelShape},
    position::{BlockPos, ChunkPos},
};
use horizon_world::{
    block_collision_scan::{BlockCollisionScan, BlockCollisionWorld, CollisionBlock},
    collision_context::CollisionContext,
    edge_backoff::{self, EdgeBackoffInput, EdgeBackoffWorld},
    entity_move::{self, CollisionFlags, EntityMoveWorld, MovementHistory, MoverType},
    entity_obstruction::EntityIdentity,
    ground_support::{GroundState, find_supporting_block},
    living_air::{self, LivingAirWorld},
    living_motion::{self, LivingMotionWorld},
    move_gate::MoveGate,
    movement_emission::MovementEmission,
    movement_restitution::{self, RestitutionInput, RestitutionWorld},
    movement_support::{self, MovementBlockWorld, MovementLocation},
    registry::BlockStateId,
    world_movement::{self, EntityMovementWorld, MovementRequest},
};
use sb_world::World;
use std::collections::HashMap;

type Res<T> = Result<T, String>;

/// Keys held this tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Keys {
    pub forward: bool,
    pub backward: bool,
    pub left: bool,
    pub right: bool,
    pub jump: bool,
    pub shift: bool,
    pub sprint: bool,
}

impl Keys {
    /// ServerboundPlayerInputPacket flags.
    pub fn flags(self) -> u8 {
        u8::from(self.forward)
            | u8::from(self.backward) << 1
            | u8::from(self.left) << 2
            | u8::from(self.right) << 3
            | u8::from(self.jump) << 4
            | u8::from(self.shift) << 5
            | u8::from(self.sprint) << 6
    }
}

/// An attribute instance: base value and modifiers by id.
#[derive(Clone, Debug, Default)]
struct Attribute {
    base: f64,
    /// (id, amount, operation 0 add_value / 1 add_multiplied_base / 2 add_multiplied_total)
    modifiers: Vec<(String, f64, i32)>,
}

const SPRINT_MODIFIER: &str = "minecraft:sprinting";

/// `FluidTags.WATER` and `FluidTags.LAVA`.
const WATER: FluidTagId = FluidTagId(0);
const LAVA: FluidTagId = FluidTagId(1);

fn is_tagged(kind: FluidKind, tag: FluidTagId) -> bool {
    if tag == WATER {
        matches!(kind, FluidKind::Water | FluidKind::FlowingWater)
    } else {
        matches!(kind, FluidKind::Lava | FluidKind::FlowingLava)
    }
}

/// The player's pose (and with it its size).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pose {
    Standing,
    Crouching,
    /// Swimming, or crawling under a one-block gap.
    Swimming,
}

impl Pose {
    /// (height, eye height); every pose is 0.6 wide.
    pub fn size(self) -> (f64, f32) {
        match self {
            Pose::Standing => (1.8, 1.62),
            Pose::Crouching => (1.5, 1.27),
            Pose::Swimming => (0.6, 0.4),
        }
    }
}

/// Status effects the movement reads, from the server's effect packets.
#[derive(Clone, Copy, Debug, Default)]
pub struct Effects {
    pub jump_boost: Option<i32>,
    pub levitation: Option<i32>,
    pub slow_falling: bool,
    pub dolphins_grace: bool,
    /// Mining speed: haste, conduit power, mining fatigue.
    pub haste: Option<i32>,
    pub conduit_power: Option<i32>,
    pub mining_fatigue: Option<i32>,
}

impl Effects {
    /// An effect started (`Some(amplifier)`) or ended (`None`), by name.
    pub fn set(&mut self, name: &str, amplifier: Option<i32>) {
        match name {
            "minecraft:jump_boost" => self.jump_boost = amplifier,
            "minecraft:levitation" => self.levitation = amplifier,
            "minecraft:slow_falling" => self.slow_falling = amplifier.is_some(),
            "minecraft:dolphins_grace" => self.dolphins_grace = amplifier.is_some(),
            "minecraft:haste" => self.haste = amplifier,
            "minecraft:conduit_power" => self.conduit_power = amplifier,
            "minecraft:mining_fatigue" => self.mining_fatigue = amplifier,
            _ => {}
        }
    }
}
const SPRINT_AMOUNT: f64 = 0.3;

pub struct Player {
    pub entity_id: i32,
    pub position: Vec3,
    pub velocity: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub ground: GroundState,
    pub collision: CollisionFlags,
    pub sprinting: bool,
    /// LocalPlayer.crouching (moves slowly).
    pub crouching: bool,
    pub pose: Pose,
    pub swimming: bool,
    pub shift_key_down: bool,
    pub jumping: bool,
    pub no_jump_delay: i32,
    pub fall_distance: f64,
    pub stuck: Vec3,
    pub food: i32,
    pub may_fly: bool,
    pub flying: bool,
    /// The server's game mode (3 = spectator: no physics).
    pub game_mode: i32,
    pub effects: Effects,
    /// The dimension's fast lava (the Nether).
    pub fast_lava: bool,
    fluids: EntityFluidInteraction,
    /// Entity.wasTouchingWater (isInWater).
    pub was_touching_water: bool,
    pub was_eye_in_water: bool,
    first_tick: bool,
    sprint_state: SprintState,
    applied_input: [f32; 2],
    history: MovementHistory,
    attributes: HashMap<usize, Attribute>,
}

impl Player {
    pub fn new(entity_id: i32) -> Self {
        Self {
            entity_id,
            position: Vec3::ZERO,
            velocity: Vec3::ZERO,
            yaw: 0.0,
            pitch: 0.0,
            ground: GroundState::default(),
            collision: CollisionFlags::default(),
            sprinting: false,
            crouching: false,
            pose: Pose::Standing,
            swimming: false,
            shift_key_down: false,
            jumping: false,
            no_jump_delay: 0,
            fall_distance: 0.0,
            stuck: Vec3::ZERO,
            food: 20,
            may_fly: false,
            flying: false,
            game_mode: 0,
            effects: Effects::default(),
            fast_lava: false,
            fluids: EntityFluidInteraction::new([WATER, LAVA]),
            was_touching_water: false,
            was_eye_in_water: false,
            first_tick: true,
            sprint_state: SprintState::default(),
            applied_input: [0.0, 0.0],
            history: MovementHistory::default(),
            attributes: HashMap::new(),
        }
    }

    /// Height of the current pose (0.6 wide always).
    pub fn height(&self) -> f64 {
        self.pose.size().0
    }

    pub fn eye_height(&self) -> f64 {
        f64::from(self.pose.size().1)
    }

    pub fn bounds(&self) -> Aabb {
        self.bounds_in(self.pose)
    }

    fn bounds_in(&self, pose: Pose) -> Aabb {
        let p = self.position;
        Aabb::new(Vec3::new(p.x - 0.3, p.y, p.z - 0.3), Vec3::new(p.x + 0.3, p.y + pose.size().0, p.z + 0.3))
    }

    /// How deep the player is in water or lava (0 when out of it).
    pub fn fluid_height(&self, lava: bool) -> f64 {
        self.fluids.fluid_height(&Tags, if lava { LAVA } else { WATER })
    }

    pub fn in_lava(&self) -> bool {
        self.fluid_height(true) > 0.0
    }

    /// Entity.isUnderWater.
    pub fn under_water(&self) -> bool {
        self.was_eye_in_water && self.was_touching_water
    }

    /// ClientboundUpdateAttributesPacket for this player: replaces base and
    /// modifiers of each attribute named (vanilla removes all modifiers first).
    pub fn set_attribute(&mut self, id: usize, base: f64, modifiers: Vec<(String, f64, i32)>) {
        self.attributes.insert(id, Attribute { base, modifiers });
    }

    /// AttributeInstance.calculateValue, clamped to the attribute's range.
    pub fn attribute(&self, facts: &BlockFacts, name: &str) -> f64 {
        let Some(id) = facts.attribute_id(name) else { return 0.0 };
        let def = facts.attributes[id].as_ref().expect("attribute_id found it");
        let (base, modifiers): (f64, &[(String, f64, i32)]) = match self.attributes.get(&id) {
            Some(a) => (a.base, &a.modifiers),
            None => (def.player_base.unwrap_or(def.default), &[]),
        };
        let mut d0 = base;
        for (_, amount, op) in modifiers {
            if *op == 0 {
                d0 += amount;
            }
        }
        let mut d1 = d0;
        for (_, amount, op) in modifiers {
            if *op == 1 {
                d1 += d0 * amount;
            }
        }
        for (_, amount, op) in modifiers {
            if *op == 2 {
                d1 *= 1.0 + amount;
            }
        }
        if d1.is_nan() { def.min } else { d1.clamp(def.min, def.max) }
    }

    /// LivingEntity.setSprinting: the sprint speed modifier comes and goes with it.
    fn set_sprinting(&mut self, facts: &BlockFacts, sprinting: bool) {
        self.sprinting = sprinting;
        let Some(id) = facts.attribute_id("minecraft:movement_speed") else { return };
        let base = facts.attributes[id].as_ref().and_then(|d| d.player_base).unwrap_or(0.1);
        let attr = self.attributes.entry(id).or_insert_with(|| Attribute { base, modifiers: Vec::new() });
        attr.modifiers.retain(|(m, _, _)| m != SPRINT_MODIFIER);
        if sprinting {
            attr.modifiers.push((SPRINT_MODIFIER.into(), SPRINT_AMOUNT, 2));
        }
    }

    /// One client tick of the local player.
    pub fn tick(&mut self, keys: Keys, world: &World, facts: &BlockFacts, tags: &BlockTags) -> Res<()> {
        // A spectator flies through blocks; the server moves it.
        if self.game_mode == 3 {
            return Ok(());
        }
        // The server only sends chunks around the player: until the one
        // under it arrives, vanilla holds the player still.
        if !world.is_live((self.position.x.floor() as i32) >> 4, (self.position.z.floor() as i32) >> 4) {
            return Ok(());
        }
        let mut sim = Sim { p: self, world, facts, tags, all_sections: vec![true; world.section_count] };
        // Entity.baseTick: water, lava and swimming.
        sim.fluid_base_tick()?;
        let p = &mut *sim.p;
        // LocalPlayer.aiStep: crouching, when the crouching box fits and the
        // sneak key is down (or standing up does not fit).
        p.shift_key_down = keys.shift;
        let fits_crouching = sim_fits(world, facts, tags, p, Pose::Crouching)?;
        let fits_standing = sim_fits(world, facts, tags, p, Pose::Standing)?;
        p.crouching = !p.flying && !p.swimming && fits_crouching && (keys.shift || !fits_standing);
        let in_water = p.was_touching_water;
        let direction = input::keyboard_direction(keys.forward, keys.backward, keys.left, keys.right);
        // isMovingSlowly: crouching, or crawling out of water.
        let moving_slowly = p.crouching || (p.pose == Pose::Swimming && !in_water);
        let c = Conditions {
            sprinting: p.sprinting,
            enough_food: p.food > 6,
            may_fly: p.may_fly,
            flying: p.flying,
            shallow_water: in_water && !p.under_water(),
            slow_item: false,
            fall_flying: false,
            under_water: p.under_water(),
            moving_slowly,
            swimming: p.swimming,
            in_water,
            on_ground: p.ground.on_ground,
            horizontal_collision: p.collision.horizontal,
            minor_horizontal_collision: p.collision.minor,
        };
        let sprint = p.sprint_state.tick(direction[1], keys.backward, keys.shift, keys.sprint, c);
        if sprint != p.sprinting {
            p.set_sprinting(facts, sprint);
        }
        let sneak = (direction[0] * direction[0] + direction[1] * direction[1] != 0.0 && moving_slowly)
            .then(|| p.attribute(facts, "minecraft:sneaking_speed") as f32);
        let modified = input::modify_input(direction, None, sneak);
        p.applied_input = modified;
        // LocalPlayer.goDownInWater.
        if p.shift_key_down && !p.flying && p.was_touching_water {
            p.velocity.y += f64::from(-0.04f32);
        }

        // LivingEntity.aiStep (dry and wet).
        if p.no_jump_delay > 0 {
            p.no_jump_delay -= 1;
        }
        let v = &mut p.velocity;
        if v.x * v.x + v.z * v.z < 9.0e-6 {
            (v.x, v.z) = (0.0, 0.0);
        }
        if v.y.abs() < 0.003 {
            v.y = 0.0;
        }
        p.jumping = keys.jump;
        let travel_input = Vec3::new(f64::from(modified[0]), 0.0, f64::from(modified[1]));
        let old_position = sim.p.position;
        sim.jump_phase()?;
        sim.travel(travel_input)?;
        sim.effects_from_blocks(old_position)?;
        sim.update_pose()?;
        // Player.tick: x and z stay inside the world.
        self.position.x = self.position.x.clamp(-2.9999999E7, 2.9999999E7);
        self.position.z = self.position.z.clamp(-2.9999999E7, 2.9999999E7);
        Ok(())
    }
}

/// Whether the player's box in `pose` is free of blocks (canPlayerFitWithinBlocksAndEntitiesWhen).
fn sim_fits(world: &World, facts: &BlockFacts, tags: &BlockTags, p: &mut Player, pose: Pose) -> Res<bool> {
    let b = p.bounds_in(pose).deflate(Vec3::new(1.0e-7, 1.0e-7, 1.0e-7));
    let mut sim = Sim { p, world, facts, tags, all_sections: Vec::new() };
    let ctx = sim.context();
    BlockCollisionScan::any_collision(&mut sim, ctx, b, false, 1_000_000).map(|hit| !hit).map_err(scan)
}

/// Which fluids FluidTags.WATER and FluidTags.LAVA hold.
struct Tags;
impl FluidMembership for Tags {
    fn fluid_in_tag(&self, kind: FluidKind, tag: FluidTagId) -> bool {
        is_tagged(kind, tag)
    }
}

/// The world as the movement functions see it, for one tick.
struct Sim<'a> {
    p: &'a mut Player,
    world: &'a World,
    facts: &'a BlockFacts,
    tags: &'a BlockTags,
    /// Every section "may hold fluid" (the world keeps no fluid counts).
    all_sections: Vec<bool>,
}

impl Sim<'_> {
    fn state(&self, p: BlockPos) -> u16 {
        self.world.block(p.x, p.y, p.z).unwrap_or(0)
    }
    fn location(&self) -> MovementLocation {
        let pos = self.p.position;
        MovementLocation {
            position: pos,
            block_position: BlockPos::new(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32),
            supporting_block: self.p.ground.supporting_block,
        }
    }
    fn support(&mut self, offset: f32) -> Res<BlockPos> {
        let (pos, support) = (self.p.position, self.p.ground.supporting_block);
        movement_support::support_position(self, pos, support, offset)
    }
    fn context(&self) -> CollisionContext<'static> {
        CollisionContext::empty(false)
    }
    fn fluid_at(&self, p: BlockPos) -> FluidState {
        self.facts.fluid(self.state(p))
    }
    fn has_liquid(&self, b: Aabb) -> bool {
        let (lo, hi) = (b.min_position(), b.max_position());
        for x in lo.x.floor() as i32..=hi.x.floor() as i32 {
            for y in lo.y.floor() as i32..=hi.y.floor() as i32 {
                for z in lo.z.floor() as i32..=hi.z.floor() as i32 {
                    if self.fluid_at(BlockPos::new(x, y, z)).kind() != FluidKind::Empty {
                        return true;
                    }
                }
            }
        }
        false
    }
    fn block_position(&self) -> BlockPos {
        let pos = self.p.position;
        BlockPos::new(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32)
    }

    /// Entity.baseTick's fluid phase: wasEyeInWater, the fluid interaction
    /// (heights, water entry, currents), swimming, lava's fall halving.
    fn fluid_base_tick(&mut self) -> Res<()> {
        self.p.was_eye_in_water = self.p.fluids.is_eye_in_fluid(&Tags, WATER);
        let wants_swim = !self.p.flying && self.p.sprinting;
        let mut interaction = std::mem::take(&mut self.p.fluids);
        let result = entity_fluid_tick::update(&mut interaction, self, WATER, LAVA, 1_000_000);
        self.p.fluids = interaction;
        result.map_err(scan)?;
        // Entity.updateSwimming (Player: not while flying).
        let feet_water = is_tagged(self.fluid_at(self.block_position()).kind(), WATER);
        self.p.swimming = wants_swim
            && if self.p.swimming { self.p.was_touching_water } else { self.p.under_water() && feet_water };
        if self.p.in_lava() {
            self.p.fall_distance *= 0.5;
        }
        self.p.first_tick = false;
        Ok(())
    }

    /// LivingEntity.aiStep's jump phase: rise in water or lava, else jump
    /// from the ground (or from shallow fluid); nothing while flying.
    fn jump_phase(&mut self) -> Res<()> {
        if !self.p.jumping || self.p.flying {
            self.p.no_jump_delay = 0;
            return Ok(());
        }
        let in_lava = self.p.in_lava();
        let height = self.p.fluid_height(in_lava);
        let in_water = self.p.was_touching_water && height > 0.0;
        let threshold = horizon_world::swimming::fluid_jump_threshold(self.p.pose.size().1);
        let on_ground = self.p.ground.on_ground;
        if in_water && !(on_ground && height <= threshold) {
            self.p.velocity.y += f64::from(0.04f32);
        } else if in_lava && !(on_ground && self.p.fluid_height(true) <= threshold) {
            self.p.velocity.y += f64::from(0.04f32);
        } else if (on_ground || in_water && height <= threshold) && self.p.no_jump_delay == 0 {
            living_motion::jump_from_ground(self)?;
            self.p.no_jump_delay = 10;
        }
        Ok(())
    }

    /// Player.travel: a swimmer follows its look up and down; then water or
    /// lava travel, else air travel.
    fn travel(&mut self, input: Vec3) -> Res<()> {
        let mut gate = MoveGate::new();
        if self.p.swimming {
            let look_y = horizon_world::view_direction::view_vector(self.p.pitch, self.p.yaw).y;
            let pos = self.p.position;
            let near_surface = BlockPos::new(pos.x.floor() as i32, (pos.y + 1.0 - 0.1).floor() as i32, pos.z.floor() as i32);
            if look_y <= 0.0 || self.p.jumping || self.fluid_at(near_surface).kind() != FluidKind::Empty {
                let blend = if look_y < -0.2 { 0.085 } else { 0.06 };
                self.p.velocity.y += (look_y - self.p.velocity.y) * blend;
            }
        }
        if !self.p.flying && (self.p.was_touching_water || self.p.in_lava()) {
            living_fluid::travel_in_fluid(self, &mut gate, input)
        } else {
            living_air::travel_in_air(self, &mut gate, input)
        }
    }

    /// Entity.applyEffectsFromBlocks for movement: stepping on slime, and
    /// the blocks swept along this tick's moves that slow the player
    /// (cobweb, sweet berry bush, powder snow), each once. Ported from
    /// Horizon's `effects_from_blocks` and `block_contact::sweep_*`.
    fn effects_from_blocks(&mut self, old_position: Vec3) -> Res<()> {
        use horizon_core::geometry::Axis;
        use horizon_world::entity_move::MovementRecord;
        let mut moves: Vec<MovementRecord> = self.p.history.records().iter().copied().collect();
        self.p.history.clear();
        let position = self.p.position;
        match moves.last() {
            None => moves.push(MovementRecord { from: old_position, to: position, original: None }),
            Some(last) if last.to.distance_squared(position) > f64::from(9.999_999_4e-11_f32) => {
                moves.push(MovementRecord { from: last.to, to: position, original: None })
            }
            _ => {}
        }
        // Block.stepOn: a slime block slows a walker that is not sneaking.
        if self.p.ground.on_ground && !self.p.shift_key_down {
            let on = self.support(movement_support::LEGACY_SUPPORT_OFFSET)?;
            if self.tags.get(self.state(on)).slime {
                let dy = self.p.velocity.y.abs();
                if dy < 0.1 {
                    let scale = 0.4 + dy * 0.2;
                    self.p.velocity.x *= scale;
                    self.p.velocity.z *= scale;
                }
            }
        }
        let mut visited: Vec<BlockPos> = Vec::new();
        let mut stuck: Option<Vec3> = None;
        let feet_powder_snow = self.tags.get(self.state(self.block_position())).powder_snow;
        let height = self.p.height();
        let bounds_at = |at: Vec3| {
            Aabb::new(Vec3::new(at.x - 0.3, at.y, at.z - 0.3), Vec3::new(at.x + 0.3, at.y + height, at.z + 0.3))
                .deflate(Vec3::new(1.0e-5, 1.0e-5, 1.0e-5))
        };
        for m in moves {
            // Long moves are split per axis in the order they were resolved.
            let mut segments = Vec::new();
            let delta = m.to.subtract(m.from);
            match m.original {
                Some(original) if delta.length_squared() > 0.0 => {
                    let mut from = m.from;
                    for axis in Axis::step_order(original) {
                        let step = delta.component(axis);
                        if step != 0.0 {
                            let to = from.relative(
                                match axis {
                                    Axis::X => Direction::East,
                                    Axis::Y => Direction::Up,
                                    Axis::Z => Direction::South,
                                },
                                step,
                            );
                            segments.push((from, to));
                            from = to;
                        }
                    }
                }
                _ => segments.push((m.from, m.to)),
            }
            if segments.is_empty() {
                segments.push((m.to, m.to));
            }
            for (from, to) in segments {
                let mut hits = Vec::new();
                let _ = horizon_core::geometry::sweep_intersected_blocks(from, to, bounds_at(to), 1_000_000, |p, i| {
                    if i >= 16 {
                        return false;
                    }
                    hits.push(p);
                    true
                });
                for p in hits {
                    if visited.contains(&p) {
                        continue;
                    }
                    visited.push(p);
                    let t = self.tags.get(self.state(p));
                    if t.cobweb {
                        stuck = Some(Vec3::new(0.25, f64::from(0.05_f32), 0.25));
                    } else if t.sweet_berry_bush {
                        stuck = Some(Vec3::new(f64::from(0.8_f32), 0.75, f64::from(0.8_f32)));
                    } else if t.powder_snow && feet_powder_snow {
                        stuck = Some(Vec3::new(f64::from(0.9_f32), 1.5, f64::from(0.9_f32)));
                    }
                }
            }
        }
        // Player.makeStuckInBlock: not while flying.
        if let Some(m) = stuck
            && !self.p.flying
        {
            self.p.fall_distance = 0.0;
            self.p.stuck = m;
        }
        Ok(())
    }

    /// Player.updatePlayerPose: swimming, crouching or standing, whichever
    /// is wanted and fits (crawling when nothing taller fits).
    fn update_pose(&mut self) -> Res<()> {
        if !sim_fits(self.world, self.facts, self.tags, self.p, Pose::Swimming)? {
            return Ok(());
        }
        let wanted = if self.p.swimming {
            Pose::Swimming
        } else if self.p.shift_key_down && !self.p.flying {
            Pose::Crouching
        } else {
            Pose::Standing
        };
        self.p.pose = if sim_fits(self.world, self.facts, self.tags, self.p, wanted)? {
            wanted
        } else if sim_fits(self.world, self.facts, self.tags, self.p, Pose::Crouching)? {
            Pose::Crouching
        } else {
            Pose::Swimming
        };
        Ok(())
    }
}

fn scan<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

impl BlockCollisionWorld for Sim<'_> {
    type Error = String;
    type Chunk = ();
    fn collision_chunk(&mut self, p: ChunkPos) -> Res<Option<()>> {
        Ok(self.world.is_live(p.x, p.z).then_some(()))
    }
    fn collision_block(&mut self, _: (), p: BlockPos) -> Res<CollisionBlock> {
        let state = self.state(p);
        let f = self.facts.get(state);
        Ok(CollisionBlock {
            state: BlockStateId(u32::from(state)),
            large_collision_shape: f.large_collision,
            moving_piston: f.moving_piston,
            // Scaffolding's shape depends on the entity; never skip it.
            empty_shape: self.facts.collision_boxes(state).is_empty() && !f.scaffolding,
        })
    }
    fn is_suffocating(&mut self, _: (), block: CollisionBlock, _: BlockPos) -> Res<bool> {
        Ok(self.facts.get(block.state.0 as u16).flags & crate::facts::SOLID_RENDER != 0)
    }
    fn context_shape(&mut self, block: CollisionBlock, _: BlockPos, _: &CollisionContext<'_>) -> Res<VoxelShape> {
        Ok(self.facts.collision_shape(block.state.0 as u16).clone())
    }
    fn missing_chunks_stay_missing(&self) -> bool {
        true
    }
}

impl EntityMovementWorld for Sim<'_> {
    type Error = String;
    fn entity_collisions(&mut self, _: EntityIdentity, _: Aabb) -> Res<Vec<VoxelShape>> {
        Ok(Vec::new())
    }
    fn movement_border(&mut self, _: EntityIdentity, _: Aabb) -> Res<Option<VoxelShape>> {
        Ok(None)
    }
}

impl MovementBlockWorld for Sim<'_> {
    type Error = String;
    type State = u16;
    fn block_state(&mut self, p: BlockPos) -> Res<u16> {
        Ok(self.state(p))
    }
    fn is_fence(&mut self, s: u16) -> Res<bool> {
        Ok(self.tags.get(s).fence)
    }
    fn is_wall(&mut self, s: u16) -> Res<bool> {
        Ok(self.tags.get(s).wall)
    }
    fn is_fence_gate(&mut self, s: u16) -> Res<bool> {
        Ok(self.tags.get(s).fence_gate)
    }
    fn is_water(&mut self, s: u16) -> Res<bool> {
        Ok(self.facts.get(s).water)
    }
    fn is_bubble_column(&mut self, s: u16) -> Res<bool> {
        Ok(self.facts.get(s).bubble_column)
    }
    fn jump_factor(&mut self, s: u16) -> Res<f32> {
        Ok(self.facts.get(s).jump)
    }
    fn speed_factor(&mut self, s: u16) -> Res<f32> {
        Ok(self.facts.get(s).speed)
    }
}

impl EdgeBackoffWorld for Sim<'_> {
    type Error = String;
    fn max_up_step(&mut self) -> Res<f32> {
        Ok(self.p.attribute(self.facts, "minecraft:step_height") as f32)
    }
    fn staying_on_ground_surface(&mut self) -> Res<bool> {
        Ok(self.p.shift_key_down)
    }
    fn on_ground(&mut self) -> Res<bool> {
        Ok(self.p.ground.on_ground)
    }
    fn no_collision(&mut self, bounds: Aabb) -> Res<bool> {
        let ctx = self.context();
        BlockCollisionScan::any_collision(self, ctx, bounds, false, 1_000_000).map(|hit| !hit).map_err(scan)
    }
}

impl LivingMotionWorld for Sim<'_> {
    type Error = String;
    fn velocity(&self) -> Vec3 {
        self.p.velocity
    }
    fn set_velocity(&mut self, v: Vec3) -> Res<()> {
        self.p.velocity = v;
        Ok(())
    }
    fn jump_strength(&mut self) -> Res<f64> {
        Ok(self.p.attribute(self.facts, "minecraft:jump_strength"))
    }
    fn block_jump_factor(&mut self) -> Res<f32> {
        let loc = self.location();
        movement_support::block_jump_factor(self, loc)
    }
    fn has_jump_boost(&mut self) -> Res<bool> {
        Ok(self.p.effects.jump_boost.is_some())
    }
    fn jump_boost_amplifier(&mut self) -> Res<i32> {
        Ok(self.p.effects.jump_boost.unwrap_or(0))
    }
    fn sprinting(&mut self) -> Res<bool> {
        Ok(self.p.sprinting)
    }
    fn yaw(&mut self) -> Res<f32> {
        Ok(self.p.yaw)
    }
    fn mark_needs_sync(&mut self) {}
    fn no_gravity(&mut self) -> Res<bool> {
        Ok(false)
    }
    fn gravity_attribute(&mut self) -> Res<f64> {
        Ok(self.p.attribute(self.facts, "minecraft:gravity"))
    }
    fn has_slow_falling(&mut self) -> Res<bool> {
        Ok(self.p.effects.slow_falling)
    }
    fn controlling_passenger_is_player(&mut self) -> Res<bool> {
        Ok(false)
    }
    fn speed(&mut self) -> Res<f32> {
        Ok(self.p.attribute(self.facts, "minecraft:movement_speed") as f32)
    }
    fn omnidirectional_air_mover(&mut self) -> Res<bool> {
        Ok(false)
    }
    fn air_drag_modifier(&mut self) -> Res<f64> {
        Ok(self.p.attribute(self.facts, "minecraft:air_drag_modifier"))
    }
}

impl LivingAirWorld for Sim<'_> {
    type Error = String;
    fn movement_support_position(&mut self) -> Res<BlockPos> {
        self.support(movement_support::MOVEMENT_SUPPORT_OFFSET)
    }
    fn on_ground(&mut self) -> Res<bool> {
        Ok(self.p.ground.on_ground)
    }
    fn block_friction(&mut self, p: BlockPos) -> Res<f32> {
        Ok(self.facts.get(self.state(p)).friction)
    }
    fn friction_modifier(&mut self) -> Res<f64> {
        Ok(self.p.attribute(self.facts, "minecraft:friction_modifier"))
    }
    fn speed(&mut self) -> Res<f32> {
        Ok(self.p.attribute(self.facts, "minecraft:movement_speed") as f32)
    }
    /// Player.getFlyingSpeed when not flying.
    fn flying_speed(&mut self) -> Res<f32> {
        Ok(if self.p.sprinting { 0.025999999 } else { 0.02 })
    }
    fn yaw(&mut self) -> Res<f32> {
        Ok(self.p.yaw)
    }
    fn velocity(&self) -> Vec3 {
        self.p.velocity
    }
    fn set_velocity(&mut self, v: Vec3) -> Res<()> {
        self.p.velocity = v;
        Ok(())
    }
    /// Player.onClimbable over LivingEntity.onClimbable (never while flying
    /// or as a spectator): the climbable tag, or an open trapdoor over a ladder.
    fn on_climbable(&mut self) -> Res<bool> {
        if self.p.flying {
            return Ok(false);
        }
        let pos = self.block_position();
        let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
        Ok(self.tags.climbable(self.state(pos), self.state(below)))
    }
    fn reset_fall_distance(&mut self) -> Res<()> {
        self.p.fall_distance = 0.0;
        Ok(())
    }
    fn in_scaffolding(&mut self) -> Res<bool> {
        let pos = self.block_position();
        Ok(self.tags.get(self.state(pos)).scaffolding)
    }
    fn suppressing_ladder_slide(&mut self) -> Res<bool> {
        Ok(self.p.shift_key_down && !self.p.flying)
    }
    fn is_player_class(&self) -> bool {
        true
    }
    fn move_self(&mut self, gate: &mut MoveGate, movement: Vec3) -> Res<()> {
        gate.arm(MoverType::SelfMovement, movement);
        entity_move::move_entity(self, MoverType::SelfMovement, gate.delta())
    }
    fn horizontal_collision(&self) -> bool {
        self.p.collision.horizontal
    }
    fn jumping(&self) -> bool {
        self.p.jumping
    }
    fn was_in_powder_snow(&self) -> bool {
        false
    }
    fn can_walk_powder_snow(&mut self) -> Res<bool> {
        Ok(false)
    }
    fn levitation_amplifier(&mut self) -> Res<Option<i32>> {
        Ok(self.p.effects.levitation)
    }
    fn is_client_side(&mut self) -> Res<bool> {
        Ok(true)
    }
    fn has_chunk_at(&mut self, p: BlockPos) -> Res<bool> {
        Ok(self.world.is_live(p.x >> 4, p.z >> 4))
    }
    fn effective_gravity(&mut self) -> Res<f64> {
        living_motion::effective_gravity(self)
    }
    fn y(&self) -> f64 {
        self.p.position.y
    }
    fn minimum_y(&mut self) -> Res<i32> {
        Ok(self.world.min_y)
    }
    fn discard_friction(&mut self) -> Res<bool> {
        Ok(false)
    }
    fn air_drag_modifier(&mut self) -> Res<f64> {
        Ok(self.p.attribute(self.facts, "minecraft:air_drag_modifier"))
    }
    fn omnidirectional_air_mover(&mut self) -> Res<bool> {
        Ok(false)
    }
}

impl RestitutionWorld for Sim<'_> {
    type Error = String;
    fn suppressing_bounce(&mut self) -> Res<bool> {
        Ok(self.p.shift_key_down)
    }
    fn entity_bounciness(&mut self) -> Res<f64> {
        Ok(self.p.attribute(self.facts, "minecraft:bounciness"))
    }
    fn velocity(&mut self) -> Res<Vec3> {
        Ok(self.p.velocity)
    }
    fn effective_gravity(&mut self) -> Res<f64> {
        living_motion::effective_gravity(self)
    }
    fn block_suppresses_bounce(&mut self, _: BlockStateId) -> Res<bool> {
        Ok(false)
    }
    fn block_bounce_restitution(&mut self, s: BlockStateId) -> Res<f32> {
        Ok(self.facts.get(s.0 as u16).bounce)
    }
    fn air_drag(&mut self) -> Res<f32> {
        living_motion::air_drag(self)
    }
    fn movement_support_position(&mut self) -> Res<BlockPos> {
        self.support(movement_support::MOVEMENT_SUPPORT_OFFSET)
    }
    fn bounce_on(&mut self, _: BlockStateId, _: BlockPos, _: f64, movement: Vec3) -> Res<Vec3> {
        Ok(movement)
    }
    fn bounce_event(&mut self) -> Res<()> {
        Ok(())
    }
    fn mark_position_for_sync(&mut self) {}
    fn set_velocity(&mut self, v: Vec3) -> Res<()> {
        self.p.velocity = v;
        Ok(())
    }
}

impl EntityMoveWorld for Sim<'_> {
    type Error = String;
    fn no_physics(&self) -> bool {
        false
    }
    fn position(&self) -> Vec3 {
        self.p.position
    }
    fn set_position(&mut self, position: Vec3) -> Res<()> {
        self.p.position = position;
        Ok(())
    }
    fn record_movement(&mut self, _: MoverType, _: Vec3) -> Res<()> {
        Ok(())
    }
    fn collision_flags(&self) -> CollisionFlags {
        self.p.collision
    }
    fn set_collision_flags(&mut self, flags: CollisionFlags) {
        self.p.collision = flags;
    }
    fn limit_piston_movement(&mut self, movement: Vec3) -> Res<Vec3> {
        Ok(movement)
    }
    fn stuck_multiplier(&self) -> Vec3 {
        self.p.stuck
    }
    fn set_stuck_multiplier(&mut self, value: Vec3) {
        self.p.stuck = value;
    }
    fn velocity(&mut self) -> Res<Vec3> {
        Ok(self.p.velocity)
    }
    fn set_velocity(&mut self, v: Vec3) -> Res<()> {
        self.p.velocity = v;
        Ok(())
    }
    fn back_off_edge(&mut self, movement: Vec3, mover: MoverType) -> Res<Vec3> {
        let input = EdgeBackoffInput {
            movement,
            bounds: self.p.bounds(),
            flying: self.p.flying,
            self_or_player: matches!(mover, MoverType::SelfMovement | MoverType::Player),
            fall_distance: self.p.fall_distance,
            query_budget: 1_000_000,
        };
        edge_backoff::back_off_from_edge(self, input).map_err(scan)
    }
    fn collide(&mut self, movement: Vec3) -> Res<Vec3> {
        let max_step = self.p.attribute(self.facts, "minecraft:step_height") as f32;
        let request = MovementRequest {
            entity: EntityIdentity(0),
            context: self.context(),
            bounds: self.p.bounds(),
            movement,
            max_step,
            on_ground: self.p.ground.on_ground,
            candidate_budget: 1_000_000,
        };
        world_movement::resolve_world_movement(self, request).map_err(scan)
    }
    fn fall_distance(&self) -> f64 {
        self.p.fall_distance
    }
    fn fall_reset_clip(&mut self, _: Vec3, _: Vec3) -> Res<bool> {
        Ok(false)
    }
    fn reset_fall_distance(&mut self) -> Res<()> {
        self.p.fall_distance = 0.0;
        Ok(())
    }
    fn movement_history(&mut self) -> &mut MovementHistory {
        &mut self.p.history
    }
    fn locally_authoritative(&mut self) -> Res<bool> {
        Ok(true)
    }
    fn set_on_ground_with_movement(&mut self, below: bool, horizontal: bool, movement: Vec3) -> Res<()> {
        let mut ground = self.p.ground;
        let (position, bounds, ctx) = (self.p.position, self.p.bounds(), self.context());
        let result = ground.set_with_movement(below, horizontal, bounds, Some(movement), |b| {
            find_supporting_block(self, ctx, position, b, 1_000_000).map_err(scan)
        });
        self.p.ground = ground;
        result
    }
    /// LocalPlayer.isHorizontalCollisionMinor.
    fn minor_horizontal_collision(&mut self, movement: Vec3) -> Res<bool> {
        use horizon_core::geometry::trig;
        let rad = self.p.yaw * (std::f32::consts::PI / 180.0);
        let sin = f64::from(trig::sin(f64::from(rad)));
        let cos = f64::from(trig::cos(f64::from(rad)));
        let (xxa, zza) = (f64::from(self.p.applied_input[0]), f64::from(self.p.applied_input[1]));
        let gx = xxa * cos - zza * sin;
        let gz = zza * cos + xxa * sin;
        let a = gx * gx + gz * gz;
        let m = movement.x * movement.x + movement.z * movement.z;
        if a < f64::from(1.0e-5_f32) || m < f64::from(1.0e-5_f32) {
            return Ok(false);
        }
        let dot = gx * movement.x + gz * movement.z;
        Ok(horizon_core::jmath::acos(dot / (a * m).sqrt()) < f64::from(0.13962634_f32))
    }
    fn legacy_on_position(&mut self) -> Res<BlockPos> {
        self.support(movement_support::LEGACY_SUPPORT_OFFSET)
    }
    fn block_state(&mut self, p: BlockPos) -> Res<BlockStateId> {
        Ok(BlockStateId(u32::from(self.state(p))))
    }
    fn on_ground(&mut self) -> Res<bool> {
        Ok(self.p.ground.on_ground)
    }
    /// Entity.checkFallDamage: the server deals the damage; the client only
    /// keeps the distance.
    fn check_fall_damage(&mut self, dy: f64, on_ground: bool, _: BlockStateId, _: BlockPos) -> Res<()> {
        if on_ground {
            self.p.fall_distance = 0.0;
        } else if dy < 0.0 {
            self.p.fall_distance -= dy;
        }
        Ok(())
    }
    fn removed(&mut self) -> Res<bool> {
        Ok(false)
    }
    fn can_simulate(&mut self) -> Res<bool> {
        Ok(true)
    }
    fn restitute(&mut self, state: BlockStateId, x: bool, z: bool, resolved: Vec3) -> Res<()> {
        let input = RestitutionInput {
            block: state,
            collided_x: x,
            collided_z: z,
            vertical_collision: self.p.collision.vertical,
            collision_below: self.p.collision.below,
            living: true,
            resolved_movement: resolved,
            fall_distance: self.p.fall_distance,
        };
        movement_restitution::restitute_movement(self, input)
    }
    fn client_side(&mut self) -> Res<bool> {
        Ok(true)
    }
    fn movement_emission(&mut self) -> Res<MovementEmission> {
        Ok(MovementEmission::None)
    }
    fn passenger(&mut self) -> Res<bool> {
        Ok(false)
    }
    fn apply_movement_emission(&mut self, _: MovementEmission, _: Vec3, _: BlockPos, _: BlockStateId) -> Res<()> {
        Ok(())
    }
    fn block_speed_factor(&mut self) -> Res<f32> {
        let loc = self.location();
        let efficiency = self.p.attribute(self.facts, "minecraft:movement_efficiency") as f32;
        movement_support::player_block_speed_factor(self, loc, self.p.flying, efficiency)
    }
}

impl FluidMembership for Sim<'_> {
    fn fluid_in_tag(&self, kind: FluidKind, tag: FluidTagId) -> bool {
        is_tagged(kind, tag)
    }
}

impl CurrentTarget for Sim<'_> {
    type Error = String;
    fn is_player_class(&self) -> bool {
        true
    }
    fn velocity(&mut self) -> Res<Vec3> {
        Ok(self.p.velocity)
    }
    fn add_delta_movement(&mut self, delta: Vec3) -> Res<()> {
        // Entity.addDeltaMovement keeps only finite values.
        let v = self.p.velocity;
        let sum = Vec3::new(v.x + delta.x, v.y + delta.y, v.z + delta.z);
        if delta.is_finite() && sum.is_finite() {
            self.p.velocity = sum;
        }
        Ok(())
    }
}

impl FluidInteractionWorld for Sim<'_> {
    type Error = String;
    type Chunk = ();
    /// Entity.getFluidInteractionBox: the box less 0.001.
    fn interaction_box(&mut self) -> Res<Option<Aabb>> {
        Ok(Some(self.p.bounds().deflate(Vec3::new(0.001, 0.001, 0.001))))
    }
    fn loaded_chunk(&mut self, x: i32, z: i32) -> Res<Option<()>> {
        Ok(self.world.is_live(x, z).then_some(()))
    }
    fn chunk_sections(&mut self, _: ()) -> Res<FluidSections<'_>> {
        Ok(FluidSections { minimum_section_y: self.world.min_y >> 4, has_fluid: &self.all_sections })
    }
    fn bounding_box_min_y(&self) -> f64 {
        self.p.position.y
    }
    fn block_x(&self) -> i32 {
        self.p.position.x.floor() as i32
    }
    fn eye_y(&mut self) -> Res<f64> {
        Ok(self.p.position.y + self.p.eye_height())
    }
    fn block_z(&self) -> i32 {
        self.p.position.z.floor() as i32
    }
    fn fluid_state(&mut self, p: BlockPos) -> Res<FluidState> {
        Ok(self.fluid_at(p))
    }
    fn fluid_height(&mut self, f: FluidState, p: BlockPos) -> Res<f32> {
        f.height_at(self, [p.x, p.y, p.z])
    }
    fn camera_height(&mut self, f: FluidState, p: BlockPos) -> Res<f32> {
        f.camera_height_at(self, [p.x, p.y, p.z])
    }
    fn flow(&mut self, f: FluidState, p: BlockPos) -> Res<Vec3> {
        fluid_flow::flow_at(self, f, p)
    }
}

impl EntityFluidTickWorld for Sim<'_> {
    /// Player.isPushedByFluid: not while flying.
    fn is_pushed_by_fluid(&mut self) -> Res<bool> {
        Ok(!self.p.flying)
    }
    fn reset_fall_distance(&mut self) -> Res<()> {
        self.p.fall_distance = 0.0;
        Ok(())
    }
    fn was_touching_water(&self) -> bool {
        self.p.was_touching_water
    }
    fn first_tick(&self) -> bool {
        self.p.first_tick
    }
    /// The splash is sound and particles only.
    fn water_splash(&mut self) -> Res<()> {
        Ok(())
    }
    fn set_was_touching_water(&mut self, value: bool) {
        self.p.was_touching_water = value;
    }
    fn fast_lava(&mut self) -> Res<bool> {
        Ok(self.p.fast_lava)
    }
}

impl FluidHeightWorld for Sim<'_> {
    type Error = String;
    fn fluid(&mut self, p: [i32; 3]) -> Res<FluidState> {
        Ok(self.fluid_at(BlockPos::new(p[0], p[1], p[2])))
    }
    fn sturdy_down(&mut self, p: [i32; 3]) -> Res<bool> {
        Ok(self.facts.get(self.state(BlockPos::new(p[0], p[1], p[2]))).sturdy & 1 != 0)
    }
}

impl FluidFlowWorld for Sim<'_> {
    type Error = String;
    type Block = u16;
    fn fluid(&mut self, p: BlockPos) -> Res<FluidState> {
        Ok(self.fluid_at(p))
    }
    fn block(&mut self, p: BlockPos) -> Res<u16> {
        Ok(self.state(p))
    }
    fn blocks_fluid_flow(&self, s: u16) -> bool {
        self.tags.get(s).blocks_fluid_flow
    }
    fn is_ice_class(&self, s: u16) -> bool {
        self.facts.get(s).flags & crate::facts::ICE != 0
    }
    fn is_face_sturdy(&mut self, s: u16, _: BlockPos, d: Direction) -> Res<bool> {
        Ok(self.facts.get(s).sturdy & 1 << d as u8 != 0)
    }
}

impl LivingFluidWorld for Sim<'_> {
    fn in_water(&mut self) -> Res<bool> {
        Ok(self.p.was_touching_water)
    }
    fn sprinting(&mut self) -> Res<bool> {
        Ok(self.p.sprinting)
    }
    fn water_slow_down(&mut self) -> Res<f32> {
        Ok(0.8)
    }
    fn water_movement_efficiency(&mut self) -> Res<f64> {
        Ok(self.p.attribute(self.facts, "minecraft:water_movement_efficiency"))
    }
    fn dolphins_grace(&mut self) -> Res<bool> {
        Ok(self.p.effects.dolphins_grace)
    }
    fn fluid_height(&mut self, tag: TravelFluidTag) -> Res<f64> {
        Ok(self.p.fluid_height(tag == TravelFluidTag::Lava))
    }
    fn fluid_jump_threshold(&mut self) -> Res<f64> {
        Ok(horizon_world::swimming::fluid_jump_threshold(self.p.pose.size().1))
    }
    fn is_free(&mut self, v: Vec3) -> Res<bool> {
        let b = self.p.bounds().move_by(v);
        let ctx = self.context();
        let blocked = BlockCollisionScan::any_collision(self, ctx, b, false, 1_000_000).map_err(scan)?;
        Ok(!blocked && !self.has_liquid(b))
    }
    fn is_vehicle(&mut self) -> Res<bool> {
        Ok(false)
    }
    fn can_float_while_ridden(&mut self) -> Res<bool> {
        Ok(false)
    }
}

#[cfg(test)]
mod tests;
