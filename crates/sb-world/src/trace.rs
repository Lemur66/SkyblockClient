//! Recorded play sessions, for offline tests and benchmarks.
//!
//! File layout (little-endian):
//!   b"SBTRACE1", u32 header length, header JSON ([`Header`]),
//!   then per packet: u32 milliseconds since the session start,
//!   i32 packet id, u32 payload length, payload.

use crate::World;
use horizon_protocol::packets::play;
use std::io::{self, Read, Write};

const MAGIC: &[u8; 8] = b"SBTRACE1";
/// No single packet is larger than the protocol's 8 MiB uncompressed cap.
const MAX_PAYLOAD: usize = 8 << 20;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Header {
    /// Lowest block Y and height of the dimension at the start.
    pub min_y: i32,
    pub height: i32,
    pub global_bits: u8,
    pub biome_bits: u8,
    /// Free text: server, place, view distance.
    #[serde(default)]
    pub note: String,
}

pub struct Packet {
    pub at_ms: u32,
    pub id: i32,
    pub payload: Vec<u8>,
}

pub struct Trace {
    pub header: Header,
    pub packets: Vec<Packet>,
}

impl Trace {
    pub fn new(header: Header) -> Self {
        Self { header, packets: Vec::new() }
    }

    pub fn push(&mut self, at_ms: u32, id: i32, payload: &[u8]) {
        self.packets.push(Packet { at_ms, id, payload: payload.to_vec() });
    }

    pub fn write(&self, w: &mut impl Write) -> io::Result<()> {
        let header = serde_json::to_vec(&self.header)?;
        w.write_all(MAGIC)?;
        w.write_all(&(header.len() as u32).to_le_bytes())?;
        w.write_all(&header)?;
        for p in &self.packets {
            w.write_all(&p.at_ms.to_le_bytes())?;
            w.write_all(&p.id.to_le_bytes())?;
            w.write_all(&(p.payload.len() as u32).to_le_bytes())?;
            w.write_all(&p.payload)?;
        }
        Ok(())
    }

    pub fn read(r: &mut impl Read) -> io::Result<Self> {
        let bad = |m: &str| io::Error::new(io::ErrorKind::InvalidData, m.to_owned());
        let mut magic = [0; 8];
        r.read_exact(&mut magic)?;
        if &magic != MAGIC {
            return Err(bad("not a SkyblockClient trace"));
        }
        let u32_ = |r: &mut dyn Read| -> io::Result<u32> {
            let mut b = [0; 4];
            r.read_exact(&mut b)?;
            Ok(u32::from_le_bytes(b))
        };
        let len = u32_(r)? as usize;
        if len > 1 << 20 {
            return Err(bad("trace header too large"));
        }
        let mut header = vec![0; len];
        r.read_exact(&mut header)?;
        let header: Header = serde_json::from_slice(&header)?;
        let mut packets = Vec::new();
        loop {
            let at_ms = match u32_(r) {
                Ok(v) => v,
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
                Err(e) => return Err(e),
            };
            let id = u32_(r)? as i32;
            let len = u32_(r)? as usize;
            if len > MAX_PAYLOAD {
                return Err(bad("trace packet too large"));
            }
            let mut payload = vec![0; len];
            r.read_exact(&mut payload)?;
            packets.push(Packet { at_ms, id, payload });
        }
        Ok(Self { header, packets })
    }

    /// Replay every packet into a fresh world. Returns the world and the
    /// number of packets that failed to decode.
    pub fn replay(&self) -> Result<(World, usize), String> {
        let h = &self.header;
        let mut world = World::new(h.min_y, h.height, h.global_bits, h.biome_bits);
        let mut errors = 0;
        for p in &self.packets {
            match play::Clientbound::decode(p.id, &p.payload) {
                Ok(packet) => {
                    world.apply(&packet)?;
                }
                Err(_) => errors += 1,
            }
        }
        Ok((world, errors))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let mut t = Trace::new(Header {
            min_y: -64,
            height: 384,
            global_bits: 16,
            biome_bits: 6,
            note: "test".into(),
        });
        t.push(0, 3, b"abc");
        t.push(17, -1, b"");
        let mut bytes = Vec::new();
        t.write(&mut bytes).unwrap();
        let back = Trace::read(&mut bytes.as_slice()).unwrap();
        assert_eq!(back.header, t.header);
        assert_eq!(back.packets.len(), 2);
        assert_eq!((back.packets[1].at_ms, back.packets[1].id), (17, -1));
        assert_eq!(back.packets[0].payload, b"abc");
        assert!(Trace::read(&mut &b"NOTATRACE"[..]).is_err());
    }
}
