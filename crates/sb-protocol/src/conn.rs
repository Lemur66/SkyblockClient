//! Framed connection with optional zlib compression (protocol 47 / 1.8.9 layout).

use crate::*;
use flate2::{read::ZlibDecoder, write::ZlibEncoder, Compression};
use std::io::{self, Read, Write};

pub const PROTOCOL_1_8_9: i32 = 47;

pub struct Conn<S: Read + Write> {
    pub stream: S,
    /// Compression threshold; None = compression disabled.
    pub threshold: Option<i32>,
}

fn bad(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

impl<S: Read + Write> Conn<S> {
    pub fn new(stream: S) -> Self {
        Self { stream, threshold: None }
    }

    pub fn send(&mut self, id: i32, body: &[u8]) -> io::Result<()> {
        let Some(th) = self.threshold else {
            return write_packet(&mut self.stream, id, body);
        };
        let mut inner = Vec::new();
        write_varint(&mut inner, id)?;
        inner.extend_from_slice(body);
        let mut frame = Vec::new();
        if (inner.len() as i32) < th {
            write_varint(&mut frame, 0)?;
            frame.extend_from_slice(&inner);
        } else {
            write_varint(&mut frame, inner.len() as i32)?;
            let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
            enc.write_all(&inner)?;
            frame.extend_from_slice(&enc.finish()?);
        }
        write_varint(&mut self.stream, frame.len() as i32)?;
        self.stream.write_all(&frame)
    }

    pub fn recv(&mut self) -> io::Result<(i32, Vec<u8>)> {
        if self.threshold.is_none() {
            return read_packet(&mut self.stream);
        }
        let len = read_varint(&mut self.stream)?;
        if !(1..=2_097_151).contains(&len) {
            return Err(bad("bad packet length"));
        }
        let mut buf = vec![0u8; len as usize];
        self.stream.read_exact(&mut buf)?;
        let mut cur = io::Cursor::new(&buf);
        let uncompressed = read_varint(&mut cur)?;
        let rest = &buf[cur.position() as usize..];
        let data = if uncompressed == 0 {
            rest.to_vec()
        } else {
            if !(1..=8_388_608).contains(&uncompressed) {
                return Err(bad("bad uncompressed size"));
            }
            let mut out = Vec::with_capacity(uncompressed as usize);
            ZlibDecoder::new(rest).take(uncompressed as u64 + 1).read_to_end(&mut out)?;
            if out.len() != uncompressed as usize {
                return Err(bad("uncompressed size mismatch"));
            }
            out
        };
        let mut c = io::Cursor::new(&data);
        let id = read_varint(&mut c)?;
        Ok((id, data[c.position() as usize..].to_vec()))
    }
}

#[derive(Debug, PartialEq)]
pub enum LoginResult {
    Success { uuid: String, name: String },
    Disconnected(String),
}

/// Offline-mode login. Fails (without sending credentials) if the server
/// requests encryption; online-mode needs milestone 2.
pub fn login_offline<S: Read + Write>(
    conn: &mut Conn<S>,
    host: &str,
    port: u16,
    name: &str,
) -> io::Result<LoginResult> {
    conn.stream.write_all(&handshake(PROTOCOL_1_8_9, host, port, 2)?)?;
    let mut body = Vec::new();
    write_string(&mut body, name)?;
    conn.send(0x00, &body)?;
    loop {
        let (id, body) = conn.recv()?;
        let mut r = &body[..];
        match id {
            0x00 => return Ok(LoginResult::Disconnected(read_string(&mut r, 32767)?)),
            0x01 => return Err(io::Error::new(io::ErrorKind::Unsupported,
                "server requires online-mode encryption (milestone 2)")),
            0x02 => {
                let uuid = read_string(&mut r, 36)?;
                let name = read_string(&mut r, 16)?;
                return Ok(LoginResult::Success { uuid, name });
            }
            0x03 => {
                let t = read_varint(&mut r)?;
                conn.threshold = if t >= 0 { Some(t) } else { None };
            }
            _ => return Err(bad("unexpected login packet")),
        }
    }
}

/// Clientbound play packets we understand so far (1.8.9 ids).
#[derive(Debug, PartialEq)]
pub enum Play {
    KeepAlive(i32),
    JoinGame { entity_id: i32, gamemode: u8, dimension: i8, difficulty: u8, max_players: u8 },
    Chat { json: String, position: u8 },
    Disconnect(String),
    Unknown(i32),
}

pub fn decode_play(id: i32, body: &[u8]) -> io::Result<Play> {
    let mut r = body;
    let mut b1 = [0u8; 1];
    Ok(match id {
        0x00 => Play::KeepAlive(read_varint(&mut r)?),
        0x01 => {
            let mut e = [0u8; 4];
            r.read_exact(&mut e)?;
            let mut f = [0u8; 4];
            r.read_exact(&mut f)?;
            Play::JoinGame {
                entity_id: i32::from_be_bytes(e),
                gamemode: f[0],
                dimension: f[1] as i8,
                difficulty: f[2],
                max_players: f[3],
            }
        }
        0x02 => {
            let json = read_string(&mut r, 32767)?;
            r.read_exact(&mut b1)?;
            Play::Chat { json, position: b1[0] }
        }
        0x40 => Play::Disconnect(read_string(&mut r, 32767)?),
        other => Play::Unknown(other),
    })
}

/// Serverbound keep-alive reply (id 0x00 in 1.8.9).
pub fn keepalive_reply(id: i32) -> io::Result<Vec<u8>> {
    let mut b = Vec::new();
    write_varint(&mut b, id)?;
    Ok(b)
}
