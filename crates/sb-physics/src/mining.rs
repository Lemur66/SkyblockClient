//! How fast the player breaks a block, as vanilla computes it, and where the
//! crosshair points.
//!
//! `BlockBehaviour.getDestroyProgress`, `Player.getDestroySpeed` and the
//! item's `tool` component (`Tool.getMiningSpeed`, `Tool.isCorrectForDrops`),
//! checked against the 26.3 server jar. The server only accepts a finished
//! break once 70% of this progress has really passed
//! (`ServerPlayerGameMode.handleBlockBreakAction`), so the client must not
//! be faster than this.

use crate::facts::BlockFacts;
use horizon_core::{
    geometry::{BlockHit, Vec3, VoxelShape},
    position::BlockPos,
};
use horizon_world::world_ray::{RayBlockMode, RayFluidMode, RayWorld, clip_world};
use sb_world::{StateId, World};

/// The blocks a tool rule applies to: a block tag or a list of blocks.
#[derive(Clone, Debug, PartialEq)]
pub enum BlockSet {
    /// `minecraft:mineable/pickaxe` (without the `#`).
    Tag(String),
    /// Block names, `minecraft:cobweb`.
    Blocks(Vec<String>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolRule {
    pub blocks: BlockSet,
    pub speed: Option<f32>,
    pub correct_for_drops: Option<bool>,
}

/// An item's `tool` component.
#[derive(Clone, Debug, PartialEq)]
pub struct Tool {
    pub rules: Vec<ToolRule>,
    pub default_speed: f32,
    /// `can_destroy_blocks_in_creative` (false for swords, maces, tridents).
    pub creative: bool,
}

impl Tool {
    /// The exporter's form: `{"rules":[["#tag" | [names], speed|null, correct|null]], "default":f, "creative":b}`.
    pub fn from_json(v: &serde_json::Value) -> Option<Self> {
        let rules = v
            .get("rules")?
            .as_array()?
            .iter()
            .map(|r| {
                let blocks = match r.get(0)? {
                    serde_json::Value::String(s) => BlockSet::Tag(s.strip_prefix('#')?.to_owned()),
                    serde_json::Value::Array(a) => {
                        BlockSet::Blocks(a.iter().filter_map(|b| b.as_str().map(str::to_owned)).collect())
                    }
                    _ => return None,
                };
                Some(ToolRule {
                    blocks,
                    speed: r.get(1).and_then(serde_json::Value::as_f64).map(|s| s as f32),
                    correct_for_drops: r.get(2).and_then(serde_json::Value::as_bool),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            rules,
            default_speed: v.get("default")?.as_f64()? as f32,
            creative: v.get("creative")?.as_bool()?,
        })
    }

    /// The component as the server sends it on an item stack
    /// (`Tool.STREAM_CODEC`): rules (a block holder set, an optional speed,
    /// an optional correct-for-drops), the default speed, the damage per
    /// block and whether it breaks blocks in creative. `block_name` names a
    /// block by registry id.
    pub fn from_wire(bytes: &[u8], block_name: impl Fn(i32) -> Option<String>) -> Option<Self> {
        let mut r = Wire(bytes);
        let count = r.varint()?;
        let mut rules = Vec::new();
        for _ in 0..count.min(1024) {
            let size = r.varint()?;
            let blocks = if size == 0 {
                BlockSet::Tag(r.string()?)
            } else {
                let mut names = Vec::new();
                for _ in 0..(size - 1).min(65536) {
                    names.push(block_name(r.varint()?)?);
                }
                BlockSet::Blocks(names)
            };
            let speed = if r.bool()? { Some(r.f32()?) } else { None };
            let correct_for_drops = if r.bool()? { Some(r.bool()?) } else { None };
            rules.push(ToolRule { blocks, speed, correct_for_drops });
        }
        let default_speed = r.f32()?;
        let _damage_per_block = r.varint()?;
        let creative = r.bool()?;
        Some(Self { rules, default_speed, creative })
    }

    /// `Tool.getMiningSpeed`: the first rule with a speed that matches.
    pub fn speed(&self, matches: impl Fn(&BlockSet) -> bool) -> f32 {
        self.rules
            .iter()
            .find(|r| r.speed.is_some() && matches(&r.blocks))
            .and_then(|r| r.speed)
            .unwrap_or(self.default_speed)
    }

    /// `Tool.isCorrectForDrops`: the first rule with an answer that matches.
    pub fn correct_for_drops(&self, matches: impl Fn(&BlockSet) -> bool) -> bool {
        self.rules
            .iter()
            .find(|r| r.correct_for_drops.is_some() && matches(&r.blocks))
            .and_then(|r| r.correct_for_drops)
            .unwrap_or(false)
    }
}

struct Wire<'a>(&'a [u8]);

impl Wire<'_> {
    fn byte(&mut self) -> Option<u8> {
        let (&b, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(b)
    }
    fn varint(&mut self) -> Option<i32> {
        let mut v: u32 = 0;
        for i in 0..5 {
            let b = self.byte()?;
            v |= u32::from(b & 0x7f) << (7 * i);
            if b & 0x80 == 0 {
                return Some(v as i32);
            }
        }
        None
    }
    fn bool(&mut self) -> Option<bool> {
        Some(self.byte()? != 0)
    }
    fn f32(&mut self) -> Option<f32> {
        let (b, rest) = self.0.split_first_chunk::<4>()?;
        self.0 = rest;
        Some(f32::from_be_bytes(*b))
    }
    fn string(&mut self) -> Option<String> {
        let len = usize::try_from(self.varint()?).ok()?;
        if self.0.len() < len {
            return None;
        }
        let (s, rest) = self.0.split_at(len);
        self.0 = rest;
        String::from_utf8(s.to_vec()).ok()
    }
}

/// What about the player changes its mining speed.
#[derive(Clone, Copy, Debug)]
pub struct Digger {
    pub on_ground: bool,
    /// Entity.isEyeInFluid(WATER).
    pub eye_in_water: bool,
    pub haste: Option<i32>,
    pub conduit_power: Option<i32>,
    pub mining_fatigue: Option<i32>,
    /// Attributes: mining_efficiency, block_break_speed, submerged_mining_speed.
    pub efficiency: f64,
    pub break_speed: f64,
    pub submerged: f64,
}

/// `BlockBehaviour.getDestroyProgress`: the fraction of the block broken per
/// tick. `matches` says whether the block is in a tool rule's block set.
pub fn destroy_progress(
    hardness: f32,
    needs_tool: bool,
    tool: Option<&Tool>,
    matches: impl Fn(&BlockSet) -> bool,
    d: &Digger,
) -> f32 {
    if hardness == -1.0 {
        return 0.0;
    }
    // Player.hasCorrectToolForDrops / ItemStack.isCorrectToolForDrops.
    let correct = !needs_tool || tool.is_some_and(|t| t.correct_for_drops(&matches));
    // Player.getDestroySpeed.
    let mut speed = tool.map_or(1.0, |t| t.speed(&matches));
    if speed > 1.0 {
        speed += d.efficiency as f32;
    }
    if d.haste.is_some() || d.conduit_power.is_some() {
        let amp = d.haste.unwrap_or(0).max(d.conduit_power.unwrap_or(0));
        speed *= 1.0 + (amp + 1) as f32 * 0.2;
    }
    if let Some(amp) = d.mining_fatigue {
        speed *= 0.3f64.powf(f64::from(amp + 1)) as f32;
    }
    speed *= d.break_speed as f32;
    if d.eye_in_water {
        speed *= d.submerged as f32;
    }
    if !d.on_ground {
        speed /= 5.0;
    }
    speed / hardness / if correct { 30.0 } else { 100.0 }
}

/// `Entity.calculateViewVector` with vanilla's sine table.
pub fn view_vector(yaw: f32, pitch: f32) -> Vec3 {
    use horizon_core::geometry::trig;
    let f = pitch * (std::f64::consts::PI / 180.0) as f32;
    let g = -yaw * (std::f64::consts::PI / 180.0) as f32;
    let (h, i) = (trig::cos(f64::from(g)), trig::sin(f64::from(g)));
    let (j, k) = (trig::cos(f64::from(f)), trig::sin(f64::from(f)));
    Vec3::new(f64::from(i * j), f64::from(-k), f64::from(h * j))
}

struct Outlines<'a> {
    world: &'a World,
    facts: &'a BlockFacts,
}

impl RayWorld for Outlines<'_> {
    type Error = std::convert::Infallible;
    type Block = StateId;
    type Fluid = ();
    fn block_state(&mut self, p: BlockPos) -> Result<StateId, Self::Error> {
        Ok(self.world.block(p.x, p.y, p.z).unwrap_or(0))
    }
    fn fluid_state(&mut self, _: BlockPos) -> Result<(), Self::Error> {
        Ok(())
    }
    fn block_shape(&mut self, state: StateId, _: BlockPos, _: RayBlockMode) -> Result<VoxelShape, Self::Error> {
        Ok(self.facts.outline_shape(state).clone())
    }
    fn interaction_shape(&mut self, _: StateId, _: BlockPos) -> Result<VoxelShape, Self::Error> {
        Ok(VoxelShape::empty())
    }
    fn fluid_is_source(&mut self, _: ()) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn fluid_is_empty(&mut self, _: ()) -> Result<bool, Self::Error> {
        Ok(true)
    }
    fn fluid_is_water(&mut self, _: ()) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn fluid_shape(&mut self, _: (), _: BlockPos) -> Result<VoxelShape, Self::Error> {
        Ok(VoxelShape::empty())
    }
}

/// `Entity.pick` for blocks (outline shapes, no fluids) and Minecraft.pick's
/// range check: the block the crosshair is on, within `range` of `eye`.
pub fn pick_block(world: &World, facts: &BlockFacts, eye: Vec3, view: Vec3, range: f64) -> Option<BlockHit> {
    let end = eye.add_vector(view.scale(range));
    let mut w = Outlines { world, facts };
    let result = clip_world(&mut w, eye, end, RayBlockMode::Outline, RayFluidMode::None, 256).ok()?;
    if result.miss || result.hit.location.distance_squared(eye) > range * range {
        return None;
    }
    Some(result.hit)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digger() -> Digger {
        Digger {
            on_ground: true,
            eye_in_water: false,
            haste: None,
            conduit_power: None,
            mining_fatigue: None,
            efficiency: 0.0,
            break_speed: 1.0,
            submerged: 0.2,
        }
    }

    fn pickaxe() -> Tool {
        Tool {
            rules: vec![
                ToolRule { blocks: BlockSet::Tag("minecraft:incorrect_for_iron_tool".into()), speed: None, correct_for_drops: Some(false) },
                ToolRule { blocks: BlockSet::Tag("minecraft:mineable/pickaxe".into()), speed: Some(6.0), correct_for_drops: Some(true) },
            ],
            default_speed: 1.0,
            creative: true,
        }
    }

    /// Ticks until the summed progress reaches 1 (MultiPlayerGameMode.continueDestroyBlock).
    fn ticks(per_tick: f32) -> u32 {
        let (mut done, mut n) = (0.0f32, 0);
        while done < 1.0 {
            done += per_tick;
            n += 1;
        }
        n
    }

    #[test]
    fn stone_by_hand_and_with_a_pickaxe() {
        let stone = |s: &BlockSet| *s == BlockSet::Tag("minecraft:mineable/pickaxe".into());
        // By hand: 1 / 1.5 / 100 per tick; the float sum reaches 1 on tick 151.
        let hand = destroy_progress(1.5, true, None, stone, &digger());
        assert_eq!(ticks(hand), 151);
        // Iron pickaxe: 6 / 1.5 / 30, 8 ticks.
        let iron = destroy_progress(1.5, true, Some(&pickaxe()), stone, &digger());
        assert_eq!(ticks(iron), 8);
        // In the air: five times slower.
        let air = destroy_progress(1.5, true, Some(&pickaxe()), stone, &Digger { on_ground: false, ..digger() });
        assert!((air * 5.0 - iron).abs() < 1e-6);
        // Haste II (amplifier 1): 1 + 2 * 0.2 = 1.4 times faster.
        let haste = destroy_progress(1.5, true, Some(&pickaxe()), stone, &Digger { haste: Some(1), ..digger() });
        assert!((haste / iron - 1.4).abs() < 1e-5);
        // Bedrock never breaks.
        assert_eq!(destroy_progress(-1.0, false, None, stone, &digger()), 0.0);
    }

    #[test]
    fn tool_from_the_wire() {
        // 1 rule: tag "minecraft:mineable/pickaxe", speed 8.0, correct true; default 1.0, damage 1, creative false.
        let tag = b"minecraft:mineable/pickaxe";
        let mut b = vec![1, 0, tag.len() as u8];
        b.extend_from_slice(tag);
        b.push(1);
        b.extend_from_slice(&8.0f32.to_be_bytes());
        b.extend_from_slice(&[1, 1]);
        b.extend_from_slice(&1.0f32.to_be_bytes());
        b.extend_from_slice(&[1, 0]);
        let t = Tool::from_wire(&b, |_| None).unwrap();
        assert_eq!(t.rules[0].blocks, BlockSet::Tag("minecraft:mineable/pickaxe".into()));
        assert_eq!(t.rules[0].speed, Some(8.0));
        assert_eq!(t.rules[0].correct_for_drops, Some(true));
        assert!(!t.creative);
    }

    #[test]
    fn looking_straight_ahead() {
        let v = view_vector(0.0, 0.0);
        assert!((v.z - 1.0).abs() < 1e-6 && v.x.abs() < 1e-6 && v.y.abs() < 1e-6);
        let down = view_vector(0.0, 90.0);
        assert!((down.y + 1.0).abs() < 1e-6);
    }
}
