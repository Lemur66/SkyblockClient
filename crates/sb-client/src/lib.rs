//! Connection logic shared by the `sb-client` binary and its tests.

use horizon_protocol::{
    PROTOCOL_VERSION,
    connection::Connection,
    crypto,
    packets::{Empty, configuration as cfg, handshake, login, play},
    registry::{Dynamic, ceil_log2},
    rsa::RsaPublicKey,
    text::{self, Language},
};
use sb_world::{BlockTable, World};
use std::time::{Duration, Instant};

pub type Res<T> = Result<T, Box<dyn std::error::Error>>;

/// Our own wording for the few translation keys we show so far. Minecraft's
/// language files are Mojang assets and are not shipped.
pub fn language() -> Language {
    [
        ("multiplayer.player.joined", "%s joined"),
        ("multiplayer.player.left", "%s left"),
        ("multiplayer.disconnect.not_whitelisted", "Not on this server's whitelist"),
        ("multiplayer.disconnect.kicked", "Kicked by an operator"),
        ("multiplayer.disconnect.unverified_username", "Failed to verify username"),
        ("disconnect.timeout", "Timed out"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect()
}

/// Who is logging in: an offline name, or a signed-in Microsoft account.
pub enum Identity<'a> {
    Offline(&'a str),
    Online { endpoints: &'a sb_auth::Endpoints, session: &'a sb_auth::Session },
}

impl Identity<'_> {
    fn name(&self) -> &str {
        match self {
            Self::Offline(name) => name,
            Self::Online { session, .. } => &session.name,
        }
    }
    fn uuid(&self) -> u128 {
        match self {
            Self::Offline(name) => crypto::offline_uuid(name),
            Self::Online { session, .. } => session.uuid,
        }
    }
}

/// Handshake and login, through encryption and compression, up to and
/// including Login Acknowledged. Returns the profile name the server gave.
pub fn login(c: &mut Connection, host: &str, port: u16, who: &Identity) -> Res<String> {
    c.send(
        &handshake::Serverbound::Intention(handshake::Intention {
            protocol: PROTOCOL_VERSION,
            host: host.to_owned(),
            port,
            intent: handshake::LOGIN,
        })
        .encode(),
    )?;
    c.send(
        &login::Serverbound::Hello(login::ServerHello { name: who.name().into(), uuid: who.uuid() })
            .encode(),
    )?;
    loop {
        let (id, payload) = c.recv()?;
        match login::Clientbound::decode(id, &payload)? {
            login::Clientbound::Compression(p) => c.set_compression(p.threshold),
            login::Clientbound::Hello(hello) => encrypt(c, &hello, who)?,
            login::Clientbound::LoginFinished(p) => {
                c.send(&login::Serverbound::LoginAcknowledged(Empty).encode())?;
                return Ok(p.profile.name);
            }
            login::Clientbound::Disconnect(p) => return Err(p.reason_json.into()),
            // Plugin queries: answer "not understood", as vanilla does.
            login::Clientbound::CustomQuery(q) => c.send(
                &login::Serverbound::CustomQueryAnswer(login::CustomQueryAnswer {
                    transaction: q.transaction,
                    payload: None,
                })
                .encode(),
            )?,
            login::Clientbound::CookieRequest(r) => c.send(
                &login::Serverbound::CookieResponse(login::CookieResponse { key: r.key, payload: None })
                    .encode(),
            )?,
            login::Clientbound::Unknown(id, _) => {
                return Err(format!("unexpected login packet {id:#x}").into());
            }
        }
    }
}

/// The encryption request: a fresh shared secret, the session join when the
/// server authenticates, the secret and challenge sent back under the
/// server's key, then encryption on in both directions.
fn encrypt(c: &mut Connection, hello: &login::Hello, who: &Identity) -> Res<()> {
    let secret = crypto::generate_secret()?;
    if hello.should_authenticate {
        let Identity::Online { endpoints, session } = who else {
            return Err("this server is online-mode: sign in with `sb-client join`".into());
        };
        let hash = crypto::server_hash(&hello.server_id, &secret, &hello.public_key);
        sb_auth::join_server(endpoints, session, &hash)?;
    }
    let key = RsaPublicKey::from_der(&hello.public_key)?;
    c.send(
        &login::Serverbound::Key(login::Key {
            key: key.encrypt(&secret)?,
            challenge: key.encrypt(&hello.challenge)?,
        })
        .encode(),
    )?;
    c.enable_encryption(&secret);
    Ok(())
}

/// The configuration phase, up to Finish Configuration. Returns the
/// registries the server synchronized. `view_distance` is in chunks (2-32);
/// the server sends the smaller of it and its own.
pub fn configure(c: &mut Connection, view_distance: i8) -> Res<Dynamic> {
    let mut registries = Dynamic::default();
    let info = cfg::ClientInformation::new(view_distance.clamp(2, 32));
    c.send(&cfg::Serverbound::ClientInformation(info).encode())?;
    loop {
        let (id, payload) = c.recv()?;
        match cfg::Clientbound::decode(id, &payload)? {
            cfg::Clientbound::SelectKnownPacks(_) => c.send(
                &cfg::Serverbound::SelectKnownPacks(cfg::SelectKnownPacks { packs: vec![] }).encode(),
            )?,
            cfg::Clientbound::RegistryData(p) => registries.add(p),
            cfg::Clientbound::KeepAlive(p) => c.send(&cfg::Serverbound::KeepAlive(p).encode())?,
            cfg::Clientbound::Ping(p) => c.send(&cfg::Serverbound::Pong(p).encode())?,
            cfg::Clientbound::CodeOfConduct(_) => {
                c.send(&cfg::Serverbound::AcceptCodeOfConduct(Empty).encode())?
            }
            cfg::Clientbound::FinishConfiguration(_) => {
                c.send(&cfg::Serverbound::FinishConfiguration(Empty).encode())?;
                return Ok(registries);
            }
            cfg::Clientbound::Disconnect(p) => {
                return Err(format!("disconnected: {}", text::plain(&p.reason, &language())).into());
            }
            _ => {}
        }
    }
}

/// What a play session saw.
#[derive(Debug, Default)]
pub struct PlayStats {
    pub packets: u32,
    pub decode_errors: u32,
    pub chunks: u32,
}

/// Stay in play for `seconds`, answering keep-alives and pings, printing
/// chat, and keeping `world` up to date when one is given. Sends no movement
/// or other input.
pub fn stay(
    c: &mut Connection,
    registries: &Dynamic,
    mut world: Option<(&BlockTable, &mut Option<World>)>,
    mut record: Option<&mut Option<sb_world::trace::Trace>>,
    cache: Option<(&std::path::Path, &str)>,
    seconds: u64,
) -> Res<PlayStats> {
    let lang = language();
    let biome_bits = ceil_log2(registries.len("minecraft:worldgen/biome"));
    // Remembered chunks: one store per server and dimension.
    let mut store: Option<sb_world::store::Store> = None;
    let mut last_save = Instant::now();
    let new_level = |world: &mut Option<(&BlockTable, &mut Option<World>)>,
                         store: &mut Option<sb_world::store::Store>,
                         dimension_type: i32,
                         dimension: &str|
     -> Res<()> {
        let Some((table, w)) = world else { return Ok(()) };
        if let (Some(old), Some(s)) = (w.as_mut(), store.as_ref()) {
            s.save(old)?;
        }
        let d = registries.dimension(dimension_type);
        let mut fresh = World::new(d.min_y, d.height, table.global_bits(), biome_bits);
        *store = None;
        if let Some((root, server)) = cache {
            fresh.remember = true;
            let s = sb_world::store::Store::open(root, &format!("{server}/{dimension}"), table, d.min_y, d.height)?;
            let loaded = s.load_into(&mut fresh)?;
            println!("cache: {loaded} remembered columns for {dimension}");
            *store = Some(s);
        }
        **w = Some(fresh);
        Ok(())
    };
    c.reader.set_read_timeout(Some(Duration::from_millis(500)))?;
    let start = Instant::now();
    let mut stats = PlayStats::default();
    // The player as the server last placed it: position, yaw, pitch.
    let mut me = ([0.0f64; 3], 0.0f32, 0.0f32);
    while start.elapsed() < Duration::from_secs(seconds) {
        let (id, payload) = match c.recv() {
            Ok(p) => p,
            Err(e) if e.is_timed_out() => continue,
            Err(e) => return Err(e.into()),
        };
        stats.packets += 1;
        if let Some(Some(trace)) = record.as_deref_mut() {
            trace.push(start.elapsed().as_millis() as u32, id, &payload);
        }
        let packet = match play::Clientbound::decode(id, &payload) {
            Ok(p) => p,
            Err(_) => {
                stats.decode_errors += 1;
                continue;
            }
        };
        match &packet {
            play::Clientbound::Login(p) => {
                println!("joined {} as entity {}", p.spawn.dimension, p.player_id);
                new_level(&mut world, &mut store, p.spawn.dimension_type, &p.spawn.dimension)?;
                if let Some(slot) = record.as_deref_mut()
                    && slot.is_none()
                {
                    let d = registries.dimension(p.spawn.dimension_type);
                    let global_bits = world.as_ref().map_or(16, |(t, _)| t.global_bits());
                    *slot = Some(sb_world::trace::Trace::new(sb_world::trace::Header {
                        min_y: d.min_y,
                        height: d.height,
                        global_bits,
                        biome_bits,
                        note: format!("{}", p.spawn.dimension),
                    }));
                }
                c.send(&play::Serverbound::PlayerLoaded(Empty).encode())?;
            }
            play::Clientbound::Respawn(p) => {
                new_level(&mut world, &mut store, p.spawn.dimension_type, &p.spawn.dimension)?
            }
            // ClientPacketListener.handleMovePlayer: apply the (possibly
            // relative) position and look, then confirm the teleport with
            // where it put us.
            play::Clientbound::PlayerPosition(p) => {
                use play::relative as rel;
                let pick = |bit: i32, base: f64, v: f64| if p.relatives & bit != 0 { base + v } else { v };
                me.0 = [
                    pick(rel::X, me.0[0], p.position[0]),
                    pick(rel::Y, me.0[1], p.position[1]),
                    pick(rel::Z, me.0[2], p.position[2]),
                ];
                me.1 = if p.relatives & rel::Y_ROT != 0 { me.1 + p.yaw } else { p.yaw };
                let base_pitch = if p.relatives & rel::X_ROT != 0 { me.2 } else { 0.0 };
                me.2 = (base_pitch + p.pitch).clamp(-90.0, 90.0);
                c.send(
                    &play::Serverbound::AcceptTeleportation(play::AcceptTeleportation {
                        id: p.teleport,
                        x: me.0[0],
                        y: me.0[1],
                        z: me.0[2],
                        yaw: me.1,
                        pitch: me.2,
                    })
                    .encode(),
                )?;
            }
            play::Clientbound::KeepAlive(p) => {
                c.send(&play::Serverbound::KeepAlive(cfg::KeepAlive { id: p.id }).encode())?
            }
            play::Clientbound::Ping(p) => {
                c.send(&play::Serverbound::Pong(cfg::Ping { id: p.id }).encode())?
            }
            // The server waits for this before sending the next batch. 64 is
            // vanilla's ceiling, and what Horizon sends.
            play::Clientbound::ChunkBatchFinished(_) => c.send(
                &play::Serverbound::ChunkBatchReceived(play::ChunkBatchReceived { chunks_per_tick: 64.0 })
                    .encode(),
            )?,
            play::Clientbound::LevelChunkWithLight(_) => stats.chunks += 1,
            play::Clientbound::SystemChat(p) if !p.overlay => {
                println!("chat: {}", text::plain(&p.content, &lang))
            }
            play::Clientbound::Disconnect(p) => {
                return Err(format!("disconnected: {}", text::plain(&p.reason, &lang)).into());
            }
            _ => {}
        }
        if let Some((_, Some(w))) = &mut world {
            w.apply(&packet)?;
            if let Some(s) = &store
                && last_save.elapsed() >= Duration::from_secs(10)
            {
                s.save(w)?;
                last_save = Instant::now();
            }
        }
    }
    if let (Some((_, Some(w))), Some(s)) = (&mut world, &store) {
        let saved = s.save(w)?;
        println!("cache: saved {saved} columns");
    }
    println!(
        "stayed connected {seconds}s: {} packets, {} chunks, {} decode errors",
        stats.packets, stats.chunks, stats.decode_errors
    );
    Ok(stats)
}
