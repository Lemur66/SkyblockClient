//! SkyblockClient command-line entry point (pre-renderer).
//!
//!     sb-client status <host[:port]>
//!     sb-client join-offline <host[:port]> <name> [seconds]
//!
//! `join-offline` only works against offline-mode servers (a local test server);
//! online-mode servers such as Hypixel need Microsoft login, which is not wired
//! up yet.

use horizon_protocol::{
    PROTOCOL_VERSION,
    connection::Connection,
    crypto,
    packets::{Empty, configuration as cfg, handshake, login, play},
    server_status,
    servers::parse_address,
    text::{self, Language},
};
use std::time::{Duration, Instant};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

/// Our own wording for the few translation keys we show so far. Minecraft's
/// language files are Mojang assets and are not shipped.
fn language() -> Language {
    [
        ("multiplayer.player.joined", "%s joined"),
        ("multiplayer.player.left", "%s left"),
        ("multiplayer.disconnect.not_whitelisted", "Not on this server's whitelist"),
        ("multiplayer.disconnect.kicked", "Kicked by an operator"),
        ("disconnect.timeout", "Timed out"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect()
}

fn main() -> Res<()> {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("status") => status(args.get(2).ok_or("missing address")?),
        Some("join-offline") => join_offline(
            args.get(2).ok_or("missing address")?,
            args.get(3).map_or("SkyblockDev", String::as_str),
            args.get(4).and_then(|s| s.parse().ok()).unwrap_or(10),
        ),
        _ => {
            eprintln!("usage: sb-client status <addr> | join-offline <addr> <name> [seconds]");
            std::process::exit(2);
        }
    }
}

fn status(address: &str) -> Res<()> {
    let p = server_status::players(address, Duration::from_secs(5))?;
    println!("{address}: {}/{} players online (client protocol {PROTOCOL_VERSION})", p.online, p.max);
    Ok(())
}

fn join_offline(address: &str, name: &str, seconds: u64) -> Res<()> {
    let (host, port) = parse_address(address).ok_or("bad address")?;
    let mut c = Connection::connect(&host, port, Duration::from_secs(5))?;
    c.reader.set_read_timeout(Some(Duration::from_secs(10)))?;
    c.send(
        &handshake::Serverbound::Intention(handshake::Intention {
            protocol: PROTOCOL_VERSION,
            host: host.clone(),
            port,
            intent: handshake::LOGIN,
        })
        .encode(),
    )?;
    c.send(
        &login::Serverbound::Hello(login::ServerHello {
            name: name.into(),
            uuid: crypto::offline_uuid(name),
        })
        .encode(),
    )?;

    // Login.
    loop {
        let (id, payload) = c.recv()?;
        match login::Clientbound::decode(id, &payload)? {
            login::Clientbound::Compression(p) => c.set_compression(p.threshold),
            login::Clientbound::LoginFinished(p) => {
                println!("logged in as {}", p.profile.name);
                c.send(&login::Serverbound::LoginAcknowledged(Empty).encode())?;
                break;
            }
            login::Clientbound::Disconnect(p) => return Err(p.reason_json.into()),
            login::Clientbound::Hello(_) => {
                return Err("server is online-mode; Microsoft login is not implemented yet".into());
            }
            other => println!("login: {other:?}"),
        }
    }

    // Configuration.
    c.send(&cfg::Serverbound::ClientInformation(cfg::ClientInformation::new(8)).encode())?;
    loop {
        let (id, payload) = c.recv()?;
        match cfg::Clientbound::decode(id, &payload)? {
            cfg::Clientbound::SelectKnownPacks(_) => c.send(
                &cfg::Serverbound::SelectKnownPacks(cfg::SelectKnownPacks { packs: vec![] }).encode(),
            )?,
            cfg::Clientbound::KeepAlive(p) => c.send(&cfg::Serverbound::KeepAlive(p).encode())?,
            cfg::Clientbound::Ping(p) => c.send(&cfg::Serverbound::Pong(p).encode())?,
            cfg::Clientbound::CodeOfConduct(_) => {
                c.send(&cfg::Serverbound::AcceptCodeOfConduct(Empty).encode())?
            }
            cfg::Clientbound::FinishConfiguration(_) => {
                c.send(&cfg::Serverbound::FinishConfiguration(Empty).encode())?;
                break;
            }
            cfg::Clientbound::Disconnect(p) => return Err(format!("{:?}", p.reason).into()),
            _ => {}
        }
    }
    println!("configuration done, entering play");

    // Play: stay connected, answer keep-alives and pings, count packets.
    c.reader.set_read_timeout(Some(Duration::from_millis(500)))?;
    let lang = language();
    let start = Instant::now();
    let (mut packets, mut errors) = (0u32, 0u32);
    while start.elapsed() < Duration::from_secs(seconds) {
        let (id, payload) = match c.recv() {
            Ok(p) => p,
            Err(e) if e.is_timed_out() => continue,
            Err(e) => return Err(e.into()),
        };
        packets += 1;
        match play::Clientbound::decode(id, &payload) {
            Ok(play::Clientbound::Login(p)) => {
                println!("joined {} as entity {}", p.spawn.dimension, p.player_id);
                c.send(&play::Serverbound::PlayerLoaded(Empty).encode())?;
            }
            Ok(play::Clientbound::KeepAlive(p)) => {
                c.send(&play::Serverbound::KeepAlive(p).encode())?
            }
            Ok(play::Clientbound::Ping(p)) => c.send(&play::Serverbound::Pong(p).encode())?,
            Ok(play::Clientbound::SystemChat(p)) if !p.overlay => println!("chat: {}", text::plain(&p.content, &lang)),
            Ok(play::Clientbound::Disconnect(p)) => {
                return Err(format!("disconnected: {}", text::plain(&p.reason, &lang)).into());
            }
            Ok(_) => {}
            Err(_) => errors += 1,
        }
    }
    println!("stayed connected {seconds}s: {packets} packets, {errors} decode errors");
    Ok(())
}
