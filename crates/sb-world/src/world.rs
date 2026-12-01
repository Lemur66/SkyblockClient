//! Loaded chunk columns and the packets that change them.

use crate::{
    StateId,
    section::{self, Blocks},
};
use horizon_protocol::packets::play;
use std::collections::{HashMap, HashSet};

/// A section's position: chunk x, section index from the bottom, chunk z.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SectionKey {
    pub x: i32,
    pub sy: i32,
    pub z: i32,
}

pub struct Column {
    pub sections: Box<[Blocks]>,
    /// Sent by the server and still loaded there. A column that is not live
    /// is remembered: kept (or read back from disk) after the server
    /// unloaded it, for drawing only.
    pub live: bool,
    /// Changed since it was last saved.
    pub unsaved: bool,
}

/// The client's copy of the level it is in.
pub struct World {
    /// Lowest block Y of the dimension.
    pub min_y: i32,
    /// Sections per column.
    pub section_count: usize,
    global_bits: u8,
    biome_bits: u8,
    columns: HashMap<(i32, i32), Column>,
    /// Sections whose meshes need rebuilding (changed, or a neighbour changed).
    dirty: HashSet<SectionKey>,
    /// Columns dropped from memory since the last [`World::take_unloaded`].
    unloaded: Vec<(i32, i32)>,
    /// Keep columns the server unloads, as remembered columns.
    pub remember: bool,
}

impl World {
    /// An empty level. `global_bits` from the block table, `biome_bits` from
    /// the synchronized biome registry's size.
    pub fn new(min_y: i32, height: i32, global_bits: u8, biome_bits: u8) -> Self {
        Self {
            min_y,
            section_count: (height.max(0) / 16) as usize,
            global_bits,
            biome_bits,
            columns: HashMap::new(),
            dirty: HashSet::new(),
            unloaded: Vec::new(),
            remember: false,
        }
    }

    /// Respawn or dimension change: drop everything.
    pub fn reset(&mut self, min_y: i32, height: i32) {
        self.unloaded.extend(self.columns.keys().copied());
        self.columns.clear();
        self.dirty.clear();
        self.min_y = min_y;
        self.section_count = (height.max(0) / 16) as usize;
    }

    pub fn column_count(&self) -> usize {
        self.columns.len()
    }

    /// Columns the server has loaded right now.
    pub fn live_count(&self) -> usize {
        self.columns.values().filter(|c| c.live).count()
    }

    /// Whether the server has this column loaded. Gameplay (movement,
    /// collision, interaction) must only use live columns.
    pub fn is_live(&self, x: i32, z: i32) -> bool {
        self.columns.get(&(x, z)).is_some_and(|c| c.live)
    }

    /// Add a remembered column (e.g. from disk). Ignored where a column is
    /// already present: what the server sent always wins.
    pub fn remember_column(&mut self, x: i32, z: i32, sections: Box<[Blocks]>) -> bool {
        if sections.len() != self.section_count || self.columns.contains_key(&(x, z)) {
            return false;
        }
        self.columns.insert((x, z), Column { sections, live: false, unsaved: false });
        for sy in 0..self.section_count as i32 {
            self.mark(SectionKey { x, sy, z });
            for (dx, dz) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
                self.mark(SectionKey { x: x + dx, sy, z: z + dz });
            }
        }
        true
    }

    /// Columns changed since they were last saved; clears the flag.
    pub fn take_unsaved(&mut self) -> Vec<(i32, i32)> {
        let mut out = Vec::new();
        for (&k, c) in &mut self.columns {
            if c.unsaved {
                c.unsaved = false;
                out.push(k);
            }
        }
        out.sort_unstable();
        out
    }

    pub fn column(&self, x: i32, z: i32) -> Option<&Column> {
        self.columns.get(&(x, z))
    }

    pub fn columns(&self) -> impl Iterator<Item = ((i32, i32), &Column)> {
        self.columns.iter().map(|(&k, v)| (k, v))
    }

    pub fn section(&self, key: SectionKey) -> Option<&Blocks> {
        let c = self.columns.get(&(key.x, key.z))?;
        c.sections.get(usize::try_from(key.sy).ok()?)
    }

    /// The block at a world position in a live column; `None` where the
    /// server has nothing loaded. Use this for anything gameplay-related.
    pub fn block(&self, x: i32, y: i32, z: i32) -> Option<StateId> {
        if !self.is_live(x >> 4, z >> 4) {
            return None;
        }
        self.block_any(x, y, z)
    }

    /// The block at a world position, live or remembered (for drawing).
    pub fn block_any(&self, x: i32, y: i32, z: i32) -> Option<StateId> {
        let (key, i) = self.locate(x, y, z)?;
        Some(self.section(key)?.get(i))
    }

    fn locate(&self, x: i32, y: i32, z: i32) -> Option<(SectionKey, usize)> {
        let ry = y - self.min_y;
        if ry < 0 || ry as usize >= self.section_count * 16 {
            return None;
        }
        let key = SectionKey { x: x >> 4, sy: ry >> 4, z: z >> 4 };
        Some((key, section::index((x & 15) as usize, (ry & 15) as usize, (z & 15) as usize)))
    }

    /// Sections to re-mesh, in no particular order. Only loaded ones.
    pub fn take_dirty(&mut self) -> Vec<SectionKey> {
        let mut out: Vec<_> = self
            .dirty
            .drain()
            .filter(|k| self.columns.contains_key(&(k.x, k.z)))
            .collect();
        out.sort_unstable();
        out
    }

    pub fn take_unloaded(&mut self) -> Vec<(i32, i32)> {
        std::mem::take(&mut self.unloaded)
    }

    fn mark(&mut self, key: SectionKey) {
        if key.sy >= 0 && (key.sy as usize) < self.section_count {
            self.dirty.insert(key);
        }
    }

    /// Mark a changed block's section, and each neighbour section it touches.
    fn mark_block(&mut self, key: SectionKey, i: usize) {
        let (x, z, y) = (i & 15, (i >> 4) & 15, i >> 8);
        self.mark(key);
        for (edge, dx, dy, dz) in [
            (x == 0, -1, 0, 0),
            (x == 15, 1, 0, 0),
            (y == 0, 0, -1, 0),
            (y == 15, 0, 1, 0),
            (z == 0, 0, 0, -1),
            (z == 15, 0, 0, 1),
        ] {
            if edge {
                self.mark(SectionKey { x: key.x + dx, sy: key.sy + dy, z: key.z + dz });
            }
        }
    }

    /// Apply a play packet. Returns whether it touched the world.
    pub fn apply(&mut self, packet: &play::Clientbound) -> Result<bool, String> {
        match packet {
            play::Clientbound::LevelChunkWithLight(p) => self.load(p).map(|()| true),
            play::Clientbound::ForgetLevelChunk(p) => {
                self.unload(p.pos[0], p.pos[1]);
                Ok(true)
            }
            play::Clientbound::BlockUpdate(p) => {
                self.set_block(p.pos[0], p.pos[1], p.pos[2], p.state as StateId);
                Ok(true)
            }
            play::Clientbound::SectionBlocksUpdate(p) => {
                self.section_update(p.section, &p.changes);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn load(&mut self, p: &play::LevelChunkWithLight) -> Result<(), String> {
        let sections = p
            .chunk
            .sections(self.section_count, self.global_bits, self.biome_bits)
            .map_err(|e| format!("chunk {} {}: {e}", p.x, p.z))?;
        let sections: Box<[Blocks]> = sections.iter().map(|s| Blocks::from_wire(&s.states)).collect();
        // A live column that matches what we remembered changes no mesh.
        if let Some(old) = self.columns.get_mut(&(p.x, p.z))
            && old.sections == sections
        {
            old.live = true;
            return Ok(());
        }
        self.columns.insert((p.x, p.z), Column { sections, live: true, unsaved: true });
        // This column, and the facing sections of its four neighbours.
        for sy in 0..self.section_count as i32 {
            self.mark(SectionKey { x: p.x, sy, z: p.z });
            for (dx, dz) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
                self.mark(SectionKey { x: p.x + dx, sy, z: p.z + dz });
            }
        }
        Ok(())
    }

    fn unload(&mut self, x: i32, z: i32) {
        if self.remember {
            if let Some(c) = self.columns.get_mut(&(x, z)) {
                c.live = false;
            }
            return;
        }
        if self.columns.remove(&(x, z)).is_some() {
            self.unloaded.push((x, z));
            for sy in 0..self.section_count as i32 {
                for (dx, dz) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
                    self.mark(SectionKey { x: x + dx, sy, z: z + dz });
                }
            }
        }
    }

    pub fn set_block(&mut self, x: i32, y: i32, z: i32, state: StateId) {
        let Some((key, i)) = self.locate(x, y, z) else { return };
        let Some(column) = self.columns.get_mut(&(key.x, key.z)) else { return };
        let section = &mut column.sections[key.sy as usize];
        if section.get(i) != state {
            section.set(i, state);
            column.unsaved = true;
            self.mark_block(key, i);
        }
    }

    /// ClientboundSectionBlocksUpdatePacket: each change is
    /// `state << 12 | x << 8 | z << 4 | y` within section `pos`.
    fn section_update(&mut self, pos: [i32; 3], changes: &[i64]) {
        let sy = pos[1] - (self.min_y >> 4);
        let key = SectionKey { x: pos[0], sy, z: pos[2] };
        if sy < 0 || sy as usize >= self.section_count {
            return;
        }
        let Some(column) = self.columns.get_mut(&(key.x, key.z)) else { return };
        let decoded: Vec<(usize, StateId)> = changes
            .iter()
            .map(|&c| {
                let rel = (c & 0xfff) as usize;
                let (x, z, y) = (rel >> 8, (rel >> 4) & 15, rel & 15);
                (section::index(x, y, z), (c >> 12) as StateId)
            })
            .collect();
        column.sections[sy as usize].set_many(decoded.iter().copied());
        column.unsaved = true;
        for (i, _) in decoded {
            self.mark_block(key, i);
        }
    }

    /// Heap bytes used by block storage.
    pub fn heap_bytes(&self) -> usize {
        self.columns
            .values()
            .map(|c| c.sections.iter().map(Blocks::heap_bytes).sum::<usize>() + c.sections.len() * 48)
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use horizon_protocol::chunk::{ChunkData, Paletted, Section, Strategy};

    /// A column whose bottom section is a floor of `floor` at y = 0..3.
    fn column_packet(x: i32, z: i32, floor: i32, sections: usize) -> play::LevelChunkWithLight {
        let mut bottom = [0i32; 4096];
        for (i, v) in bottom.iter_mut().enumerate() {
            if i >> 8 < 4 {
                *v = floor;
            }
        }
        let biomes = Paletted::from_values(&[0; 64], Strategy::Biomes, 6);
        let mut list = vec![Section {
            non_empty: 1024,
            fluids: 0,
            states: Paletted::from_values(&bottom, Strategy::Blocks, 16),
            biomes: biomes.clone(),
        }];
        for _ in 1..sections {
            list.push(Section {
                non_empty: 0,
                fluids: 0,
                states: Paletted::from_values(&[0; 4096], Strategy::Blocks, 16),
                biomes: biomes.clone(),
            });
        }
        play::LevelChunkWithLight {
            x,
            z,
            chunk: ChunkData {
                heightmaps: vec![],
                buffer: ChunkData::from_sections(&list),
                block_entities: vec![],
            },
            light: horizon_protocol::chunk::LightData {
                sky_mask: vec![],
                block_mask: vec![],
                empty_sky_mask: vec![],
                empty_block_mask: vec![],
                sky: vec![],
                block: vec![],
            },
        }
    }

    fn world() -> World {
        World::new(-64, 64, 16, 6)
    }

    #[test]
    fn loads_reads_and_unloads_columns() {
        let mut w = world();
        let packet = play::Clientbound::LevelChunkWithLight(column_packet(2, -3, 7, 4));
        assert!(w.apply(&packet).unwrap());
        assert_eq!(w.column_count(), 1);
        // Chunk (2, -3) covers x 32..48, z -48..-32; the floor is y -64..-61.
        assert_eq!(w.block(32, -64, -48), Some(7));
        assert_eq!(w.block(47, -61, -33), Some(7));
        assert_eq!(w.block(40, -60, -40), Some(0));
        assert_eq!(w.block(48, -64, -48), None, "next chunk is not loaded");
        assert_eq!(w.block(40, -65, -40), None, "below the world");
        assert_eq!(w.block(40, 0, -40), None, "above the world");
        // Only this column's sections are loaded, so only they come back dirty.
        assert_eq!(w.take_dirty().len(), 4);
        w.apply(&play::Clientbound::ForgetLevelChunk(play::ForgetLevelChunk { pos: [2, -3] }))
            .unwrap();
        assert_eq!(w.column_count(), 0);
        assert_eq!(w.take_unloaded(), vec![(2, -3)]);
    }

    #[test]
    fn block_updates_mark_neighbours_at_edges() {
        let mut w = world();
        for (x, z) in [(0, 0), (1, 0)] {
            w.apply(&play::Clientbound::LevelChunkWithLight(column_packet(x, z, 1, 4))).unwrap();
        }
        w.take_dirty();
        // Middle of a section: only that section.
        w.set_block(5, -60, 5, 3);
        assert_eq!(w.take_dirty(), vec![SectionKey { x: 0, sy: 0, z: 0 }]);
        assert_eq!(w.block(5, -60, 5), Some(3));
        // On the x = 15 face: this section and the one in chunk 1.
        w.set_block(15, -60, 5, 3);
        assert_eq!(
            w.take_dirty(),
            vec![SectionKey { x: 0, sy: 0, z: 0 }, SectionKey { x: 1, sy: 0, z: 0 }]
        );
        // Setting the same state again changes nothing.
        w.set_block(15, -60, 5, 3);
        assert!(w.take_dirty().is_empty());
    }

    #[test]
    fn section_updates_use_vanillas_packing() {
        let mut w = world();
        w.apply(&play::Clientbound::LevelChunkWithLight(column_packet(0, 0, 1, 4))).unwrap();
        w.take_dirty();
        // Section y index -4 (world y -64..-49) is the bottom one.
        let change = |x: i64, y: i64, z: i64, s: i64| s << 12 | x << 8 | z << 4 | y;
        let p = play::SectionBlocksUpdate {
            section: [0, -4, 0],
            changes: vec![change(3, 9, 4, 42), change(0, 0, 0, 43)],
        };
        w.apply(&play::Clientbound::SectionBlocksUpdate(p)).unwrap();
        assert_eq!(w.block(3, -55, 4), Some(42));
        assert_eq!(w.block(0, -64, 0), Some(43));
        assert_eq!(w.block(1, -64, 0), Some(1));
    }

    #[test]
    fn remembered_columns_are_drawn_but_not_used_for_gameplay() {
        let mut w = world();
        w.remember = true;
        w.apply(&play::Clientbound::LevelChunkWithLight(column_packet(0, 0, 1, 4))).unwrap();
        assert_eq!((w.live_count(), w.block(0, -64, 0)), (1, Some(1)));
        w.take_dirty();
        w.apply(&play::Clientbound::ForgetLevelChunk(play::ForgetLevelChunk { pos: [0, 0] })).unwrap();
        // Still there to draw, but not live: gameplay sees nothing.
        assert_eq!((w.column_count(), w.live_count()), (1, 0));
        assert_eq!(w.block(0, -64, 0), None);
        assert_eq!(w.block_any(0, -64, 0), Some(1));
        assert!(w.take_unloaded().is_empty() && w.take_dirty().is_empty(), "no mesh changes");
        // The server sends it again, unchanged: live again, still no mesh changes.
        w.apply(&play::Clientbound::LevelChunkWithLight(column_packet(0, 0, 1, 4))).unwrap();
        assert_eq!(w.live_count(), 1);
        assert!(w.take_dirty().is_empty());
        // Sent again with different blocks: replaced and re-meshed.
        w.apply(&play::Clientbound::LevelChunkWithLight(column_packet(0, 0, 2, 4))).unwrap();
        assert_eq!(w.block(0, -64, 0), Some(2));
        assert!(!w.take_dirty().is_empty());
    }

    #[test]
    fn disk_columns_never_replace_server_columns() {
        let mut w = world();
        w.apply(&play::Clientbound::LevelChunkWithLight(column_packet(0, 0, 1, 4))).unwrap();
        let stale: Box<[Blocks]> = vec![Blocks::Uniform(9); 4].into();
        assert!(!w.remember_column(0, 0, stale.clone()));
        assert_eq!(w.block(0, -64, 0), Some(1));
        assert!(w.remember_column(1, 0, stale.clone()));
        assert!(!w.is_live(1, 0));
        assert_eq!(w.block_any(16, -64, 0), Some(9));
        // Wrong height for this dimension: refused.
        assert!(!w.remember_column(2, 0, vec![Blocks::Uniform(9); 3].into()));
        // Saving: the server column is unsaved; the remembered one is not.
        assert_eq!(w.take_unsaved(), vec![(0, 0)]);
        assert!(w.take_unsaved().is_empty());
    }

    #[test]
    fn reset_drops_everything() {
        let mut w = world();
        w.apply(&play::Clientbound::LevelChunkWithLight(column_packet(0, 0, 1, 4))).unwrap();
        w.reset(0, 256);
        assert_eq!((w.column_count(), w.min_y, w.section_count), (0, 0, 16));
        assert_eq!(w.take_unloaded(), vec![(0, 0)]);
        assert!(w.take_dirty().is_empty());
    }
}
