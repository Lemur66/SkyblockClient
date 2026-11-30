//! SkyblockClient command-line entry point (pre-renderer).
//!
//!     sb-client status <host[:port]>
//!     sb-client join-offline <host[:port]> <name> [seconds]
//!     sb-client join <host[:port]> [seconds]
//!
//! `join` signs in with a Microsoft account (device code: you enter a code on
//! Microsoft's own page) and needs an Azure app ID approved by Mojang in
//! SKYBLOCK_MSA_CLIENT_ID. The client sends no movement or input yet: it
//! only stays connected.

use horizon_protocol::{PROTOCOL_VERSION, connection::Connection, server_status, servers::parse_address};
use sb_client::{Identity, Res, configure, login, stay};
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
        _ => {
            eprintln!(
                "usage: sb-client status <addr> | join-offline <addr> <name> [seconds] | join <addr> [seconds]"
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

fn join(address: &str, seconds: u64) -> Res<()> {
    let client_id = sb_auth::client_id().ok_or_else(|| {
        format!("set {} to your Azure app's client ID (Mojang must approve it)", sb_auth::CLIENT_ID_VAR)
    })?;
    let endpoints = sb_auth::Endpoints::live();
    let session = sb_auth::sign_in(&endpoints, &client_id, |code| {
        println!("To sign in, open {} and enter the code {}", code.verification_uri, code.user_code);
    })?;
    println!("signed in as {}", session.name);
    play(address, &Identity::Online { endpoints: &endpoints, session: &session }, seconds)
}

fn play(address: &str, who: &Identity, seconds: u64) -> Res<()> {
    let (host, port) = parse_address(address).ok_or("bad address")?;
    let mut c = Connection::connect(&host, port, Duration::from_secs(5))?;
    c.reader.set_read_timeout(Some(Duration::from_secs(30)))?;
    let name = login(&mut c, &host, port, who)?;
    println!("logged in as {name}");
    configure(&mut c)?;
    println!("configuration done, entering play");
    stay(&mut c, seconds)
}
