//! Connection logic shared by the `sb-client` binary and its tests.

use horizon_protocol::{
    PROTOCOL_VERSION,
    connection::{ConnWriter, Connection},
    crypto,
    packets::{Empty, configuration as cfg, handshake, login},
    registry::Dynamic,
    rsa::RsaPublicKey,
    text::{self, Language},
};
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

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
            cfg::Clientbound::UpdateTags(p) => registries.add_tags(&p),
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

pub mod interact;
pub mod menu;
pub mod session;
pub use interact::Buttons;
pub use session::{PlayStats, Session};

/// Connect to `host:port`, IPv4 addresses first, giving up after `timeout`.
///
/// Each address is tried with a plain blocking connect on a thread of its
/// own, rather than std's `connect_timeout`, which on some Windows setups
/// fails with error 997 ("overlapped I/O operation is in progress").
pub fn connect(host: &str, port: u16, timeout: Duration) -> Res<Connection> {
    use std::net::{TcpStream, ToSocketAddrs};
    let mut addrs: Vec<_> = (host, port).to_socket_addrs().map_err(|e| format!("unknown server {host}: {e}"))?.collect();
    addrs.sort_by_key(std::net::SocketAddr::is_ipv6);
    if addrs.is_empty() {
        return Err(format!("unknown server {host}").into());
    }
    let (tx, rx) = mpsc::channel();
    for addr in addrs.iter().copied() {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send((addr, TcpStream::connect(addr)));
        });
    }
    drop(tx);
    let deadline = Instant::now() + timeout;
    let mut errors = Vec::new();
    loop {
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok((_, Ok(stream))) => return Ok(Connection::from_stream(stream)?),
            Ok((addr, Err(e))) => errors.push(format!("{addr}: {e}")),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                errors.push(format!("no answer within {} s", timeout.as_secs()));
                break;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    Err(format!("could not connect to {host}:{port} ({}). Is the server running?", errors.join("; ")).into())
}

/// What the server sends, read on a thread of its own with blocking reads.
///
/// No read timeouts once in play: on Windows a receive that times out leaves
/// the socket in an indeterminate state (Microsoft's documentation for
/// `SO_RCVTIMEO`), and some setups then fail reads with error 997.
pub struct Incoming(mpsc::Receiver<horizon_protocol::Result<(i32, Vec<u8>)>>);

impl Incoming {
    /// The next packet, waiting at most `wait`; `None` if none came.
    pub fn next(&self, wait: Duration) -> Res<Option<(i32, Vec<u8>)>> {
        match self.0.recv_timeout(wait) {
            Ok(packet) => Ok(Some(packet?)),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err("the connection closed".into()),
        }
    }

    /// The next packet if one is waiting.
    pub fn try_next(&self) -> Res<Option<(i32, Vec<u8>)>> {
        match self.0.try_recv() {
            Ok(packet) => Ok(Some(packet?)),
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => Err("the connection closed".into()),
        }
    }
}

/// Split a connection in play into a reading thread and the writer.
pub fn split(c: Connection) -> Res<(Incoming, ConnWriter)> {
    let (mut reader, writer) = c.split();
    reader.set_read_timeout(None)?;
    let (tx, rx) = mpsc::sync_channel(4096);
    std::thread::Builder::new().name("net-read".into()).spawn(move || {
        loop {
            let packet = reader.recv();
            let failed = packet.is_err();
            if tx.send(packet).is_err() || failed {
                break;
            }
        }
    })?;
    Ok((Incoming(rx), writer))
}

/// Stay in play for `seconds`: handle packets, and tick the player 20
/// times a second with `keys` (no input: stands still, but falls).
/// One tick of scripted input for [`stay`].
#[derive(Clone, Copy, Debug, Default)]
pub struct Step {
    pub keys: sb_physics::Keys,
    pub buttons: Buttons,
    /// Look this way (degrees) before the tick.
    pub pitch: Option<f32>,
}

pub fn stay(c: Connection, session: &mut Session<'_>, seconds: u64, input: impl Fn(u64) -> Step) -> Res<()> {
    let (incoming, mut c) = split(c)?;
    let start = Instant::now();
    let tick = Duration::from_millis(50);
    let mut next = start + tick;
    let mut ticks = 0u64;
    while start.elapsed() < Duration::from_secs(seconds) {
        let wait = next.saturating_duration_since(Instant::now());
        if let Some((id, payload)) = incoming.next(wait)? {
            session.handle(&mut c, id, &payload)?;
        }
        while Instant::now() >= next {
            let step = input(ticks);
            if let (Some(pitch), Some(p)) = (step.pitch, session.player.as_mut()) {
                p.pitch = pitch;
            }
            session.interact(&mut c, step.buttons)?;
            session.tick(&mut c, step.keys)?;
            ticks += 1;
            next += tick;
        }
    }
    session.finish()?;
    let st = &session.stats;
    println!(
        "stayed connected {seconds}s: {} packets, {} chunks, {} decode errors, {} ticks",
        st.packets, st.chunks, st.decode_errors, ticks
    );
    Ok(())
}
