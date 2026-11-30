//! One 16x16x16 section of block states in compact form.
//!
//! Entry order is vanilla's: index = (y * 16 + z) * 16 + x.

use crate::StateId;
use horizon_protocol::chunk::Paletted;

pub const SIZE: usize = 4096;

#[inline]
pub fn index(x: usize, y: usize, z: usize) -> usize {
    (y << 8) | (z << 4) | x
}

/// Block states of one section.
#[derive(Clone, Debug, PartialEq)]
pub enum Blocks {
    /// Every entry is the same state (all air, all stone, ...).
    Uniform(StateId),
    /// `bits` per entry, packed into u64 words without spanning words, each
    /// entry an index into `palette`.
    Packed { bits: u8, palette: Vec<StateId>, data: Box<[u64]> },
}

impl Blocks {
    /// From the wire container. Global-palette containers are re-packed
    /// against a local palette so every section has the same shape.
    pub fn from_wire(p: &Paletted) -> Self {
        if p.bits == 0 {
            return Self::Uniform(p.palette.first().copied().unwrap_or(0) as StateId);
        }
        if !p.palette.is_empty() {
            let palette: Vec<StateId> = p.palette.iter().map(|&v| v as StateId).collect();
            if palette.len() == 1 {
                return Self::Uniform(palette[0]);
            }
            let data = p.data.iter().map(|&w| w as u64).collect();
            return Self::Packed { bits: p.bits, palette, data };
        }
        let mut values = [0 as StateId; SIZE];
        for (i, v) in values.iter_mut().enumerate() {
            *v = p.get(i) as StateId;
        }
        Self::from_values(&values)
    }

    /// The smallest packing of `values`.
    pub fn from_values(values: &[StateId; SIZE]) -> Self {
        let mut palette: Vec<StateId> = Vec::new();
        let mut indices = [0u16; SIZE];
        // Palettes are small: a linear scan beats hashing.
        for (slot, &v) in indices.iter_mut().zip(values.iter()) {
            *slot = match palette.iter().position(|&p| p == v) {
                Some(i) => i as u16,
                None => {
                    palette.push(v);
                    (palette.len() - 1) as u16
                }
            };
        }
        if palette.len() == 1 {
            return Self::Uniform(palette[0]);
        }
        let bits = (u32::BITS - (palette.len() as u32 - 1).leading_zeros()).max(1) as u8;
        let per = 64 / usize::from(bits);
        let mut data = vec![0u64; SIZE.div_ceil(per)].into_boxed_slice();
        for (i, &ix) in indices.iter().enumerate() {
            data[i / per] |= u64::from(ix) << ((i % per) * usize::from(bits));
        }
        Self::Packed { bits, palette, data }
    }

    #[inline]
    pub fn get(&self, i: usize) -> StateId {
        match self {
            Self::Uniform(s) => *s,
            Self::Packed { bits, palette, data } => {
                let bits = usize::from(*bits);
                let per = 64 / bits;
                let ix = (data[i / per] >> ((i % per) * bits)) & ((1 << bits) - 1);
                palette.get(ix as usize).copied().unwrap_or(0)
            }
        }
    }

    /// Every entry, unpacked.
    pub fn unpack(&self, out: &mut [StateId; SIZE]) {
        match self {
            Self::Uniform(s) => out.fill(*s),
            Self::Packed { bits, palette, data } => {
                let bits = usize::from(*bits);
                let per = 64 / bits;
                let mask = (1u64 << bits) - 1;
                for (w, chunk) in data.iter().zip(out.chunks_mut(per)) {
                    let mut word = *w;
                    for v in chunk {
                        *v = palette.get((word & mask) as usize).copied().unwrap_or(0);
                        word >>= bits;
                    }
                }
            }
        }
    }

    pub fn set(&mut self, i: usize, state: StateId) {
        if self.get(i) == state {
            return;
        }
        let mut values = [0; SIZE];
        self.unpack(&mut values);
        values[i] = state;
        *self = Self::from_values(&values);
    }

    /// Apply several changes at once (one re-pack).
    pub fn set_many(&mut self, changes: impl IntoIterator<Item = (usize, StateId)>) {
        let mut values = [0; SIZE];
        self.unpack(&mut values);
        for (i, s) in changes {
            values[i] = s;
        }
        *self = Self::from_values(&values);
    }

    pub fn is_uniform(&self, state: StateId) -> bool {
        matches!(self, Self::Uniform(s) if *s == state)
    }

    /// Heap bytes used.
    pub fn heap_bytes(&self) -> usize {
        match self {
            Self::Uniform(_) => 0,
            Self::Packed { palette, data, .. } => palette.len() * 2 + data.len() * 8,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use horizon_protocol::chunk::Strategy;

    fn pattern() -> [StateId; SIZE] {
        let mut v = [0; SIZE];
        for (i, s) in v.iter_mut().enumerate() {
            *s = [0, 1, 9, 9, 33_000][i % 5];
        }
        v
    }

    #[test]
    fn packs_and_unpacks() {
        let v = pattern();
        let b = Blocks::from_values(&v);
        let Blocks::Packed { bits, ref palette, .. } = b else { panic!() };
        assert_eq!((bits, palette.len()), (2, 4));
        let mut out = [0; SIZE];
        b.unpack(&mut out);
        assert_eq!(out, v);
        assert!((0..SIZE).all(|i| b.get(i) == v[i]));
    }

    #[test]
    fn uniform_sections_take_no_heap() {
        let b = Blocks::from_values(&[7; SIZE]);
        assert_eq!(b, Blocks::Uniform(7));
        assert_eq!(b.heap_bytes(), 0);
    }

    #[test]
    fn set_grows_and_shrinks() {
        let mut b = Blocks::Uniform(0);
        b.set(index(1, 2, 3), 5);
        assert_eq!(b.get(index(1, 2, 3)), 5);
        assert_eq!(b.get(0), 0);
        b.set(index(1, 2, 3), 0);
        assert_eq!(b, Blocks::Uniform(0));
    }

    #[test]
    fn reads_every_wire_layout() {
        let v = pattern();
        // Local palette.
        let local = Paletted::from_values(&v.map(i32::from), Strategy::Blocks, 16);
        assert!(!local.palette.is_empty());
        // Global palette (more distinct values than a local palette holds).
        let mut many = [0 as StateId; SIZE];
        for (i, s) in many.iter_mut().enumerate() {
            *s = (i % 300) as StateId * 7;
        }
        let global = Paletted::from_values(&many.map(i32::from), Strategy::Blocks, 16);
        assert!(global.palette.is_empty(), "expected the global palette");
        for (wire, want) in [(local, v), (global, many)] {
            let b = Blocks::from_wire(&wire);
            let mut out = [0; SIZE];
            b.unpack(&mut out);
            assert_eq!(out, want);
        }
        let single = Paletted::from_values(&[4; SIZE], Strategy::Blocks, 16);
        assert_eq!(Blocks::from_wire(&single), Blocks::Uniform(4));
    }
}
