//! Microsoft account sign-in for Minecraft: Java Edition, and the session
//! "join" call online-mode servers check.
//!
//! The flow: Microsoft OAuth device code -> Xbox Live user token -> XSTS
//! token -> Minecraft access token -> ownership check -> profile. The player
//! signs in on Microsoft's own page; their password never reaches this code.
//!
//! Adapted from Horizon's launcher (`launcher/src/account.rs`) and client
//! (`crates/horizon-client-render/src/auth.rs`), LGPL-3.0-or-later; see
//! NOTICE.md.
//!
//! Tokens are kept in memory only and never logged, printed or written.
//!
//! The Azure app (client ID) is [`DEFAULT_CLIENT_ID`], or `SKYBLOCK_MSA_CLIENT_ID`
//! to override it. Mojang must approve an app before the Minecraft services
//! accept its tokens.

use serde_json::{Value, json};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SCOPE: &str = "XboxLive.signin offline_access";
pub const CLIENT_ID_VAR: &str = "SKYBLOCK_MSA_CLIENT_ID";
pub const DEFAULT_DISCOVERY: &str = "https://discovery.minecraftservices.com/minecraft/client";

/// SkyblockClient's own Azure app registration ("HySkyblockClient", personal
/// Microsoft accounts). Client IDs are public identifiers, not secrets. Forks
/// must register their own app instead of using this one.
pub const DEFAULT_CLIENT_ID: &str = "da29f4de-63ea-4243-9acd-84358a6a8563";

/// The Azure app to sign in with: `SKYBLOCK_MSA_CLIENT_ID` if set and not
/// empty, else [`DEFAULT_CLIENT_ID`].
pub fn client_id() -> String {
    std::env::var(CLIENT_ID_VAR)
        .ok()
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| DEFAULT_CLIENT_ID.to_owned())
}

/// Where requests go: the real services, or a mock in tests.
#[derive(Clone, Debug)]
pub struct Endpoints {
    /// OAuth 2.0 v2 endpoints for personal accounts (`…/devicecode`, `…/token`).
    pub microsoft: String,
    pub xbox_user: String,
    pub xsts: String,
    /// api.minecraftservices.com
    pub minecraft: String,
    /// The services discovery document (holds the session join URL).
    pub discovery: String,
}

impl Endpoints {
    pub fn live() -> Self {
        Self {
            microsoft: "https://login.microsoftonline.com/consumers/oauth2/v2.0".into(),
            xbox_user: "https://user.auth.xboxlive.com/user/authenticate".into(),
            xsts: "https://xsts.auth.xboxlive.com/xsts/authorize".into(),
            minecraft: "https://api.minecraftservices.com".into(),
            discovery: DEFAULT_DISCOVERY.into(),
        }
    }
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(20))
        .timeout_connect(Duration::from_secs(10))
        .user_agent(concat!("SkyblockClient/", env!("CARGO_PKG_VERSION")))
        .build()
}

enum Body<'a> {
    Form(Vec<(&'a str, &'a str)>),
    Json(Value),
}

/// One request: the status and the JSON body (Null when there is none).
/// Errors name the service, never the URL query or the request body.
fn send(
    method: &str,
    url: &str,
    bearer: Option<&str>,
    body: Option<Body>,
    service: &str,
) -> Result<(u16, Value), String> {
    let mut req = agent().request(method, url);
    if let Some(token) = bearer {
        req = req.set("Authorization", &format!("Bearer {token}"));
    }
    let result = match body {
        None => req.call(),
        Some(Body::Form(fields)) => req.send_form(&fields),
        Some(Body::Json(v)) => req.set("Accept", "application/json").send_json(v),
    };
    let response = match result {
        Ok(r) | Err(ureq::Error::Status(_, r)) => r,
        Err(ureq::Error::Transport(_)) => {
            return Err(format!("Could not reach {service}. Check your internet connection."));
        }
    };
    let status = response.status();
    let text = response.into_string().unwrap_or_default();
    Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
}

fn str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

// ----- Device-code flow -----------------------------------------------------

/// What the player types at the verification page.
pub struct DeviceCode {
    pub user_code: String,
    pub verification_uri: String,
    pub interval: u64,
    pub expires_at: u64,
    device_code: String,
}

impl std::fmt::Debug for DeviceCode {
    // The device code can be traded for tokens once approved: never shown.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceCode")
            .field("user_code", &self.user_code)
            .field("verification_uri", &self.verification_uri)
            .finish_non_exhaustive()
    }
}

/// Microsoft tokens. The access token is only used for the Xbox step.
pub struct MsTokens {
    access: String,
    refresh: String,
}

impl std::fmt::Debug for MsTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MsTokens(<hidden>)")
    }
}

pub fn device_code(ep: &Endpoints, client_id: &str) -> Result<DeviceCode, String> {
    let (status, v) = send(
        "POST",
        &format!("{}/devicecode", ep.microsoft),
        None,
        Some(Body::Form(vec![("client_id", client_id), ("scope", SCOPE)])),
        "Microsoft",
    )?;
    match (status, str_field(&v, "user_code"), str_field(&v, "device_code")) {
        (200, Some(user_code), Some(device_code)) => Ok(DeviceCode {
            user_code,
            verification_uri: str_field(&v, "verification_uri")
                .unwrap_or_else(|| "https://www.microsoft.com/link".into()),
            interval: v.get("interval").and_then(Value::as_u64).unwrap_or(5).clamp(1, 60),
            expires_at: now().saturating_add(
                v.get("expires_in").and_then(Value::as_u64).unwrap_or(900).min(3600),
            ),
            device_code,
        }),
        _ => Err(oauth_error(&v)),
    }
}

fn oauth_error(v: &Value) -> String {
    match v.get("error").and_then(Value::as_str) {
        Some("authorization_declined") => "Sign-in was declined in the browser.".into(),
        Some("expired_token") => "The sign-in code expired. Start again.".into(),
        Some("bad_verification_code") => "The sign-in code was not recognised. Start again.".into(),
        Some("invalid_grant") => "Your Microsoft sign-in expired. Sign in again.".into(),
        Some("invalid_client" | "unauthorized_client") => {
            "Microsoft refused this app registration (client ID).".into()
        }
        Some(other) => format!("Microsoft sign-in failed ({other})."),
        None => "Microsoft sign-in failed.".into(),
    }
}

enum Poll {
    Pending,
    SlowDown,
    Done(MsTokens),
}

fn poll(ep: &Endpoints, client_id: &str, code: &DeviceCode) -> Result<Poll, String> {
    let (status, v) = send(
        "POST",
        &format!("{}/token", ep.microsoft),
        None,
        Some(Body::Form(vec![
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ("client_id", client_id),
            ("device_code", &code.device_code),
        ])),
        "Microsoft",
    )?;
    match v.get("error").and_then(Value::as_str) {
        Some("authorization_pending") => Ok(Poll::Pending),
        Some("slow_down") => Ok(Poll::SlowDown),
        _ => ms_tokens(status, &v).map(Poll::Done),
    }
}

fn ms_tokens(status: u16, v: &Value) -> Result<MsTokens, String> {
    match (status, str_field(v, "access_token"), str_field(v, "refresh_token")) {
        (200, Some(access), Some(refresh)) => Ok(MsTokens { access, refresh }),
        _ => Err(oauth_error(v)),
    }
}

/// Wait while the player signs in in the browser, polling as Microsoft asks.
pub fn wait_for_sign_in(
    ep: &Endpoints,
    client_id: &str,
    code: &DeviceCode,
) -> Result<MsTokens, String> {
    let mut interval = code.interval;
    loop {
        std::thread::sleep(Duration::from_secs(interval));
        if now() > code.expires_at {
            return Err("The sign-in code expired. Start again.".into());
        }
        match poll(ep, client_id, code)? {
            Poll::Pending => {}
            Poll::SlowDown => interval = (interval + 5).min(60),
            Poll::Done(tokens) => return Ok(tokens),
        }
    }
}

/// New Microsoft tokens from a refresh token (no browser needed).
pub fn refresh(ep: &Endpoints, client_id: &str, refresh_token: &str) -> Result<MsTokens, String> {
    let (status, v) = send(
        "POST",
        &format!("{}/token", ep.microsoft),
        None,
        Some(Body::Form(vec![
            ("grant_type", "refresh_token"),
            ("client_id", client_id),
            ("refresh_token", refresh_token),
            ("scope", SCOPE),
        ])),
        "Microsoft",
    )?;
    ms_tokens(status, &v)
}

// ----- Xbox Live, XSTS, Minecraft -------------------------------------------

fn xsts_error(code: u64) -> String {
    match code {
        2148916233 => "This Microsoft account has no Xbox profile yet. Sign in once at xbox.com, then try again.".into(),
        2148916235 => "Xbox Live is not available in your country or region.".into(),
        2148916236 | 2148916237 => "This account needs adult verification on xbox.com first.".into(),
        2148916238 => "This is a child account: an adult has to add it to a Microsoft family first.".into(),
        other => format!("Xbox Live refused the sign-in (error {other})."),
    }
}

/// A signed-in Minecraft account. The access token stays private.
pub struct Session {
    pub name: String,
    /// Profile UUID.
    pub uuid: u128,
    pub xuid: Option<String>,
    pub expires_at: u64,
    access_token: String,
    refresh_token: String,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("name", &self.name)
            .field("uuid", &format!("{:032x}", self.uuid))
            .field("access_token", &"<hidden>")
            .finish()
    }
}

impl Session {
    /// The Microsoft refresh token, for a later [`refresh`]. Handle as a secret.
    pub fn refresh_token(&self) -> &str {
        &self.refresh_token
    }
}

/// Microsoft tokens -> Xbox Live -> XSTS -> Minecraft token, ownership, profile.
pub fn finish_sign_in(ep: &Endpoints, ms: MsTokens) -> Result<Session, String> {
    let (status, xbl) = send(
        "POST",
        &ep.xbox_user,
        None,
        Some(Body::Json(json!({
            "Properties": {
                "AuthMethod": "RPS",
                "SiteName": "user.auth.xboxlive.com",
                "RpsTicket": format!("d={}", ms.access),
            },
            "RelyingParty": "http://auth.xboxlive.com",
            "TokenType": "JWT",
        }))),
        "Xbox Live",
    )?;
    let xbl_token = str_field(&xbl, "Token")
        .filter(|_| status == 200)
        .ok_or("Xbox Live refused the sign-in.")?;
    let (status, xsts) = send(
        "POST",
        &ep.xsts,
        None,
        Some(Body::Json(json!({
            "Properties": { "SandboxId": "RETAIL", "UserTokens": [xbl_token] },
            "RelyingParty": "rp://api.minecraftservices.com/",
            "TokenType": "JWT",
        }))),
        "Xbox Live",
    )?;
    if let Some(code) = xsts.get("XErr").and_then(Value::as_u64) {
        return Err(xsts_error(code));
    }
    let claims = xsts.pointer("/DisplayClaims/xui/0");
    let (Some(xsts_token), Some(uhs)) = (
        str_field(&xsts, "Token").filter(|_| status == 200),
        claims.and_then(|c| str_field(c, "uhs")),
    ) else {
        return Err("Xbox Live refused the sign-in.".into());
    };
    let xuid = claims.and_then(|c| str_field(c, "xid"));
    let (token, expires_in) = minecraft_token(ep, &format!("XBL3.0 x={uhs};{xsts_token}"))?;
    if !owns_game(ep, &token)? {
        return Err("This account doesn't own Minecraft: Java Edition.".into());
    }
    let (uuid, name) = profile(ep, &token)?.ok_or(
        "This account has no Minecraft profile yet. Create one at minecraft.net, then sign in again.",
    )?;
    Ok(Session {
        name,
        uuid,
        xuid,
        expires_at: now().saturating_add(expires_in.min(7 * 86_400)),
        access_token: token,
        refresh_token: ms.refresh,
    })
}

/// `launcher/login` first (it names the profile for new accounts), then
/// `login_with_xbox` as the fallback.
fn minecraft_token(ep: &Endpoints, xtoken: &str) -> Result<(String, u64), String> {
    let lifetime = |v: &Value| v.get("expires_in").and_then(Value::as_u64).unwrap_or(86400);
    if let Ok((200, v)) = send(
        "POST",
        &format!("{}/launcher/login", ep.minecraft),
        None,
        Some(Body::Json(json!({ "xtoken": xtoken, "platform": "PC_LAUNCHER" }))),
        "the Minecraft services",
    ) && let Some(token) = str_field(&v, "access_token")
    {
        return Ok((token, lifetime(&v)));
    }
    let (status, mc) = send(
        "POST",
        &format!("{}/authentication/login_with_xbox", ep.minecraft),
        None,
        Some(Body::Json(json!({ "identityToken": xtoken }))),
        "the Minecraft services",
    )?;
    match (status, str_field(&mc, "access_token")) {
        (200, Some(token)) => Ok((token, lifetime(&mc))),
        (403, _) => Err(format!(
            "The Minecraft services refused this app: Mojang has not approved the client ID in {CLIENT_ID_VAR} yet."
        )),
        (429, _) => Err("Too many sign-ins in a short time. Wait a minute and try again.".into()),
        _ => Err("The Minecraft services refused the sign-in.".into()),
    }
}

fn owns_game(ep: &Endpoints, token: &str) -> Result<bool, String> {
    let (status, v) = send(
        "GET",
        &format!("{}/entitlements/mcstore", ep.minecraft),
        Some(token),
        None,
        "the Minecraft services",
    )?;
    if status != 200 {
        return Err("Could not check which games this account owns.".into());
    }
    Ok(v.get("items").and_then(Value::as_array).is_some_and(|items| {
        items.iter().any(|i| {
            matches!(
                i.get("name").and_then(Value::as_str),
                Some("game_minecraft" | "product_minecraft")
            )
        })
    }))
}

fn profile(ep: &Endpoints, token: &str) -> Result<Option<(u128, String)>, String> {
    let (status, v) = send(
        "GET",
        &format!("{}/minecraft/profile", ep.minecraft),
        Some(token),
        None,
        "the Minecraft services",
    )?;
    if status == 404 {
        return Ok(None);
    }
    let (Some(id), Some(name)) = (str_field(&v, "id"), str_field(&v, "name")) else {
        return Err("Could not read the Minecraft profile.".into());
    };
    let uuid = u128::from_str_radix(&id.replace('-', ""), 16)
        .map_err(|_| "The Minecraft profile has a malformed UUID.")?;
    Ok(Some((uuid, name)))
}

/// The whole interactive sign-in. `show` is called once with the code the
/// player types at the verification page.
pub fn sign_in(
    ep: &Endpoints,
    client_id: &str,
    show: impl FnOnce(&DeviceCode),
) -> Result<Session, String> {
    let code = device_code(ep, client_id)?;
    show(&code);
    let ms = wait_for_sign_in(ep, client_id, &code)?;
    finish_sign_in(ep, ms)
}

// ----- Session join ---------------------------------------------------------

/// Why the session service refused a join.
#[derive(Debug, PartialEq, Eq)]
pub enum JoinError {
    Unavailable,
    InvalidSession,
    InsufficientPrivileges,
    Banned,
    RateLimited(String),
    Other(String),
}

impl JoinError {
    fn from_response(status: u16, v: &Value) -> Self {
        match v.get("error").and_then(Value::as_str).unwrap_or("") {
            "ForbiddenOperationException" => return Self::InvalidSession,
            "multiplayer.access.banned" | "FORCED_USERNAME_CHANGE" => return Self::Banned,
            "InsufficientPrivilegesException" => return Self::InsufficientPrivileges,
            _ => {}
        }
        let message = str_field(v, "errorMessage").unwrap_or_else(|| format!("Status: {status}"));
        match status {
            401 => Self::InvalidSession,
            429 => Self::RateLimited(message),
            500.. => Self::Unavailable,
            _ => Self::Other(message),
        }
    }
}

impl std::fmt::Display for JoinError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable => f.write_str("the authentication servers are unavailable"),
            Self::InvalidSession => f.write_str("invalid session (sign in again)"),
            Self::InsufficientPrivileges => f.write_str("multiplayer is disabled for this account"),
            Self::Banned => f.write_str("this account is banned from multiplayer"),
            Self::RateLimited(m) | Self::Other(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for JoinError {}

fn join_url(ep: &Endpoints) -> Result<String, JoinError> {
    let (status, doc) =
        send("GET", &ep.discovery, None, None, "the Minecraft services").map_err(|_| JoinError::Unavailable)?;
    if status != 200 {
        return Err(JoinError::Unavailable);
    }
    doc.pointer("/discovery/session/endpoints/join/uri")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(JoinError::Unavailable)
}

/// Tell the session service this account is joining the server whose hash is
/// `server_hash`. Retried once if the service doesn't answer.
pub fn join_server(ep: &Endpoints, session: &Session, server_hash: &str) -> Result<(), JoinError> {
    let once = || -> Result<(), JoinError> {
        let url = join_url(ep)?;
        let body = json!({
            "accessToken": session.access_token,
            "selectedProfile": format!("{:032x}", session.uuid),
            "serverId": server_hash,
        });
        let (status, v) = send("POST", &url, None, Some(Body::Json(body)), "the session service")
            .map_err(|_| JoinError::Unavailable)?;
        if (200..300).contains(&status) {
            Ok(())
        } else {
            Err(JoinError::from_response(status, &v))
        }
    };
    let started = Instant::now();
    match once() {
        Err(JoinError::Unavailable) if started.elapsed() < Duration::from_secs(30) => {
            std::thread::sleep(Duration::from_millis(500));
            once()
        }
        r => r,
    }
}

#[cfg(test)]
mod tests;
