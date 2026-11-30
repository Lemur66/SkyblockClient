//! Connection logic shared by the `sb-client` binary and its tests.

use horizon_protocol::{
    PROTOCOL_VERSION,
    connection::Connection,
    crypto,
    packets::{Empty, configuration as cfg, handshake, login, play},
    rsa::RsaPublicKey,
    text::{self, Language},
};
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

/// The configuration phase, up to Finish Configuration.
pub fn configure(c: &mut Connection) -> Res<()> {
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
                return Ok(());
            }
            cfg::Clientbound::Disconnect(p) => {
                return Err(format!("disconnected: {}", text::plain(&p.reason, &language())).into());
            }
            _ => {}
        }
    }
}

/// Stay in play for `seconds`, answering keep-alives and pings and printing
/// chat. Sends no movement or other input.
pub fn stay(c: &mut Connection, seconds: u64) -> Res<()> {
    let lang = language();
    c.reader.set_read_timeout(Some(Duration::from_millis(500)))?;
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
            Ok(play::Clientbound::KeepAlive(p)) => c.send(&play::Serverbound::KeepAlive(p).encode())?,
            Ok(play::Clientbound::Ping(p)) => c.send(&play::Serverbound::Pong(p).encode())?,
            Ok(play::Clientbound::SystemChat(p)) if !p.overlay => {
                println!("chat: {}", text::plain(&p.content, &lang))
            }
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
