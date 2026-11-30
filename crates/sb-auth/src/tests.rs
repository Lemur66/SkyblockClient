//! The sign-in chain and the session join against a local mock of the
//! Microsoft, Xbox Live and Minecraft services.

use super::*;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex},
};

/// One request the mock saw.
#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    auth: Option<String>,
    body: String,
}

type Route = Box<dyn Fn(&Seen, usize) -> (u16, String) + Send + Sync>;

/// An HTTP/1.1 server answering each request with `route(request, nth call of that path)`.
fn mock(route: Route) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::<Seen>::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() || line.is_empty() {
                continue;
            }
            let mut parts = line.split_whitespace();
            let method = parts.next().unwrap_or("").to_owned();
            let path = parts.next().unwrap_or("").to_owned();
            let (mut length, mut auth) = (0usize, None);
            loop {
                let mut h = String::new();
                reader.read_line(&mut h).unwrap();
                let h = h.trim_end();
                if h.is_empty() {
                    break;
                }
                let (k, v) = h.split_once(':').unwrap();
                match k.to_ascii_lowercase().as_str() {
                    "content-length" => length = v.trim().parse().unwrap(),
                    "authorization" => auth = Some(v.trim().to_owned()),
                    _ => {}
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let req = Seen { method, path, auth, body: String::from_utf8_lossy(&body).into() };
            let nth = {
                let mut log = log.lock().unwrap();
                let nth = log.iter().filter(|s| s.path == req.path).count();
                log.push(req.clone());
                nth
            };
            let (status, text) = route(&req, nth);
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                text.len()
            );
        }
    });
    (base, seen)
}

fn endpoints(base: &str) -> Endpoints {
    Endpoints {
        microsoft: format!("{base}/ms"),
        xbox_user: format!("{base}/xbl"),
        xsts: format!("{base}/xsts"),
        minecraft: format!("{base}/mc"),
        discovery: format!("{base}/discovery"),
    }
}

/// The services answering a sign-in that works, with `launcher_login` and
/// `xsts` overridable.
fn services(xsts: (u16, &'static str), launcher_login: (u16, &'static str)) -> Route {
    Box::new(move |req, nth| {
        let ok = |s: &str| (200, s.to_owned());
        match req.path.as_str() {
            "/ms/devicecode" => ok(r#"{"user_code":"ABCD-1234","device_code":"secret-device","verification_uri":"https://www.microsoft.com/link","interval":1,"expires_in":900}"#),
            "/ms/token" if nth == 0 => (400, r#"{"error":"authorization_pending"}"#.into()),
            "/ms/token" => ok(r#"{"access_token":"ms-access","refresh_token":"ms-refresh"}"#),
            "/xbl" => ok(r#"{"Token":"xbl-token","DisplayClaims":{"xui":[{"uhs":"userhash"}]}}"#),
            "/xsts" => (xsts.0, xsts.1.into()),
            "/mc/launcher/login" => (launcher_login.0, launcher_login.1.into()),
            "/mc/authentication/login_with_xbox" => (403, "{}".into()),
            "/mc/entitlements/mcstore" => ok(r#"{"items":[{"name":"product_minecraft"},{"name":"game_minecraft"}]}"#),
            "/mc/minecraft/profile" => ok(r#"{"id":"0123456789abcdef0123456789abcdef","name":"Builder"}"#),
            _ => (404, "{}".into()),
        }
    })
}

const XSTS_OK: (u16, &str) =
    (200, r#"{"Token":"xsts-token","DisplayClaims":{"xui":[{"uhs":"userhash","xid":"2535"}]}}"#);
const LAUNCHER_OK: (u16, &str) = (200, r#"{"access_token":"mc-token","expires_in":86400}"#);

#[test]
fn full_sign_in_reaches_a_profile() {
    let (base, seen) = mock(services(XSTS_OK, LAUNCHER_OK));
    let mut shown = None;
    let session = sign_in(&endpoints(&base), "my-client-id", |c| shown = Some(c.user_code.clone()))
        .unwrap();
    assert_eq!(shown.as_deref(), Some("ABCD-1234"));
    assert_eq!(session.name, "Builder");
    assert_eq!(session.uuid, 0x0123456789abcdef0123456789abcdef);
    assert_eq!(session.xuid.as_deref(), Some("2535"));
    assert_eq!(session.refresh_token(), "ms-refresh");

    let seen = seen.lock().unwrap();
    let paths: Vec<_> = seen.iter().map(|s| s.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "/ms/devicecode",
            "/ms/token",
            "/ms/token",
            "/xbl",
            "/xsts",
            "/mc/launcher/login",
            "/mc/entitlements/mcstore",
            "/mc/minecraft/profile"
        ]
    );
    assert!(seen[0].body.contains("client_id=my-client-id"));
    assert!(seen[2].body.contains("device_code=secret-device"));
    assert!(seen[3].body.contains("d=ms-access"));
    assert!(seen[5].body.contains("XBL3.0 x=userhash;xsts-token"));
    assert_eq!(seen[6].auth.as_deref(), Some("Bearer mc-token"));
    assert_eq!(seen[7].auth.as_deref(), Some("Bearer mc-token"));
}

#[test]
fn secrets_stay_out_of_debug_output() {
    let (base, _) = mock(services(XSTS_OK, LAUNCHER_OK));
    let session = sign_in(&endpoints(&base), "id", |_| {}).unwrap();
    let text = format!("{session:?}");
    assert!(!text.contains("mc-token") && !text.contains("ms-refresh"), "{text}");
}

#[test]
fn xsts_errors_explain_themselves() {
    let (base, _) = mock(services((401, r#"{"XErr":2148916238}"#), LAUNCHER_OK));
    let err = sign_in(&endpoints(&base), "id", |_| {}).unwrap_err();
    assert!(err.contains("child account"), "{err}");
}

#[test]
fn an_unapproved_app_is_named_as_such() {
    let (base, _) = mock(services(XSTS_OK, (403, "{}")));
    let err = sign_in(&endpoints(&base), "id", |_| {}).unwrap_err();
    assert!(err.contains("Mojang has not approved"), "{err}");
}

fn session() -> Session {
    Session {
        name: "Builder".into(),
        uuid: 0x0123456789abcdef0123456789abcdef,
        xuid: None,
        expires_at: 0,
        access_token: "mc-token".into(),
        refresh_token: "ms-refresh".into(),
    }
}

#[test]
fn join_posts_the_hash_to_the_discovered_endpoint() {
    let base = Arc::new(Mutex::new(String::new()));
    let b = base.clone();
    let (url, seen) = mock(Box::new(move |req, _| match req.path.as_str() {
        "/discovery" => (
            200,
            format!(
                r#"{{"discovery":{{"session":{{"endpoints":{{"join":{{"uri":"{}/session/join"}}}}}}}}}}"#,
                b.lock().unwrap()
            ),
        ),
        "/session/join" => (204, String::new()),
        _ => (404, "{}".into()),
    }));
    *base.lock().unwrap() = url.clone();
    join_server(&endpoints(&url), &session(), "-5f2a").unwrap();
    let seen = seen.lock().unwrap();
    let join = seen.iter().find(|s| s.path == "/session/join").unwrap();
    assert_eq!(join.method, "POST");
    let body: Value = serde_json::from_str(&join.body).unwrap();
    assert_eq!(body["accessToken"], "mc-token");
    assert_eq!(body["selectedProfile"], "0123456789abcdef0123456789abcdef");
    assert_eq!(body["serverId"], "-5f2a");
}

#[test]
fn join_errors_are_classified() {
    let v = |s: &str| serde_json::from_str::<Value>(s).unwrap();
    assert_eq!(
        JoinError::from_response(403, &v(r#"{"error":"ForbiddenOperationException"}"#)),
        JoinError::InvalidSession
    );
    assert_eq!(
        JoinError::from_response(403, &v(r#"{"error":"multiplayer.access.banned"}"#)),
        JoinError::Banned
    );
    assert_eq!(JoinError::from_response(503, &Value::Null), JoinError::Unavailable);
    assert_eq!(
        JoinError::from_response(429, &v(r#"{"errorMessage":"slow"}"#)),
        JoinError::RateLimited("slow".into())
    );
}
