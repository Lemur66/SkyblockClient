//! The block-state table.

use std::collections::{BTreeMap, HashMap};

/// A global block-state ID, as sent on the wire.
pub type StateId = u16;

/// Index of a block (not a state) in the table, in `blocks.json` order.
pub type BlockIndex = u16;

#[derive(Debug)]
pub struct Block {
    /// `minecraft:stone`, ...
    pub name: Box<str>,
    /// Lowest and highest state ID of this block (states are contiguous).
    pub first: StateId,
    pub last: StateId,
    pub default: StateId,
}

/// Every block state: its block and its properties.
#[derive(Debug)]
pub struct BlockTable {
    blocks: Vec<Block>,
    /// State ID -> block index.
    state_block: Vec<BlockIndex>,
    /// State ID -> (property, value) pairs, interned.
    state_props: Vec<Box<[(u16, u16)]>>,
    strings: Vec<Box<str>>,
    interned: HashMap<Box<str>, u16>,
    by_name: HashMap<Box<str>, BlockIndex>,
}

#[derive(serde::Deserialize)]
struct JsonBlock {
    states: Vec<JsonState>,
}

#[derive(serde::Deserialize)]
struct JsonState {
    id: u32,
    #[serde(default)]
    default: bool,
    #[serde(default)]
    properties: BTreeMap<String, String>,
}

impl BlockTable {
    /// Parse the data generator's `reports/blocks.json`.
    pub fn from_blocks_json(bytes: &[u8]) -> Result<Self, String> {
        let raw: BTreeMap<String, JsonBlock> =
            serde_json::from_slice(bytes).map_err(|e| format!("blocks.json: {e}"))?;
        let count = raw
            .values()
            .flat_map(|b| b.states.iter().map(|s| s.id as usize + 1))
            .max()
            .ok_or("blocks.json has no states")?;
        if count > usize::from(u16::MAX) {
            return Err(format!("{count} block states do not fit in 16 bits"));
        }
        let mut t = Self {
            blocks: Vec::with_capacity(raw.len()),
            state_block: vec![BlockIndex::MAX; count],
            state_props: vec![Box::default(); count],
            strings: Vec::new(),
            interned: HashMap::new(),
            by_name: HashMap::new(),
        };
        // Blocks in state-ID order, so block indices follow the registry.
        let mut ordered: Vec<(String, JsonBlock)> = raw.into_iter().collect();
        ordered.sort_by_key(|(_, b)| b.states.iter().map(|s| s.id).min().unwrap_or(u32::MAX));
        for (name, block) in ordered {
            let index = t.blocks.len() as BlockIndex;
            let (mut first, mut last, mut default) = (StateId::MAX, 0, None);
            for s in &block.states {
                let id = s.id as StateId;
                first = first.min(id);
                last = last.max(id);
                if s.default {
                    default = Some(id);
                }
                t.state_block[usize::from(id)] = index;
                let props: Box<[(u16, u16)]> = s
                    .properties
                    .iter()
                    .map(|(k, v)| (t.intern(k), t.intern(v)))
                    .collect();
                t.state_props[usize::from(id)] = props;
            }
            if first == StateId::MAX {
                return Err(format!("{name} has no states"));
            }
            t.by_name.insert(name.as_str().into(), index);
            t.blocks.push(Block { name: name.into(), first, last, default: default.unwrap_or(first) });
        }
        if t.state_block.contains(&BlockIndex::MAX) {
            return Err("blocks.json skips some state IDs".into());
        }
        Ok(t)
    }

    fn intern(&mut self, s: &str) -> u16 {
        if let Some(&i) = self.interned.get(s) {
            return i;
        }
        let i = self.strings.len() as u16;
        self.strings.push(s.into());
        self.interned.insert(s.into(), i);
        i
    }

    /// Number of block states.
    pub fn state_count(&self) -> usize {
        self.state_block.len()
    }

    /// Bits per entry of the global palette: ceil(log2(state count)).
    pub fn global_bits(&self) -> u8 {
        (usize::BITS - (self.state_count() - 1).leading_zeros()) as u8
    }

    pub fn blocks(&self) -> &[Block] {
        &self.blocks
    }

    /// The block of a state; `None` for an unknown ID.
    pub fn block(&self, state: StateId) -> Option<&Block> {
        let i = *self.state_block.get(usize::from(state))?;
        self.blocks.get(usize::from(i))
    }

    pub fn block_index(&self, state: StateId) -> Option<BlockIndex> {
        self.state_block.get(usize::from(state)).copied()
    }

    pub fn name(&self, state: StateId) -> Option<&str> {
        self.block(state).map(|b| &*b.name)
    }

    pub fn by_name(&self, name: &str) -> Option<&Block> {
        self.by_name.get(name).map(|&i| &self.blocks[usize::from(i)])
    }

    /// A property's value, e.g. `prop(state, "facing") == Some("north")`.
    pub fn prop(&self, state: StateId, key: &str) -> Option<&str> {
        let key = *self.interned.get(key)?;
        self.state_props
            .get(usize::from(state))?
            .iter()
            .find(|(k, _)| *k == key)
            .map(|&(_, v)| &*self.strings[usize::from(v)])
    }

    /// Identifies this exact table: changes whenever any state ID would
    /// mean something else (a new Minecraft version). FNV-1a over every
    /// block's name and state range.
    pub fn fingerprint(&self) -> u64 {
        let mut h: u64 = 0xcbf29ce484222325;
        let mut eat = |bytes: &[u8]| {
            for &b in bytes {
                h = (h ^ u64::from(b)).wrapping_mul(0x100000001b3);
            }
        };
        eat(&(self.state_count() as u64).to_le_bytes());
        for b in &self.blocks {
            eat(b.name.as_bytes());
            eat(&b.first.to_le_bytes());
            eat(&b.last.to_le_bytes());
        }
        h
    }

    /// Every property of a state, as (name, value).
    pub fn properties(&self, state: StateId) -> impl Iterator<Item = (&str, &str)> {
        self.state_props
            .get(usize::from(state))
            .into_iter()
            .flat_map(|p| p.iter())
            .map(|&(k, v)| (&*self.strings[usize::from(k)], &*self.strings[usize::from(v)]))
    }

    /// Air, cave air and void air.
    pub fn is_air(&self, state: StateId) -> bool {
        matches!(
            self.name(state),
            Some("minecraft:air" | "minecraft:cave_air" | "minecraft:void_air")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
        "minecraft:air": {"states": [{"default": true, "id": 0}]},
        "minecraft:grass_block": {"properties": {"snowy": ["true","false"]},
            "states": [{"id": 2, "properties": {"snowy": "true"}},
                       {"default": true, "id": 3, "properties": {"snowy": "false"}}]},
        "minecraft:stone": {"states": [{"default": true, "id": 1}]}
    }"#;

    #[test]
    fn reads_states_in_registry_order() {
        let t = BlockTable::from_blocks_json(SAMPLE.as_bytes()).unwrap();
        assert_eq!(t.state_count(), 4);
        assert_eq!(t.global_bits(), 2);
        assert_eq!(t.name(1), Some("minecraft:stone"));
        assert_eq!(t.name(3), Some("minecraft:grass_block"));
        assert_eq!(t.block_index(1), Some(1));
        assert_eq!(t.prop(2, "snowy"), Some("true"));
        assert_eq!(t.prop(3, "snowy"), Some("false"));
        assert_eq!(t.prop(1, "snowy"), None);
        let grass = t.by_name("minecraft:grass_block").unwrap();
        assert_eq!((grass.first, grass.last, grass.default), (2, 3, 3));
        assert!(t.is_air(0) && !t.is_air(1));
    }

    #[test]
    fn rejects_gaps() {
        let json = r#"{"minecraft:air": {"states": [{"id": 0}]}, "minecraft:stone": {"states": [{"id": 2}]}}"#;
        assert!(BlockTable::from_blocks_json(json.as_bytes()).is_err());
    }
}
