//! Remembered chunk columns on disk, one folder per world.
//!
//! Layout under the store root:
//!
//! ```text
//! <world key>/meta.json         block-table fingerprint and level height
//! <world key>/r.<rx>.<rz>.sbr   up to 32x32 columns
//! ```
//!
//! Region file: `b"SBREGN01"`, then per column: i32 x, i32 z, u32 length,
//! that many bytes of a deflated column. A column: u16 section count, then
//! per section a tag byte: 0 = uniform (u16 state); 1 = packed (u8 bits,
//! u16 palette length, the palette as u16s, u16 word count, the words as
//! u64s). All little-endian. Anything malformed is skipped, never trusted.

use crate::{BlockTable, World, section::Blocks};
use flate2::{Compression, read::DeflateDecoder, write::DeflateEncoder};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

const MAGIC: &[u8; 8] = b"SBREGN01";
const REGION: i32 = 32;
/// No real column comes near this once decompressed.
const MAX_COLUMN_BYTES: u64 = 4 << 20;

#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Meta {
    fingerprint: u64,
    min_y: i32,
    height: i32,
}

/// One world's remembered columns.
pub struct Store {
    dir: PathBuf,
    section_count: usize,
}

/// A world key as a folder name: lowercase ASCII letters, digits, `-`, `_`
/// and `.` kept; anything else becomes `_`.
pub fn folder_name(key: &str) -> String {
    let mut s: String = key
        .chars()
        .map(|c| match c.to_ascii_lowercase() {
            c @ ('a'..='z' | '0'..='9' | '-' | '_' | '.') => c,
            _ => '_',
        })
        .take(120)
        .collect();
    if s.is_empty() || s.chars().all(|c| c == '.') {
        s = "_".into();
    }
    s
}

impl Store {
    /// Open (or create) the store for `key`. Saved columns made with another
    /// block table or level height are deleted: their state IDs would be wrong.
    pub fn open(root: &Path, key: &str, table: &BlockTable, min_y: i32, height: i32) -> io::Result<Self> {
        let dir = root.join(folder_name(key));
        let meta = Meta { fingerprint: table.fingerprint(), min_y, height };
        let meta_path = dir.join("meta.json");
        let current = fs::read(&meta_path).ok().and_then(|b| serde_json::from_slice::<Meta>(&b).ok());
        if current.as_ref() != Some(&meta) {
            if dir.exists() {
                fs::remove_dir_all(&dir)?;
            }
            fs::create_dir_all(&dir)?;
            fs::write(&meta_path, serde_json::to_vec(&meta)?)?;
        }
        Ok(Self { dir, section_count: (height.max(0) / 16) as usize })
    }

    /// Open an existing world folder as saved, reading its level height from
    /// `meta.json`. Returns the store, min_y and height. Fails if the folder
    /// was made with a different block table.
    pub fn open_existing(dir: &Path, table: &BlockTable) -> io::Result<(Self, i32, i32)> {
        let meta: Meta = serde_json::from_slice(&fs::read(dir.join("meta.json"))?)?;
        if meta.fingerprint != table.fingerprint() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "saved with a different block table"));
        }
        let store = Self { dir: dir.to_path_buf(), section_count: (meta.height.max(0) / 16) as usize };
        Ok((store, meta.min_y, meta.height))
    }

    fn region_path(&self, rx: i32, rz: i32) -> PathBuf {
        self.dir.join(format!("r.{rx}.{rz}.sbr"))
    }

    /// Save every column of `world` changed since the last save. Returns how
    /// many were written.
    pub fn save(&self, world: &mut World) -> io::Result<usize> {
        let unsaved = world.take_unsaved();
        let mut by_region: BTreeMap<(i32, i32), Vec<(i32, i32)>> = BTreeMap::new();
        for (x, z) in unsaved {
            by_region.entry((x.div_euclid(REGION), z.div_euclid(REGION))).or_default().push((x, z));
        }
        let mut written = 0;
        for ((rx, rz), columns) in by_region {
            let path = self.region_path(rx, rz);
            let mut entries = read_region(&path).unwrap_or_default();
            for (x, z) in columns {
                if let Some(c) = world.column(x, z) {
                    entries.insert((x, z), encode_column(&c.sections)?);
                    written += 1;
                }
            }
            write_region(&path, &entries)?;
        }
        Ok(written)
    }

    /// Add every saved column to `world` as remembered (never replacing what
    /// the server sent). Returns how many were added.
    pub fn load_into(&self, world: &mut World) -> io::Result<usize> {
        let mut added = 0;
        for entry in fs::read_dir(&self.dir)? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("sbr") {
                continue;
            }
            let Ok(entries) = read_region(&path) else { continue };
            for ((x, z), bytes) in entries {
                if let Some(sections) = decode_column(&bytes, self.section_count)
                    && world.remember_column(x, z, sections)
                {
                    added += 1;
                }
            }
        }
        Ok(added)
    }
}

fn read_region(path: &Path) -> io::Result<BTreeMap<(i32, i32), Vec<u8>>> {
    let data = fs::read(path)?;
    let mut out = BTreeMap::new();
    if data.len() < 8 || &data[..8] != MAGIC {
        return Ok(out);
    }
    let mut r = &data[8..];
    while r.len() >= 12 {
        let x = i32::from_le_bytes(r[0..4].try_into().unwrap());
        let z = i32::from_le_bytes(r[4..8].try_into().unwrap());
        let len = u32::from_le_bytes(r[8..12].try_into().unwrap()) as usize;
        r = &r[12..];
        if len > r.len() {
            break;
        }
        out.insert((x, z), r[..len].to_vec());
        r = &r[len..];
    }
    Ok(out)
}

/// Write via a temporary file and rename, so a crash never leaves half a region.
fn write_region(path: &Path, entries: &BTreeMap<(i32, i32), Vec<u8>>) -> io::Result<()> {
    let mut data = MAGIC.to_vec();
    for (&(x, z), bytes) in entries {
        data.extend_from_slice(&x.to_le_bytes());
        data.extend_from_slice(&z.to_le_bytes());
        data.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        data.extend_from_slice(bytes);
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, &data)?;
    fs::rename(&tmp, path)
}

fn encode_column(sections: &[Blocks]) -> io::Result<Vec<u8>> {
    let mut raw = Vec::new();
    raw.extend_from_slice(&(sections.len() as u16).to_le_bytes());
    for s in sections {
        match s {
            Blocks::Uniform(state) => {
                raw.push(0);
                raw.extend_from_slice(&state.to_le_bytes());
            }
            Blocks::Packed { bits, palette, data } => {
                raw.push(1);
                raw.push(*bits);
                raw.extend_from_slice(&(palette.len() as u16).to_le_bytes());
                for p in palette {
                    raw.extend_from_slice(&p.to_le_bytes());
                }
                raw.extend_from_slice(&(data.len() as u16).to_le_bytes());
                for w in data.iter() {
                    raw.extend_from_slice(&w.to_le_bytes());
                }
            }
        }
    }
    let mut enc = DeflateEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(&raw)?;
    enc.finish()
}

fn decode_column(bytes: &[u8], section_count: usize) -> Option<Box<[Blocks]>> {
    let mut raw = Vec::new();
    DeflateDecoder::new(bytes).take(MAX_COLUMN_BYTES).read_to_end(&mut raw).ok()?;
    let mut r = raw.as_slice();
    let mut take = |n: usize| -> Option<&[u8]> {
        if r.len() < n {
            return None;
        }
        let (a, b) = r.split_at(n);
        r = b;
        Some(a)
    };
    let u16_ = |b: &[u8]| u16::from_le_bytes([b[0], b[1]]);
    let count = usize::from(u16_(take(2)?));
    if count != section_count {
        return None;
    }
    let mut sections = Vec::with_capacity(count);
    for _ in 0..count {
        match take(1)?[0] {
            0 => sections.push(Blocks::Uniform(u16_(take(2)?))),
            1 => {
                let bits = take(1)?[0];
                if !(1..=16).contains(&bits) {
                    return None;
                }
                let n = usize::from(u16_(take(2)?));
                if n < 2 || n > 1 << bits {
                    return None;
                }
                let palette: Vec<u16> = take(n * 2)?.chunks(2).map(u16_).collect();
                let words = usize::from(u16_(take(2)?));
                if words != crate::section::SIZE.div_ceil(64 / usize::from(bits)) {
                    return None;
                }
                let data: Box<[u64]> =
                    take(words * 8)?.chunks(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect();
                // Every packed index must point into the palette.
                let block = Blocks::Packed { bits, palette, data };
                let mut values = [0u16; crate::section::SIZE];
                if let Blocks::Packed { bits, palette, data } = &block {
                    let per = 64 / usize::from(*bits);
                    let mask = (1u64 << bits) - 1;
                    for i in 0..crate::section::SIZE {
                        let ix = (data[i / per] >> ((i % per) * usize::from(*bits))) & mask;
                        values[i] = *palette.get(ix as usize)?;
                    }
                }
                sections.push(block);
            }
            _ => return None,
        }
    }
    Some(sections.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::section::SIZE;

    fn table(extra: &str) -> BlockTable {
        BlockTable::from_blocks_json(
            format!(
                r#"{{"minecraft:air": {{"states": [{{"id": 0}}]}},
                   "minecraft:{extra}": {{"states": [{{"id": 1}}, {{"id": 2}}]}}}}"#
            )
            .as_bytes(),
        )
        .unwrap()
    }

    fn sample() -> Box<[Blocks]> {
        let mut v = [0u16; SIZE];
        for (i, s) in v.iter_mut().enumerate() {
            *s = (i % 3) as u16;
        }
        vec![Blocks::from_values(&v), Blocks::Uniform(0), Blocks::Uniform(2), Blocks::Uniform(1)].into()
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sb-store-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn columns_round_trip() {
        let bytes = encode_column(&sample()).unwrap();
        assert_eq!(decode_column(&bytes, 4).unwrap(), sample());
        assert!(decode_column(&bytes, 5).is_none(), "wrong height");
        assert!(decode_column(&bytes[..bytes.len() / 2], 4).is_none(), "truncated");
        assert!(decode_column(b"garbage", 4).is_none());
    }

    #[test]
    fn saves_and_reloads_a_world() {
        let root = temp("reload");
        let t = table("stone");
        let store = Store::open(&root, "mc.example.net/minecraft:overworld", &t, -64, 64).unwrap();
        let mut w = World::new(-64, 64, 2, 0);
        w.remember_column(5, -40, sample());
        w.remember_column(40, 3, sample());
        // Remembered columns are not "unsaved"; mark them as if the server sent them.
        for (x, z) in [(5, -40), (40, 3)] {
            w.set_block(x * 16, -64, z * 16, 2);
        }
        assert_eq!(store.save(&mut w).unwrap(), 2);
        assert_eq!(store.save(&mut w).unwrap(), 0, "nothing new to save");
        let mut fresh = World::new(-64, 64, 2, 0);
        assert_eq!(store.load_into(&mut fresh).unwrap(), 2);
        assert_eq!(fresh.block_any(5 * 16, -64, -40 * 16), Some(2));
        assert_eq!(fresh.block_any(5 * 16 + 1, -64, -40 * 16), w.block_any(5 * 16 + 1, -64, -40 * 16));
        assert_eq!(fresh.live_count(), 0);
        // Two regions on disk.
        let regions = fs::read_dir(root.join(folder_name("mc.example.net/minecraft:overworld"))).unwrap().count();
        assert_eq!(regions, 3, "meta.json and two region files");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_different_block_table_discards_old_saves() {
        let root = temp("version");
        let store = Store::open(&root, "w", &table("stone"), -64, 64).unwrap();
        let mut w = World::new(-64, 64, 2, 0);
        w.remember_column(0, 0, sample());
        w.set_block(0, -64, 0, 1);
        store.save(&mut w).unwrap();
        let newer = Store::open(&root, "w", &table("granite"), -64, 64).unwrap();
        let mut fresh = World::new(-64, 64, 2, 0);
        assert_eq!(newer.load_into(&mut fresh).unwrap(), 0);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn folder_names_are_safe() {
        assert_eq!(folder_name("mc.hypixel.net/SkyBlock:hub"), "mc.hypixel.net_skyblock_hub");
        assert_eq!(folder_name("../../etc"), ".._.._etc");
        assert_eq!(folder_name(".."), "_");
        assert_eq!(folder_name(""), "_");
    }
}
