//! Breaking and using blocks: vanilla's `Minecraft.startAttack`,
//! `continueAttack` and `startUseItem` with `MultiPlayerGameMode`'s
//! `startDestroyBlock`, `continueDestroyBlock`, `stopDestroyBlock`,
//! `useItemOn` and `useItem`, following Horizon's port of them
//! (`horizon-client/src/game/network/remote/mining.rs`, LGPL-3.0-or-later).
//!
//! Breaks are predicted (the block turns to air at once, and the server's
//! answer is applied when it acknowledges the action); placements are not:
//! the placed block arrives from the server a round trip later.

use crate::{Res, Session};
use horizon_core::geometry::{BlockHit, Direction, Vec3};
use horizon_protocol::{
    connection::ConnWriter,
    item::{Component, Stack, component},
    packets::{Empty, play},
};
use sb_physics::mining::{self, BlockSet, Digger, Tool};
use sb_world::StateId;
use std::collections::HashMap;

/// The mouse buttons for one tick: held, and presses since the last tick.
#[derive(Clone, Copy, Debug, Default)]
pub struct Buttons {
    pub attack: bool,
    pub attack_presses: u8,
    pub use_held: bool,
    pub use_presses: u8,
}

/// A break in progress (`MultiPlayerGameMode.destroyBlockPos` and friends).
#[derive(Clone, Copy, Debug)]
struct Destroying {
    pos: [i32; 3],
    face: u8,
    progress: f32,
    /// The item network id the break began with (sameDestroyTarget).
    item: Option<i32>,
}

#[derive(Default)]
pub struct Interaction {
    destroying: Option<Destroying>,
    is_destroying: bool,
    destroy_delay: i32,
    miss_time: i32,
    right_click_delay: i32,
    /// Predicted blocks: position -> (sequence, predicted state, the server's state if it sent one).
    predicted: HashMap<[i32; 3], (i32, StateId, Option<StateId>)>,
    /// The block the crosshair is on: position and outline bounds (for drawing).
    pub target: Option<([i32; 3], [f64; 6])>,
    /// How far the current break is (0-1), for drawing.
    pub breaking: Option<f32>,
}

fn face_id(d: Direction) -> u8 {
    // The 3D data value: down, up, north, south, west, east.
    match d {
        Direction::Down => 0,
        Direction::Up => 1,
        Direction::North => 2,
        Direction::South => 3,
        Direction::West => 4,
        Direction::East => 5,
    }
}

impl Session<'_> {
    /// The stack in an inventory slot (hotbar 36-44, offhand 45).
    fn stack(&self, slot: usize) -> Option<&Stack> {
        self.inventory_raw.get(slot).and_then(Option::as_ref)
    }

    fn held_slot(&self) -> usize {
        36 + usize::from(self.selected)
    }

    /// The stack's `tool` component: its own, or its item's default.
    fn tool_of(&self, stack: Option<&Stack>) -> Option<Tool> {
        let stack = stack?;
        let (_, Some(facts)) = self.blocks? else { return None };
        if stack.removed.contains(&component::TOOL) {
            return None;
        }
        if let Some(Component::Raw(bytes)) = stack.component(component::TOOL) {
            let (table, _) = self.blocks?;
            return Tool::from_wire(bytes, |id| {
                table.blocks().get(usize::try_from(id).ok()?).map(|b| b.name.to_string())
            });
        }
        facts.item_tools.get(usize::try_from(stack.item).ok()?).cloned().flatten()
    }

    /// Whether `state` is in a tool rule's block set (the server's tags).
    fn in_set(&self, state: StateId, set: &BlockSet) -> bool {
        let Some((table, _)) = self.blocks else { return false };
        match set {
            BlockSet::Tag(tag) => {
                let Some(block) = table.block_index(state) else { return false };
                self.registries
                    .tag("minecraft:block", tag)
                    .is_some_and(|ids| ids.contains(&i32::from(block)))
            }
            BlockSet::Blocks(names) => table.name(state).is_some_and(|n| names.iter().any(|b| b == n)),
        }
    }

    /// `BlockState.getDestroyProgress` for the local player and the held item.
    fn destroy_progress(&self, state: StateId) -> f32 {
        let (Some((_, Some(facts))), Some(p)) = (self.blocks, &self.player) else { return 0.0 };
        let f = facts.get(state);
        if f.hardness.is_nan() {
            return 0.0;
        }
        let tool = self.tool_of(self.stack(self.held_slot()));
        let digger = Digger {
            on_ground: p.ground.on_ground,
            eye_in_water: p.was_eye_in_water,
            haste: p.effects.haste,
            conduit_power: p.effects.conduit_power,
            mining_fatigue: p.effects.mining_fatigue,
            efficiency: p.attribute(facts, "minecraft:mining_efficiency"),
            break_speed: p.attribute(facts, "minecraft:block_break_speed"),
            submerged: p.attribute(facts, "minecraft:submerged_mining_speed"),
        };
        mining::destroy_progress(f.hardness, f.needs_tool, tool.as_ref(), |set| self.in_set(state, set), &digger)
    }

    /// Minecraft.pick for blocks: what the crosshair is on.
    fn pick(&self) -> Option<BlockHit> {
        let (Some((_, Some(facts))), Some(p), Some(world)) = (self.blocks, &self.player, &self.world) else {
            return None;
        };
        let eye = Vec3::new(p.position.x, p.position.y + p.eye_height(), p.position.z);
        let range = p.attribute(facts, "minecraft:block_interaction_range");
        mining::pick_block(world, facts, eye, mining::view_vector(p.yaw, p.pitch), range)
    }

    fn block_at(&self, pos: [i32; 3]) -> StateId {
        self.world.as_ref().and_then(|w| w.block(pos[0], pos[1], pos[2])).unwrap_or(0)
    }

    fn is_air(&self, state: StateId) -> bool {
        match self.blocks {
            Some((_, Some(facts))) => facts.get(state).flags & sb_physics::facts::AIR != 0,
            _ => state == 0,
        }
    }

    fn next_sequence(&mut self) -> i32 {
        self.sequence += 1;
        self.sequence
    }

    /// The client's half of a break: the block becomes air (or its fluid).
    fn predict_break(&mut self, pos: [i32; 3], seq: i32) {
        let Some((table, Some(facts))) = self.blocks else { return };
        let old = self.block_at(pos);
        // A waterlogged block leaves its water.
        let after = if facts.get(old).flags & sb_physics::facts::FLUID == 0 {
            0
        } else {
            table.by_name("minecraft:water").map_or(0, |b| b.default)
        };
        if let Some(w) = &mut self.world {
            w.set_block(pos[0], pos[1], pos[2], after);
        }
        self.interaction.predicted.insert(pos, (seq, after, None));
    }

    pub(crate) fn interaction_predicted_empty(&self) -> bool {
        self.interaction.predicted.is_empty()
    }

    /// After the world applied a block packet: predicted blocks keep their
    /// prediction until acknowledged, remembering what the server said.
    pub(crate) fn keep_predictions(&mut self) {
        let Some(w) = &mut self.world else { return };
        for (pos, (_, predicted, server)) in &mut self.interaction.predicted {
            let now = w.block(pos[0], pos[1], pos[2]).unwrap_or(0);
            if now != *predicted {
                *server = Some(now);
                w.set_block(pos[0], pos[1], pos[2], *predicted);
            }
        }
    }

    /// ClientboundBlockChangedAckPacket: the server's answer stands.
    pub(crate) fn acknowledge(&mut self, sequence: i32) {
        let done: Vec<[i32; 3]> =
            self.interaction.predicted.iter().filter(|(_, (s, _, _))| *s <= sequence).map(|(p, _)| *p).collect();
        for pos in done {
            if let Some((_, _, Some(server))) = self.interaction.predicted.remove(&pos)
                && let Some(w) = &mut self.world
            {
                w.set_block(pos[0], pos[1], pos[2], server);
            }
        }
    }

    fn punch(c: &mut ConnWriter) -> Res<()> {
        c.send(&play::Serverbound::Punch(Empty).encode())?;
        Ok(())
    }

    fn action(c: &mut ConnWriter, action: i32, pos: [i32; 3], face: u8, sequence: i32) -> Res<()> {
        c.send(&play::Serverbound::PlayerAction(play::PlayerAction { action, pos, direction: face, sequence }).encode())?;
        Ok(())
    }

    fn game_mode(&self) -> i32 {
        self.player.as_ref().map_or(0, |p| p.game_mode)
    }

    /// The held item may break blocks: not a sword in creative
    /// (`Item.canDestroyBlock` via the tool's `can_destroy_blocks_in_creative`).
    fn can_destroy(&self) -> bool {
        self.game_mode() != 1 || self.tool_of(self.stack(self.held_slot())).is_none_or(|t| t.creative)
    }

    /// One tick of the mouse buttons (Minecraft.handleKeybinds), before the
    /// player moves. Also updates the crosshair target for drawing.
    pub fn interact(&mut self, c: &mut ConnWriter, b: Buttons) -> Res<()> {
        // Minecraft.tick: rightClickDelay counts down at the start of the tick.
        if self.interaction.right_click_delay > 0 {
            self.interaction.right_click_delay -= 1;
        }
        let ready = self.player.is_some() && self.world.is_some() && self.health > 0.0 && self.menu.is_none();
        if !ready {
            self.stop_destroy(c)?;
            self.interaction.target = None;
            self.interaction.breaking = None;
            return Ok(());
        }
        let mut instant = false;
        for _ in 0..b.attack_presses {
            instant |= self.start_attack(c)?;
        }
        for _ in 0..b.use_presses {
            self.start_use(c)?;
        }
        if b.use_held && self.interaction.right_click_delay == 0 {
            self.start_use(c)?;
        }
        self.continue_attack(c, !instant && b.attack)?;
        // Minecraft.tick counts missTime down after handleKeybinds.
        if self.interaction.miss_time > 0 {
            self.interaction.miss_time -= 1;
        }
        // For drawing.
        let hit = self.pick();
        self.interaction.target = hit.and_then(|h| {
            let pos = [h.block.x, h.block.y, h.block.z];
            let (_, Some(facts)) = self.blocks? else { return None };
            let boxes = facts.outline_boxes(self.block_at(pos));
            let mut b = [f64::MAX, f64::MAX, f64::MAX, f64::MIN, f64::MIN, f64::MIN];
            for o in boxes {
                for a in 0..3 {
                    b[a] = b[a].min(o[a]);
                    b[a + 3] = b[a + 3].max(o[a + 3]);
                }
            }
            (!boxes.is_empty()).then_some((pos, b))
        });
        self.interaction.breaking =
            self.interaction.destroying.filter(|_| self.interaction.is_destroying).map(|d| d.progress.min(1.0));
        Ok(())
    }

    /// Minecraft.startAttack (blocks; entities are not attacked yet).
    /// Returns whether the block broke at once.
    fn start_attack(&mut self, c: &mut ConnWriter) -> Res<bool> {
        if self.interaction.miss_time > 0 || self.game_mode() == 3 {
            return Ok(false);
        }
        let mut instant = false;
        match self.pick().filter(|h| !self.is_air(self.block_at([h.block.x, h.block.y, h.block.z]))) {
            Some(hit) => {
                self.destroy(c, &hit, true)?;
                instant = self.is_air(self.block_at([hit.block.x, hit.block.y, hit.block.z]));
            }
            None => {
                // MISS: survival waits 10 ticks before the next attack.
                if self.game_mode() != 1 {
                    self.interaction.miss_time = 10;
                }
            }
        }
        Self::punch(c)?;
        Ok(instant)
    }

    /// Minecraft.continueAttack.
    fn continue_attack(&mut self, c: &mut ConnWriter, down: bool) -> Res<()> {
        if !down {
            self.interaction.miss_time = 0;
        }
        if self.interaction.miss_time > 0 {
            return Ok(());
        }
        match self.pick().filter(|_| down) {
            Some(hit) => {
                let pos = [hit.block.x, hit.block.y, hit.block.z];
                if self.is_air(self.block_at(pos)) {
                    self.interaction.is_destroying = false;
                } else if self.destroy(c, &hit, false)? {
                    Self::punch(c)?;
                }
            }
            None => self.stop_destroy(c)?,
        }
        Ok(())
    }

    /// MultiPlayerGameMode.stopDestroyBlock.
    fn stop_destroy(&mut self, c: &mut ConnWriter) -> Res<()> {
        if !std::mem::take(&mut self.interaction.is_destroying) {
            return Ok(());
        }
        if let Some(d) = &mut self.interaction.destroying {
            d.progress = 0.0;
            Self::action(c, 2, d.pos, 0, 0)?;
        }
        Ok(())
    }

    /// startDestroyBlock (`start`) or continueDestroyBlock: whether to swing.
    fn destroy(&mut self, c: &mut ConnWriter, hit: &BlockHit, start: bool) -> Res<bool> {
        let mode = self.game_mode();
        // Spectators and adventure players do not break blocks
        // (Player.blockActionRestricted; can_break items are not modelled).
        if mode == 3 || mode == 2 || !self.can_destroy() {
            return Ok(false);
        }
        let pos = [hit.block.x, hit.block.y, hit.block.z];
        let face = face_id(hit.direction);
        if !start && self.interaction.destroy_delay > 0 {
            self.interaction.destroy_delay -= 1;
            return Ok(true);
        }
        if mode == 1 {
            // Creative: every block breaks at once, five ticks apart.
            let seq = self.next_sequence();
            self.predict_break(pos, seq);
            Self::action(c, 0, pos, face, seq)?;
            self.interaction.destroy_delay = 5;
            return Ok(true);
        }
        let held = self.stack(self.held_slot()).map(|s| s.item);
        let same = self.interaction.destroying.is_some_and(|d| d.pos == pos && d.item == held);
        if start && same && self.interaction.is_destroying {
            return Ok(true);
        }
        let state = self.block_at(pos);
        let progress = self.destroy_progress(state);
        if !same || start {
            // A running break on another block is aborted first.
            if std::mem::take(&mut self.interaction.is_destroying)
                && let Some(old) = self.interaction.destroying.take()
            {
                Self::action(c, 2, old.pos, face, 0)?;
            }
            let seq = self.next_sequence();
            Self::action(c, 0, pos, face, seq)?;
            if progress >= 1.0 {
                self.predict_break(pos, seq);
                return Ok(true);
            }
            self.interaction.destroying = Some(Destroying { pos, face, progress: 0.0, item: held });
            self.interaction.is_destroying = true;
            return Ok(true);
        }
        let Some(mut d) = self.interaction.destroying else { return Ok(true) };
        d.progress += progress;
        if d.progress >= 1.0 {
            let seq = self.next_sequence();
            self.predict_break(pos, seq);
            Self::action(c, 3, pos, face, seq)?;
            self.interaction.destroying = Some(Destroying { progress: 0.0, ..d });
            self.interaction.is_destroying = false;
            self.interaction.destroy_delay = 5;
        } else {
            if d.face != face {
                // The crosshair moved to another face of the same block.
                Self::action(c, 1, pos, face, 0)?;
                d.face = face;
            }
            self.interaction.destroying = Some(d);
        }
        Ok(true)
    }

    /// Minecraft.startUseItem for blocks and items (entities are not used yet).
    fn start_use(&mut self, c: &mut ConnWriter) -> Res<()> {
        if self.interaction.is_destroying {
            return Ok(());
        }
        self.interaction.right_click_delay = 4;
        let hit = self.pick();
        for (hand, slot) in [(0, self.held_slot()), (1, 45)] {
            let item = self.stack(slot).map(|s| s.item);
            if let Some(hit) = &hit {
                match self.use_item_on(c, hand, item, hit)? {
                    Used::Consumed | Used::Failed => return Ok(()),
                    Used::Pass => {}
                }
            }
            if item.is_some() {
                // MultiPlayerGameMode.useItem: whether the item's own use
                // passes is up to the item; assume it does not.
                let Some(p) = &self.player else { return Ok(()) };
                let (yaw, pitch) = (p.yaw, p.pitch);
                let seq = self.next_sequence();
                c.send(&play::Serverbound::UseItem(play::UseItem { hand, sequence: seq, yaw, pitch }).encode())?;
                return Ok(());
            }
        }
        Ok(())
    }

    /// MultiPlayerGameMode.useItemOn: the packet always goes; the answer is
    /// guessed from the exported block and item facts.
    fn use_item_on(&mut self, c: &mut ConnWriter, hand: i32, item: Option<i32>, hit: &BlockHit) -> Res<Used> {
        let Some((_, Some(facts))) = self.blocks else { return Ok(Used::Pass) };
        let pos = [hit.block.x, hit.block.y, hit.block.z];
        let state = self.block_at(pos);
        let sneaking = self.player.as_ref().is_some_and(|p| p.shift_key_down);
        let hands_full = self.stack(self.held_slot()).is_some() || self.stack(45).is_some();
        let cursor = [
            (hit.location.x - f64::from(pos[0])) as f32,
            (hit.location.y - f64::from(pos[1])) as f32,
            (hit.location.z - f64::from(pos[2])) as f32,
        ];
        let seq = self.next_sequence();
        c.send(
            &play::Serverbound::UseItemOn(play::UseItemOn {
                hand,
                pos,
                face: i32::from(face_id(hit.direction)),
                cursor,
                inside: hit.inside,
                world_border: false,
                sequence: seq,
            })
            .encode(),
        )?;
        // The block reacts (a chest opens, a door swings) unless sneaking
        // with something in hand.
        if !(sneaking && hands_full) && facts.get(state).interactive {
            return Ok(Used::Consumed);
        }
        let places = item.and_then(|i| facts.item_blocks.get(usize::try_from(i).ok()?).cloned().flatten()).is_some();
        if places {
            // BlockItem.useOn: placed, or failed; either way the click ends.
            // Adventure players may not place.
            return Ok(if self.game_mode() == 2 { Used::Failed } else { Used::Consumed });
        }
        Ok(Used::Pass)
    }
}

enum Used {
    Consumed,
    Failed,
    Pass,
}
