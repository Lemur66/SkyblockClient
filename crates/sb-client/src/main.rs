//! SkyblockClient command-line entry point (pre-renderer).
//!
//!     sb-client status <host[:port]>
//!     sb-client join-offline <host[:port]> <name> [seconds]
//!     sb-client join <host[:port]> [seconds]
//!     sb-client signin-test
//!     sb-client world <host[:port]> <name> <blocks.json> [seconds] [--record file] [--view-distance n] [--cache dir]
//!         [--facts block_facts.json] [--walk ticks] [--script keys:ticks,...]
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
use sb_client::{Identity, Res, Session, Step, configure, login, stay};
use sb_physics::{BlockFacts, Keys};
use sb_world::BlockTable;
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
            WorldOptions {
                record: flag(&args, "--record"),
                view_distance: flag(&args, "--view-distance").and_then(|v| v.parse().ok()).unwrap_or(12),
                cache: flag(&args, "--cache"),
                facts: flag(&args, "--facts"),
                walk: flag(&args, "--walk").and_then(|v| v.parse().ok()).unwrap_or(0),
                script: flag(&args, "--script"),
            },
        ),
        _ => {
            eprintln!(
                "usage: sb-client status <addr> | join-offline <addr> <name> [seconds] | join <addr> [seconds] | world <addr> <name> <blocks.json> [seconds]"
            );
            std::process::exit(2);
        }
    }
}

/// The value after `--name` on the command line.
fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str)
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
    let mut c = sb_client::connect(&host, port, Duration::from_secs(10))?;
    c.reader.set_read_timeout(Some(Duration::from_secs(30)))?;
    let name = login(&mut c, &host, port, who)?;
    println!("logged in as {name}");
    let registries = configure(&mut c, view_distance)?;
    println!("configuration done, entering play");
    Ok((c, registries))
}

fn play(address: &str, who: &Identity, seconds: u64) -> Res<()> {
    let (c, registries) = connect(address, who, 12)?;
    let mut session = Session::new(registries, None);
    session.auto_respawn = true;
    stay(c, &mut session, seconds, |_| Step::default())?;
    Ok(())
}

/// Options for the `world` command.
struct WorldOptions<'a> {
    record: Option<&'a str>,
    view_distance: i8,
    cache: Option<&'a str>,
    facts: Option<&'a str>,
    /// Walk forward for the first n ticks (physics test).
    walk: u64,
    /// Keys over time, e.g. `none:40,jump:20,forward+sprint:60` (physics tests).
    script: Option<&'a str>,
}

/// Parse `keys:ticks,...`; keys joined by `+` from forward, back, left,
/// right, jump, shift, sprint, attack, use (mouse buttons, pressed on the
/// step's first tick and held), down / ahead / pitchN (look at the feet,
/// ahead, N degrees down), none.
fn parse_script(script: &str) -> Res<Vec<(Step, u64)>> {
    let mut out = Vec::new();
    for part in script.split(',').filter(|p| !p.is_empty()) {
        let (keys, ticks) = part.split_once(':').ok_or("script parts are keys:ticks")?;
        let mut step = Step::default();
        let k = &mut step.keys;
        for key in keys.split('+') {
            match key {
                "attack" => step.buttons.attack = true,
                "use" => step.buttons.use_held = true,
                "down" => step.pitch = Some(90.0),
                "ahead" => step.pitch = Some(0.0),
                look if look.starts_with("pitch") => step.pitch = Some(look[5..].parse()?),
                "forward" => k.forward = true,
                "back" => k.backward = true,
                "left" => k.left = true,
                "right" => k.right = true,
                "jump" => k.jump = true,
                "shift" => k.shift = true,
                "sprint" => k.sprint = true,
                "none" => {}
                other => return Err(format!("unknown key {other}").into()),
            }
        }
        out.push((step, ticks.parse()?));
    }
    Ok(out)
}

fn world(address: &str, name: &str, blocks: &str, seconds: u64, o: WorldOptions) -> Res<()> {
    let table = BlockTable::from_blocks_json(&std::fs::read(blocks)?)?;
    println!("{} block states, {} bits", table.state_count(), table.global_bits());
    let facts = match o.facts {
        Some(path) => Some(BlockFacts::from_json(&std::fs::read(path)?, &table)?),
        None => None,
    };
    let (c, registries) = connect(address, &Identity::Offline(name), o.view_distance)?;
    let mut session = Session::new(registries, Some((&table, facts.as_ref())));
    session.auto_respawn = true;
    session.recording = o.record.is_some();
    session.cache = o.cache.map(|dir| (std::path::PathBuf::from(dir), address.to_owned()));
    let walk = o.walk;
    let script = o.script.map(parse_script).transpose()?;
    let result = stay(c, &mut session, seconds, |tick| match &script {
        Some(steps) => {
            let mut t = tick;
            for &(step, n) in steps {
                if t < n {
                    let mut step = step;
                    // A button is pressed on the step's first tick, then held.
                    if t == 0 {
                        step.buttons.attack_presses = u8::from(step.buttons.attack);
                        step.buttons.use_presses = u8::from(step.buttons.use_held);
                    }
                    return step;
                }
                t -= n;
            }
            Step::default()
        }
        None => Step { keys: Keys { forward: tick < walk, ..Keys::default() }, ..Step::default() },
    });
    if let (Some(path), Some(trace)) = (o.record, &session.record) {
        let mut file = std::io::BufWriter::new(std::fs::File::create(path)?);
        trace.write(&mut file)?;
        println!("recorded {} packets to {path}", trace.packets.len());
    }
    if let Some(p) = &session.player {
        println!(
            "player at ({:.3}, {:.3}, {:.3}), on ground: {}, velocity y {:.4}, in water: {}, swimming: {}, pose: {:?}",
            p.position.x, p.position.y, p.position.z, p.ground.on_ground, p.velocity.y, p.was_touching_water, p.swimming, p.pose
        );
    }
    result?;
    let world = session.world.take();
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
