//! SkyblockClient command-line entry point (pre-renderer).
//!
//!     sb-client status <host[:port]>
//!     sb-client join-offline <host[:port]> <name> [seconds]
//!     sb-client join <host[:port]> [seconds]
//!     sb-client signin-test
//!     sb-client world <host[:port]> <name> <blocks.json> [seconds] [--record file] [--view-distance n] [--cache dir]
//!
//! `world` joins offline, keeps a copy of the loaded world, and reports what
//! it holds. `blocks.json` comes from the vanilla data generator
//! (`reports/blocks.json`), produced from your own copy of the game.
//!
//! `join` signs in with a Microsoft account (device code: you enter a code on
//! Microsoft's own page). It uses SkyblockClient's Azure app, which Mojang must
//! approve before sign-in succeeds; SKYBLOCK_MSA_CLIENT_ID overrides it. The client sends no movement or input yet: it
//! only stays connected.

use horizon_protocol::{PROTOCOL_VERSION, connection::Connection, server_status, servers::parse_address};
use sb_client::{Identity, Res, configure, login, stay};
use sb_world::{BlockTable, World};
use std::time::Duration;

fn main() -> Res<()> {
    let args: Vec<String> = std::env::args().collect();
    let seconds = |i: usize| args.get(i).and_then(|s| s.parse().ok()).unwrap_or(10);
    match args.get(1).map(String::as_str) {
        Some("status") => status(args.get(2).ok_or("missing address")?),
        Some("join-offline") => {
            let name = args.get(3).map_or("SkyblockDev", String::as_str);
            play(args.get(2).ok_or("missing address")?, &Identity::Offline(name), seconds(4))
        }
        Some("join") => join(args.get(2).ok_or("missing address")?, seconds(3)),
        Some("signin-test") => signin_test(),
        Some("world") => world(
            args.get(2).ok_or("missing address")?,
            args.get(3).ok_or("missing name")?,
            args.get(4).ok_or("missing blocks.json")?,
            seconds(5),
            args.iter().position(|a| a == "--record").and_then(|i| args.get(i + 1)).map(String::as_str),
            args.iter()
                .position(|a| a == "--view-distance")
                .and_then(|i| args.get(i + 1))
                .and_then(|v| v.parse().ok())
                .unwrap_or(12),
            args.iter().position(|a| a == "--cache").and_then(|i| args.get(i + 1)).map(String::as_str),
        ),
        _ => {
            eprintln!(
                "usage: sb-client status <addr> | join-offline <addr> <name> [seconds] | join <addr> [seconds] | world <addr> <name> <blocks.json> [seconds]"
            );
            std::process::exit(2);
        }
    }
}

fn status(address: &str) -> Res<()> {
    let p = server_status::players(address, Duration::from_secs(5))?;
    println!("{address}: {}/{} players online (client protocol {PROTOCOL_VERSION})", p.online, p.max);
    Ok(())
}

/// Sign in and report what happened, without joining any server: tells
/// whether Mojang has approved the app yet.
fn signin_test() -> Res<()> {
    let client_id = sb_auth::client_id();
    let endpoints = sb_auth::Endpoints::live();
    println!("Sign-in test (app {client_id}). This does not join any server.");
    match sb_auth::sign_in(&endpoints, &client_id, |code| {
        println!();
        println!("  1. Open {}", code.verification_uri);
        println!("  2. Enter the code {}", code.user_code);
        println!("  3. Sign in with the Microsoft account you play Minecraft with");
        println!();
        println!("Waiting for you to finish in the browser...");
    }) {
        Ok(session) => {
            println!();
            println!("APPROVED: signed in as {}. Mojang has approved the app.", session.name);
            Ok(())
        }
        Err(e) if e.contains("Mojang has not approved") => {
            println!();
            println!("NOT APPROVED YET: Microsoft sign-in worked, but Mojang has not approved the app.");
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

fn join(address: &str, seconds: u64) -> Res<()> {
    let client_id = sb_auth::client_id();
    let endpoints = sb_auth::Endpoints::live();
    let session = sb_auth::sign_in(&endpoints, &client_id, |code| {
        println!("To sign in, open {} and enter the code {}", code.verification_uri, code.user_code);
    })?;
    println!("signed in as {}", session.name);
    play(address, &Identity::Online { endpoints: &endpoints, session: &session }, seconds)
}

fn connect(
    address: &str,
    who: &Identity,
    view_distance: i8,
) -> Res<(Connection, horizon_protocol::registry::Dynamic)> {
    let (host, port) = parse_address(address).ok_or("bad address")?;
    let mut c = Connection::connect(&host, port, Duration::from_secs(5))?;
    c.reader.set_read_timeout(Some(Duration::from_secs(30)))?;
    let name = login(&mut c, &host, port, who)?;
    println!("logged in as {name}");
    let registries = configure(&mut c, view_distance)?;
    println!("configuration done, entering play");
    Ok((c, registries))
}

fn play(address: &str, who: &Identity, seconds: u64) -> Res<()> {
    let (mut c, registries) = connect(address, who, 12)?;
    stay(&mut c, &registries, None, None, None, seconds)?;
    Ok(())
}

fn world(
    address: &str,
    name: &str,
    blocks: &str,
    seconds: u64,
    record: Option<&str>,
    view_distance: i8,
    cache: Option<&str>,
) -> Res<()> {
    let table = BlockTable::from_blocks_json(&std::fs::read(blocks)?)?;
    println!("{} block states, {} bits", table.state_count(), table.global_bits());
    let (mut c, registries) = connect(address, &Identity::Offline(name), view_distance)?;
    let mut world: Option<World> = None;
    let mut trace = None;
    let recording = record.map(|_| &mut trace);
    let cache = cache.map(|dir| (std::path::Path::new(dir), address));
    stay(&mut c, &registries, Some((&table, &mut world)), recording, cache, seconds)?;
    if let (Some(path), Some(trace)) = (record, &trace) {
        let mut file = std::io::BufWriter::new(std::fs::File::create(path)?);
        trace.write(&mut file)?;
        println!("recorded {} packets to {path}", trace.packets.len());
    }
    let w = world.ok_or("the server never sent a login")?;
    let sections: usize = w.columns().map(|(_, col)| col.sections.len()).sum();
    let uniform = w
        .columns()
        .flat_map(|(_, col)| col.sections.iter())
        .filter(|s| matches!(s, sb_world::Blocks::Uniform(_)))
        .count();
    println!(
        "world: {} columns ({} live, {} remembered), {sections} sections ({uniform} uniform), {} KiB of block storage, y from {}",
        w.column_count(),
        w.live_count(),
        w.column_count() - w.live_count(),
        w.heap_bytes() / 1024,
        w.min_y
    );
    // The column under the origin, bottom up, until air.
    let mut y = w.min_y;
    while let Some(s) = w.block(0, y, 0) {
        if table.is_air(s) {
            break;
        }
        println!("  (0, {y}, 0): {}", table.name(s).unwrap_or("?"));
        y += 1;
    }
    Ok(())
}
