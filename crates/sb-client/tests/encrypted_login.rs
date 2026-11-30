//! The encrypted login against a mock server playing a real online-mode
//! server's side: RSA key exchange, challenge check, AES/CFB8 on both
//! directions, then compression inside the encryption.

use horizon_protocol::{
    connection::Connection,
    crypto,
    packets::{Empty, handshake, login},
    rsa::RsaPrivateKey,
};
use sb_client::{Identity, login};
use std::{net::TcpListener, time::Duration};

/// A server that asks for encryption (`authenticate` decides whether the
/// client must also do the session join), then finishes the login.
fn server(authenticate: bool) -> (u16, std::thread::JoinHandle<Result<String, String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || -> Result<String, String> {
        let e = |e: horizon_protocol::Error| e.to_string();
        let (stream, _) = listener.accept().unwrap();
        let mut c = Connection::from_stream(stream).map_err(e)?;
        let (id, payload) = c.recv().map_err(e)?;
        let handshake::Serverbound::Intention(intent) =
            handshake::Serverbound::decode(id, &payload).map_err(e)?
        else {
            return Err("expected handshake".into());
        };
        assert_eq!(intent.intent, handshake::LOGIN);
        let (id, payload) = c.recv().map_err(e)?;
        let login::Serverbound::Hello(hello) = login::Serverbound::decode(id, &payload).map_err(e)?
        else {
            return Err("expected hello".into());
        };
        let key = RsaPrivateKey::generate(1024).map_err(e)?;
        let challenge = [9u8, 8, 7, 6];
        c.send(
            &login::Clientbound::Hello(login::Hello {
                server_id: String::new(),
                public_key: key.public_der(),
                challenge: challenge.to_vec(),
                should_authenticate: authenticate,
            })
            .encode(),
        )
        .map_err(e)?;
        let (id, payload) = match c.recv() {
            Ok(p) => p,
            // The client refused before answering.
            Err(_) => return Ok("client hung up".into()),
        };
        let login::Serverbound::Key(answer) = login::Serverbound::decode(id, &payload).map_err(e)?
        else {
            return Err("expected key".into());
        };
        if key.decrypt(&answer.challenge).map_err(e)? != challenge {
            return Err("challenge mismatch".into());
        }
        let secret: [u8; 16] =
            key.decrypt(&answer.key).map_err(e)?.try_into().map_err(|_| "secret size")?;
        c.enable_encryption(&secret);
        c.send(&login::Clientbound::Compression(login::Compression { threshold: 64 }).encode())
            .map_err(e)?;
        c.set_compression(64);
        c.send(
            &login::Clientbound::LoginFinished(login::LoginFinished {
                profile: login::GameProfile {
                    uuid: hello.uuid,
                    // Long enough to exercise compressed frames under encryption.
                    name: hello.name.clone(),
                    properties: vec![login::Property {
                        name: "textures".into(),
                        value: "x".repeat(300),
                        signature: None,
                    }],
                },
                session: 0,
            })
            .encode(),
        )
        .map_err(e)?;
        let (id, payload) = c.recv().map_err(e)?;
        match login::Serverbound::decode(id, &payload).map_err(e)? {
            login::Serverbound::LoginAcknowledged(Empty) => Ok(hello.name),
            _ => Err("expected login acknowledged".into()),
        }
    });
    (port, handle)
}

fn connect(port: u16) -> Connection {
    let c = Connection::connect("127.0.0.1", port, Duration::from_secs(5)).unwrap();
    c.reader.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    c
}

#[test]
fn encryption_without_authentication_completes_the_login() {
    let (port, server) = server(false);
    let mut c = connect(port);
    let name = login(&mut c, "127.0.0.1", port, &Identity::Offline("Cipher")).unwrap();
    assert_eq!(name, "Cipher");
    assert_eq!(server.join().unwrap().unwrap(), "Cipher");
}

#[test]
fn an_online_mode_server_needs_a_signed_in_account() {
    let (port, server) = server(true);
    let mut c = connect(port);
    let err = login(&mut c, "127.0.0.1", port, &Identity::Offline("Cipher")).unwrap_err();
    assert!(err.to_string().contains("online-mode"), "{err}");
    drop(c);
    assert_eq!(server.join().unwrap().unwrap(), "client hung up");
}

#[test]
fn the_server_hash_matches_vanillas_known_values() {
    // With an empty server ID and no key, the hash is the Java-formatted
    // SHA-1 of the secret: the protocol documentation's published examples.
    for (input, digest) in [
        ("Notch", "4ed1f46bbe04bc756bcb17c0c7ce3e4632f06a48"),
        ("jeb_", "-7c9d5b0044c130109a5d7b5fb5c317c02b4e28c1"),
        ("simon", "88e16a1019277b15d58faf0541e11910eb756f6"),
    ] {
        assert_eq!(crypto::server_hash("", input.as_bytes(), &[]), digest);
    }
}
