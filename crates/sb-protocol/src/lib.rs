//! Clean-room Minecraft: Java Edition wire protocol primitives.
//! Written from the public protocol spec; contains no code from other clients.

pub mod conn;

use std::io::{self, Read, Write};

/// Read a VarInt (max 5 bytes).
pub fn read_varint<R: Read>(r: &mut R) -> io::Result<i32> {
    let mut val: u32 = 0;
    for i in 0..5 {
        let mut b = [0u8; 1];
        r.read_exact(&mut b)?;
        val |= ((b[0] & 0x7F) as u32) << (7 * i);
        if b[0] & 0x80 == 0 {
            return Ok(val as i32);
        }
    }
    Err(io::Error::new(io::ErrorKind::InvalidData, "VarInt too long"))
}

pub fn write_varint<W: Write>(w: &mut W, v: i32) -> io::Result<()> {
    let mut v = v as u32;
    loop {
        if v & !0x7F == 0 {
            return w.write_all(&[v as u8]);
        }
        w.write_all(&[(v & 0x7F) as u8 | 0x80])?;
        v >>= 7;
    }
}

pub fn write_string<W: Write>(w: &mut W, s: &str) -> io::Result<()> {
    write_varint(w, s.len() as i32)?;
    w.write_all(s.as_bytes())
}

pub fn read_string<R: Read>(r: &mut R, max: usize) -> io::Result<String> {
    let n = read_varint(r)?;
    if n < 0 || n as usize > max * 4 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad string length"));
    }
    let mut buf = vec![0u8; n as usize];
    r.read_exact(&mut buf)?;
    String::from_utf8(buf).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Write an uncompressed packet frame: length VarInt + (id VarInt + body).
pub fn write_packet<W: Write>(w: &mut W, id: i32, body: &[u8]) -> io::Result<()> {
    let mut inner = Vec::with_capacity(body.len() + 5);
    write_varint(&mut inner, id)?;
    inner.extend_from_slice(body);
    write_varint(w, inner.len() as i32)?;
    w.write_all(&inner)
}

/// Read an uncompressed packet frame, returning (id, body).
pub fn read_packet<R: Read>(r: &mut R) -> io::Result<(i32, Vec<u8>)> {
    let len = read_varint(r)?;
    if !(1..=2_097_151).contains(&len) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad packet length"));
    }
    let mut buf = vec![0u8; len as usize];
    r.read_exact(&mut buf)?;
    let mut cur = io::Cursor::new(&buf);
    let id = read_varint(&mut cur)?;
    let pos = cur.position() as usize;
    Ok((id, buf[pos..].to_vec()))
}

/// Handshake (id 0x00) with next_state: 1 = status, 2 = login.
pub fn handshake(protocol: i32, host: &str, port: u16, next_state: i32) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    write_varint(&mut body, protocol)?;
    write_string(&mut body, host)?;
    body.extend_from_slice(&port.to_be_bytes());
    write_varint(&mut body, next_state)?;
    let mut out = Vec::new();
    write_packet(&mut out, 0x00, &body)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_roundtrip() {
        for v in [0, 1, 127, 128, 255, 25565, 2097151, i32::MAX, -1, i32::MIN] {
            let mut b = Vec::new();
            write_varint(&mut b, v).unwrap();
            assert_eq!(read_varint(&mut &b[..]).unwrap(), v);
        }
    }

    #[test]
    fn known_varint_bytes() {
        let mut b = Vec::new();
        write_varint(&mut b, 25565).unwrap();
        assert_eq!(b, [0xDD, 0xC7, 0x01]);
        b.clear();
        write_varint(&mut b, -1).unwrap();
        assert_eq!(b, [0xFF, 0xFF, 0xFF, 0xFF, 0x0F]);
    }

    #[test]
    fn packet_roundtrip() {
        let mut b = Vec::new();
        write_packet(&mut b, 0x42, b"hello").unwrap();
        let (id, body) = read_packet(&mut &b[..]).unwrap();
        assert_eq!((id, body.as_slice()), (0x42, &b"hello"[..]));
    }
}
