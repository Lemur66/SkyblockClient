//! Milestone 0: server list ping (status only, never logs in).
use sb_protocol::*;
use std::{net::TcpStream, time::Duration};

fn main() -> std::io::Result<()> {
    let host = std::env::args().nth(1).unwrap_or_else(|| "localhost".into());
    let mut s = TcpStream::connect((host.as_str(), 25565))?;
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    use std::io::Write;
    s.write_all(&handshake(-1, &host, 25565, 1)?)?;
    let mut req = Vec::new();
    write_packet(&mut req, 0x00, &[])?;
    s.write_all(&req)?;
    let (id, body) = read_packet(&mut s)?;
    let json = read_string(&mut &body[..], 32767)?;
    println!("status packet 0x{id:02x}: {json}");
    Ok(())
}
