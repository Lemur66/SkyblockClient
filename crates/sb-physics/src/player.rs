//! The local player and its tick (LocalPlayer.aiStep through
//! LivingEntity.travel, dry land and air).
//!
//! The movement maths is Horizon's `horizon-world` (travel_in_air,
//! move_entity, jump_from_ground, resolve_world_movement with step-up,
//! back_off_from_edge, ground support, restitution); this file supplies the
//! world those functions ask about: block shapes and properties from
//! [`BlockFacts`], live chunks from [`World`], and the player's fields.

use crate::{
    facts::BlockFacts,
    input,
    sprint::{Conditions, SprintState},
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
    pub crouching: bool,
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
            shift_key_down: false,
            jumping: false,
            no_jump_delay: 0,
            fall_distance: 0.0,
            stuck: Vec3::ZERO,
            food: 20,
            may_fly: false,
            flying: false,
            game_mode: 0,
            sprint_state: SprintState::default(),
            applied_input: [0.0, 0.0],
            history: MovementHistory::default(),
            attributes: HashMap::new(),
        }
    }

    /// Player dimensions: 0.6 wide, 1.8 tall standing, 1.5 crouching.
    pub fn height(&self) -> f64 {
        if self.crouching { 1.5 } else { 1.8 }
    }

    pub fn eye_height(&self) -> f64 {
        if self.crouching { 1.27 } else { 1.62 }
    }

    pub fn bounds(&self) -> Aabb {
        let p = self.position;
        Aabb::new(Vec3::new(p.x - 0.3, p.y, p.z - 0.3), Vec3::new(p.x + 0.3, p.y + self.height(), p.z + 0.3))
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
    pub fn tick(&mut self, keys: Keys, world: &World, facts: &BlockFacts) -> Res<()> {
        // A spectator flies through blocks; the server moves it.
        if self.game_mode == 3 {
            return Ok(());
        }
        // The server only sends chunks around the player: until the one
        // under it arrives, vanilla holds the player still.
        if !world.is_live((self.position.x.floor() as i32) >> 4, (self.position.z.floor() as i32) >> 4) {
            return Ok(());
        }
        // LocalPlayer.aiStep: crouching follows the sneak key (pose fit
        // checks are not modelled: assume crouching always fits).
        self.shift_key_down = keys.shift;
        self.crouching = keys.shift && !self.flying;
        let direction = input::keyboard_direction(keys.forward, keys.backward, keys.left, keys.right);
        // Sprint phase.
        let c = Conditions {
            sprinting: self.sprinting,
            enough_food: self.food > 6,
            may_fly: self.may_fly,
            flying: self.flying,
            slow_item: false,
            moving_slowly: self.crouching,
            on_ground: self.ground.on_ground,
            horizontal_collision: self.collision.horizontal,
            minor_horizontal_collision: self.collision.minor,
        };
        let sprint = self.sprint_state.tick(direction[1], keys.backward, keys.shift, keys.sprint, c);
        if sprint != self.sprinting {
            self.set_sprinting(facts, sprint);
        }
        let sneak = (direction[0] * direction[0] + direction[1] * direction[1] != 0.0 && self.crouching)
            .then(|| self.attribute(facts, "minecraft:sneaking_speed") as f32);
        let modified = input::modify_input(direction, None, sneak);
        self.applied_input = modified;

        // LivingEntity.aiStep (dry).
        if self.no_jump_delay > 0 {
            self.no_jump_delay -= 1;
        }
        let v = &mut self.velocity;
        if v.x * v.x + v.z * v.z < 9.0e-6 {
            (v.x, v.z) = (0.0, 0.0);
        }
        if v.y.abs() < 0.003 {
            v.y = 0.0;
        }
        self.jumping = keys.jump;
        let travel_input = Vec3::new(f64::from(modified[0]), 0.0, f64::from(modified[1]));
        let mut sim = Sim { p: self, world, facts };
        if sim.p.jumping {
            if sim.p.ground.on_ground && sim.p.no_jump_delay == 0 {
                living_motion::jump_from_ground(&mut sim)?;
                sim.p.no_jump_delay = 10;
            }
        } else {
            sim.p.no_jump_delay = 0;
        }
        let mut gate = MoveGate::new();
        living_air::travel_in_air(&mut sim, &mut gate, travel_input)?;
        // Player.tick: x and z stay inside the world.
        self.position.x = self.position.x.clamp(-2.9999999E7, 2.9999999E7);
        self.position.z = self.position.z.clamp(-2.9999999E7, 2.9999999E7);
        Ok(())
    }
}

/// The world as the movement functions see it, for one tick.
struct Sim<'a> {
    p: &'a mut Player,
    world: &'a World,
    facts: &'a BlockFacts,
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
        Ok(self.facts.get(s).fence)
    }
    fn is_wall(&mut self, s: u16) -> Res<bool> {
        Ok(self.facts.get(s).wall)
    }
    fn is_fence_gate(&mut self, s: u16) -> Res<bool> {
        Ok(self.facts.get(s).fence_gate)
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
        Ok(false)
    }
    fn jump_boost_amplifier(&mut self) -> Res<i32> {
        Ok(0)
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
        Ok(false)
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
    fn on_climbable(&mut self) -> Res<bool> {
        let pos = self.location().block_position;
        Ok(!self.p.flying && self.facts.get(self.state(pos)).climbable)
    }
    fn reset_fall_distance(&mut self) -> Res<()> {
        self.p.fall_distance = 0.0;
        Ok(())
    }
    fn in_scaffolding(&mut self) -> Res<bool> {
        let pos = self.location().block_position;
        Ok(self.facts.get(self.state(pos)).scaffolding)
    }
    fn suppressing_ladder_slide(&mut self) -> Res<bool> {
        Ok(self.p.shift_key_down)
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
        Ok(None)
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

#[cfg(test)]
mod tests;
