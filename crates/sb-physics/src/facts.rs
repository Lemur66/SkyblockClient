//! Per-state block facts from the exporter's `block_facts.json`.

use horizon_core::geometry::{Aabb, Vec3, VoxelShape};
use sb_world::{BlockTable, StateId};

pub const AIR: u8 = 1;
pub const OCCLUDES: u8 = 2;
pub const FLUID: u8 = 4;
pub const SOLID_RENDER: u8 = 8;
pub const ICE: u8 = 16;

#[derive(serde::Deserialize)]
struct Json {
    format: u32,
    version: String,
    shapes: Vec<Vec<[f64; 6]>>,
    attributes: Vec<(i32, String, f64, f64, f64, Option<f64>)>,
    #[serde(default)]
    entities: Vec<(i32, String, f32, f32)>,
    /// `[id, name]`, or `[id, name, places, tool]` from newer exporters.
    #[serde(default)]
    items: Vec<serde_json::Value>,
    /// Per state: hardness, needs the right tool (0/1), handles right clicks (0/1).
    #[serde(default)]
    breaking: Vec<(f32, u8, u8)>,
    #[serde(default)]
    effects: Vec<(i32, String)>,
    states: Vec<(usize, usize, u8, f32, f32, f32, f32, u8)>,
}

/// One attribute from the registry.
#[derive(Clone, Debug)]
pub struct AttributeDef {
    pub name: String,
    pub default: f64,
    pub min: f64,
    pub max: f64,
    /// The player's base value, when players have this attribute.
    pub player_base: Option<f64>,
}

/// An entity type's name and size.
#[derive(Clone, Debug)]
pub struct EntityTypeDef {
    pub name: String,
    pub width: f32,
    pub height: f32,
}

/// What movement and rendering need to know about one block state.
#[derive(Clone, Copy, Debug)]
pub struct StateFacts {
    pub collision: u32,
    pub outline: u32,
    pub flags: u8,
    pub friction: f32,
    pub speed: f32,
    pub jump: f32,
    /// Block.getBounceRestitution (slime 1.0, beds 0.75).
    pub bounce: f32,
    /// isFaceSturdy(FULL) per Direction ordinal (down, up, north, south, west, east).
    pub sturdy: u8,
    /// Collision reaches outside its own block (fences, walls: 1.5 tall).
    pub large_collision: bool,
    pub climbable: bool,
    pub fence: bool,
    pub wall: bool,
    pub fence_gate: bool,
    pub water: bool,
    pub bubble_column: bool,
    pub scaffolding: bool,
    pub moving_piston: bool,
    /// BlockState.getDestroySpeed (-1: unbreakable; NaN: not exported).
    pub hardness: f32,
    /// requiresCorrectToolForDrops.
    pub needs_tool: bool,
    /// The block reacts to right clicks (it overrides useWithoutItem or useItemOn).
    pub interactive: bool,
}

pub struct BlockFacts {
    pub version: String,
    /// Boxes of every distinct shape, in block-local coordinates.
    pub boxes: Vec<Vec<[f64; 6]>>,
    shapes: Vec<VoxelShape>,
    states: Vec<StateFacts>,
    unknown: StateFacts,
    /// Attribute registry, indexed by network id.
    pub attributes: Vec<Option<AttributeDef>>,
    /// Entity types, indexed by network id.
    pub entities: Vec<Option<EntityTypeDef>>,
    /// Item names (`minecraft:diamond`), indexed by network id.
    pub items: Vec<String>,
    /// The block each item places (`minecraft:stone`), by item network id.
    pub item_blocks: Vec<Option<String>>,
    /// Each item's default `tool` component, by item network id.
    pub item_tools: Vec<Option<crate::mining::Tool>>,
    /// Mob effect names (`minecraft:jump_boost`), indexed by network id.
    pub effects: Vec<String>,
    /// Each state's fluid (water, waterlogged, lava...), as vanilla's FluidState.
    fluids: Vec<horizon_world::fluid::FluidState>,
}

/// Build a voxel shape from its boxes: the grid of every box edge, with the
/// cells inside any box occupied.
pub fn shape_from_boxes(boxes: &[[f64; 6]]) -> VoxelShape {
    if boxes.is_empty() {
        return VoxelShape::empty();
    }
    if boxes == [[0.0, 0.0, 0.0, 1.0, 1.0, 1.0]] {
        return VoxelShape::block();
    }
    if let [b] = boxes
        && let Ok(s) = VoxelShape::from_box(Aabb::new(Vec3::new(b[0], b[1], b[2]), Vec3::new(b[3], b[4], b[5])))
    {
        return s;
    }
    let mut coords: [Vec<f64>; 3] = Default::default();
    for b in boxes {
        for axis in 0..3 {
            coords[axis].push(b[axis]);
            coords[axis].push(b[axis + 3]);
        }
    }
    for c in &mut coords {
        c.sort_by(f64::total_cmp);
        c.dedup();
    }
    let sizes = [coords[0].len() - 1, coords[1].len() - 1, coords[2].len() - 1];
    let mut occupied = vec![false; sizes[0] * sizes[1] * sizes[2]];
    for x in 0..sizes[0] {
        for y in 0..sizes[1] {
            for z in 0..sizes[2] {
                let center = [
                    (coords[0][x] + coords[0][x + 1]) / 2.0,
                    (coords[1][y] + coords[1][y + 1]) / 2.0,
                    (coords[2][z] + coords[2][z + 1]) / 2.0,
                ];
                let inside = boxes.iter().any(|b| {
                    (0..3).all(|a| center[a] > b[a] && center[a] < b[a + 3])
                });
                occupied[(x * sizes[1] + y) * sizes[2] + z] = inside;
            }
        }
    }
    VoxelShape::from_grid(coords, &occupied).unwrap_or_else(|_| VoxelShape::block())
}

impl BlockFacts {
    /// Parse `block_facts.json`, checking it describes the same states as `table`.
    pub fn from_json(bytes: &[u8], table: &BlockTable) -> Result<Self, String> {
        let json: Json = serde_json::from_slice(bytes).map_err(|e| format!("block_facts.json: {e}"))?;
        if json.format != 1 {
            return Err(format!("block_facts.json format {} is not supported", json.format));
        }
        if json.states.len() != table.state_count() {
            return Err(format!(
                "block_facts.json has {} states but blocks.json has {}: made from different game versions",
                json.states.len(),
                table.state_count()
            ));
        }
        let shapes: Vec<VoxelShape> = json.shapes.iter().map(|b| shape_from_boxes(b)).collect();
        let mut states = Vec::with_capacity(json.states.len());
        for (id, &(collision, outline, flags, friction, speed, jump, bounce, sturdy)) in json.states.iter().enumerate() {
            if collision >= shapes.len() || outline >= shapes.len() {
                return Err(format!("block_facts.json: state {id} names a missing shape"));
            }
            let name = table.name(id as StateId).unwrap_or("").strip_prefix("minecraft:").unwrap_or("");
            let large = json.shapes[collision]
                .iter()
                .any(|b| b.iter().take(3).any(|&v| v < 0.0) || b.iter().skip(3).any(|&v| v > 1.0));
            states.push(StateFacts {
                collision: collision as u32,
                outline: outline as u32,
                flags,
                friction,
                speed,
                jump,
                bounce,
                sturdy,
                large_collision: large,
                climbable: matches!(
                    name,
                    "ladder" | "vine" | "scaffolding" | "weeping_vines" | "weeping_vines_plant"
                        | "twisting_vines" | "twisting_vines_plant" | "cave_vines" | "cave_vines_plant"
                ),
                fence: name.ends_with("_fence"),
                wall: name.ends_with("_wall"),
                fence_gate: name.ends_with("_fence_gate"),
                water: name == "water",
                bubble_column: name == "bubble_column",
                scaffolding: name == "scaffolding",
                moving_piston: name == "moving_piston",
                hardness: json.breaking.get(id).map_or(f32::NAN, |b| b.0),
                needs_tool: json.breaking.get(id).is_some_and(|b| b.1 != 0),
                interactive: json.breaking.get(id).is_some_and(|b| b.2 != 0),
            });
        }
        let unknown = StateFacts {
            collision: 0,
            outline: 0,
            flags: 0,
            friction: 0.6,
            speed: 1.0,
            jump: 1.0,
            bounce: 0.0,
            sturdy: 0,
            large_collision: false,
            climbable: false,
            fence: false,
            wall: false,
            fence_gate: false,
            water: false,
            bubble_column: false,
            scaffolding: false,
            moving_piston: false,
            hardness: f32::NAN,
            needs_tool: false,
            interactive: false,
        };
        let mut attributes: Vec<Option<AttributeDef>> = Vec::new();
        for (id, name, default, min, max, player_base) in json.attributes {
            let Ok(i) = usize::try_from(id) else { continue };
            if i >= 4096 {
                continue;
            }
            if attributes.len() <= i {
                attributes.resize(i + 1, None);
            }
            attributes[i] = Some(AttributeDef { name, default, min, max, player_base });
        }
        let mut entities: Vec<Option<EntityTypeDef>> = Vec::new();
        for (id, name, width, height) in json.entities {
            let Ok(i) = usize::try_from(id) else { continue };
            if i >= 4096 {
                continue;
            }
            if entities.len() <= i {
                entities.resize(i + 1, None);
            }
            entities[i] = Some(EntityTypeDef { name, width, height });
        }
        let mut items: Vec<String> = Vec::new();
        let mut item_blocks: Vec<Option<String>> = Vec::new();
        let mut item_tools: Vec<Option<crate::mining::Tool>> = Vec::new();
        for item in &json.items {
            let (Some(id), Some(name)) = (item.get(0).and_then(serde_json::Value::as_u64), item.get(1).and_then(|n| n.as_str()))
            else {
                continue;
            };
            let i = id as usize;
            if i >= 65536 {
                continue;
            }
            if items.len() <= i {
                items.resize(i + 1, String::new());
                item_blocks.resize(i + 1, None);
                item_tools.resize(i + 1, None);
            }
            items[i] = name.to_owned();
            item_blocks[i] = item.get(2).and_then(|b| b.as_str()).map(str::to_owned);
            item_tools[i] = item.get(3).and_then(crate::mining::Tool::from_json);
        }
        let fluids = (0..table.state_count())
            .map(|id| {
                let mut properties = horizon_world::chunk::BlockProperties::new();
                for (k, v) in table.properties(id as StateId) {
                    properties.insert(k.to_owned(), v.to_owned());
                }
                let state = horizon_world::chunk::BlockState {
                    name: table.name(id as StateId).unwrap_or("minecraft:air").to_owned(),
                    properties,
                };
                horizon_world::fluid::FluidState::from_block(&state).unwrap_or(horizon_world::fluid::FluidState::EMPTY)
            })
            .collect();
        let mut effects: Vec<String> = Vec::new();
        for (id, name) in json.effects {
            let Ok(i) = usize::try_from(id) else { continue };
            if i >= 4096 {
                continue;
            }
            if effects.len() <= i {
                effects.resize(i + 1, String::new());
            }
            effects[i] = name;
        }
        Ok(Self {
            version: json.version,
            boxes: json.shapes,
            shapes,
            states,
            unknown,
            attributes,
            entities,
            items,
            item_blocks,
            item_tools,
            effects,
            fluids,
        })
    }

    #[inline]
    pub fn get(&self, state: StateId) -> &StateFacts {
        self.states.get(usize::from(state)).unwrap_or(&self.unknown)
    }

    /// A state's fluid.
    #[inline]
    pub fn fluid(&self, state: StateId) -> horizon_world::fluid::FluidState {
        self.fluids.get(usize::from(state)).copied().unwrap_or(horizon_world::fluid::FluidState::EMPTY)
    }

    /// A state's collision shape, block-local.
    #[inline]
    pub fn collision_shape(&self, state: StateId) -> &VoxelShape {
        &self.shapes[self.get(state).collision as usize]
    }

    /// A state's outline shape, block-local (what the crosshair hits).
    #[inline]
    pub fn outline_shape(&self, state: StateId) -> &VoxelShape {
        &self.shapes[self.get(state).outline as usize]
    }

    pub fn outline_boxes(&self, state: StateId) -> &[[f64; 6]] {
        &self.boxes[self.get(state).outline as usize]
    }

    pub fn collision_boxes(&self, state: StateId) -> &[[f64; 6]] {
        &self.boxes[self.get(state).collision as usize]
    }

    /// An attribute's network id by name (`minecraft:movement_speed`).
    pub fn attribute_id(&self, name: &str) -> Option<usize> {
        self.attributes.iter().position(|a| a.as_ref().is_some_and(|a| a.name == name))
    }

    pub fn entity_type(&self, id: i32) -> Option<&EntityTypeDef> {
        self.entities.get(usize::try_from(id).ok()?)?.as_ref()
    }

    pub fn state_count(&self) -> usize {
        self.states.len()
    }
}
