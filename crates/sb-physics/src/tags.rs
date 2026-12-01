//! Block tags the movement rules ask about, per state.
//!
//! They come from the server (`ClientboundUpdateTagsPacket`, block registry
//! ids); a tag the server did not send falls back to vanilla's own members,
//! matched by name. The trapdoor and ladder rule of `LivingEntity.onClimbable`
//! is ported from Horizon's `horizon-world/src/climbing.rs` (LGPL-3.0-or-later).

use sb_world::{BlockTable, StateId};

/// Horizontal facing: north, south, west, east.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Facing {
    North,
    South,
    West,
    East,
}

impl Facing {
    fn parse(v: Option<&str>) -> Option<Self> {
        match v? {
            "north" => Some(Self::North),
            "south" => Some(Self::South),
            "west" => Some(Self::West),
            "east" => Some(Self::East),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct StateTags {
    pub climbable: bool,
    pub fence: bool,
    pub wall: bool,
    pub fence_gate: bool,
    pub blocks_fluid_flow: bool,
    /// An open trapdoor's facing.
    pub open_trapdoor: Option<Facing>,
    /// A ladder's facing.
    pub ladder: Option<Facing>,
    pub scaffolding: bool,
    /// Blocks whose entityInside slows the player (cobweb, sweet berry bush,
    /// powder snow) and the slime block underfoot.
    pub cobweb: bool,
    pub sweet_berry_bush: bool,
    pub powder_snow: bool,
    pub slime: bool,
    pub air: bool,
}

pub struct BlockTags {
    states: Vec<StateTags>,
}

fn short(name: &str) -> &str {
    name.strip_prefix("minecraft:").unwrap_or(name)
}

const CLIMBABLE: &[&str] = &[
    "ladder", "vine", "scaffolding", "weeping_vines", "weeping_vines_plant", "twisting_vines",
    "twisting_vines_plant", "cave_vines", "cave_vines_plant",
];

impl BlockTags {
    /// `server_tag(name)` gives a block tag's members (block registry ids) as
    /// the server sent it, e.g. `minecraft:climbable`.
    pub fn new<'a>(table: &BlockTable, server_tag: impl Fn(&str) -> Option<&'a [i32]>) -> Self {
        let blocks = table.blocks().len();
        let tag = |name: &str, fallback: &dyn Fn(&str) -> bool| -> Vec<bool> {
            match server_tag(name) {
                Some(ids) => {
                    let mut v = vec![false; blocks];
                    for &id in ids {
                        if let Some(slot) = usize::try_from(id).ok().and_then(|i| v.get_mut(i)) {
                            *slot = true;
                        }
                    }
                    v
                }
                None => table.blocks().iter().map(|b| fallback(short(&b.name))).collect(),
            }
        };
        let climbable = tag("minecraft:climbable", &|n| CLIMBABLE.contains(&n));
        let fences = tag("minecraft:fences", &|n| n.ends_with("_fence"));
        let walls = tag("minecraft:walls", &|n| n.ends_with("_wall"));
        let gates = tag("minecraft:fence_gates", &|n| n.ends_with("_fence_gate"));
        let trapdoors = tag("minecraft:trapdoors", &|n| n.ends_with("_trapdoor"));
        let flow = tag("minecraft:blocks_fluid_flow", &|_| false);
        let states = (0..table.state_count())
            .map(|s| {
                let s = s as StateId;
                let b = usize::from(table.block_index(s).unwrap_or(0));
                let name = table.name(s).unwrap_or("");
                let facing = Facing::parse(table.prop(s, "facing"));
                StateTags {
                    climbable: climbable[b],
                    fence: fences[b],
                    wall: walls[b],
                    fence_gate: gates[b],
                    blocks_fluid_flow: flow[b],
                    open_trapdoor: if trapdoors[b] && table.prop(s, "open") == Some("true") { facing } else { None },
                    ladder: if name == "minecraft:ladder" { facing } else { None },
                    scaffolding: name == "minecraft:scaffolding",
                    cobweb: name == "minecraft:cobweb",
                    sweet_berry_bush: name == "minecraft:sweet_berry_bush",
                    powder_snow: name == "minecraft:powder_snow",
                    slime: name == "minecraft:slime_block",
                    air: matches!(name, "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"),
                }
            })
            .collect();
        Self { states }
    }

    /// Name-based tags only (no server).
    pub fn from_names(table: &BlockTable) -> Self {
        Self::new(table, |_| None)
    }

    #[inline]
    pub fn get(&self, state: StateId) -> StateTags {
        self.states.get(usize::from(state)).copied().unwrap_or_default()
    }

    /// LivingEntity.onClimbable's block rule: the block the entity is in is
    /// climbable, or is an open trapdoor above a ladder facing the same way.
    pub fn climbable(&self, inside: StateId, below: StateId) -> bool {
        let t = self.get(inside);
        if t.climbable {
            return true;
        }
        match t.open_trapdoor {
            Some(f) => self.get(below).ladder == Some(f),
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_tags_win_and_trapdoors_over_ladders_climb() {
        let t = BlockTable::from_blocks_json(
            br#"{
            "minecraft:air": {"states": [{"default": true, "id": 0}]},
            "minecraft:ladder": {"states": [{"id": 1, "properties": {"facing": "north"}},
                                             {"id": 2, "properties": {"facing": "south"}}]},
            "minecraft:oak_trapdoor": {"states": [{"id": 3, "properties": {"facing": "north", "open": "true"}},
                                                  {"id": 4, "properties": {"facing": "north", "open": "false"}}]},
            "minecraft:oak_fence": {"states": [{"default": true, "id": 5}]}
        }"#,
        )
        .unwrap();
        // The server says only ladders (block id 1) climb.
        let ids = [1];
        let tags = BlockTags::new(&t, |name| (name == "minecraft:climbable").then_some(&ids[..]));
        assert!(tags.get(1).climbable && tags.get(2).climbable);
        assert!(tags.get(5).fence, "fences fall back to the name");
        assert!(tags.climbable(3, 1), "open trapdoor over a ladder facing the same way");
        assert!(!tags.climbable(3, 2), "the ladder faces the other way");
        assert!(!tags.climbable(4, 1), "closed trapdoor");
    }
}
