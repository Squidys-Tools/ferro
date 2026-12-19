//! First-party Microsoft sign-in: the device-key flow the official Minecraft Launcher itself uses, which
//! needs no Azure application registration. This is a temporary measure — explicitly authorized by ferro's
//! owner until ferro has its own registered Azure application — using Microsoft's own first-party client id
//! (`00000000402b5328`). It is NOT another third-party launcher's application id (AGENTS.md forbids those);
//! it is the id the official launcher signs in with, so sign-in works on a stock build with nothing
//! configured. When `FERRO_MSA_CLIENT_ID`/config supplies ferro's own application id, the standard
//! third-party chain in `auth.rs` is used instead and this flow never engages.
//!
//! The chain, as implemented by the official launcher and documented by several open implementations:
//!
//! 1. A P-256 ECDSA device key (plus a random UUID device id) is generated once per data root and persisted,
//!    encrypted at rest exactly like `accounts.dat` (`xbox-device.dat`). Xbox binds proof-of-possession
//!    tokens to it: every call to the device/sisu/xsts services carries a `Signature` header signed with it.
//! 2. `device/authenticate` exchanges the key for a device token (cached until `NotAfter`).
//! 3. `sisu/authenticate` starts a PKCE web sign-in and returns a URL the user opens. Because the redirect
//!    target is Microsoft's fixed `oauth20_desktop.srf` page — not a loopback listener we control — the user
//!    copies the final page's address out of the browser and pastes it back into ferro.
//! 4. The pasted code is redeemed at `login.live.com/oauth20_token.srf`, then `sisu/authorize` turns it into
//!    user+title tokens, `xsts/authorize` (device-bound) into the Minecraft XSTS token, and everything from
//!    the xtoken onward is the shared `auth::minecraft_session_from_xtoken` tail.
//!
//! Refresh tokens issued by this chain are bound to the first-party client id, so refresh dispatch keys off
//! the client id recorded on the account (see `Core::prepare_auth`): this module refreshes through
//! `sisu/authorize` with a null session id and never re-runs the interactive steps.

use anyhow::{Context as _, Result};
use base64::Engine;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::sec1::ToSec1Point;
use p256::pkcs8::{DecodePrivateKey, EncodePrivateKey, LineEnding};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::mpsc;

use crate::auth::{
    self, Account, AuthEndpoints, AuthError, AuthErrorKind, BrowserOpener, LoginPrompt, MinecraftSession, MsToken, SignInCancel,
};
use crate::paths::Paths;

/// Microsoft's own first-party application id — the one the official Minecraft Launcher uses.
pub(crate) const FIRST_PARTY_CLIENT_ID: &str = "00000000402b5328";
/// Legacy live.com OAuth scope/offer pair that the first-party chain negotiates.
pub(crate) const FIRST_PARTY_SCOPE: &str = "service::user.auth.xboxlive.com::MBI_SSL";
pub(crate) const FIRST_PARTY_REDIRECT: &str = "https://login.live.com/oauth20_desktop.srf";

const DEVICE_FILE: &str = "xbox-device.dat";
/// Unix epoch → Windows FILETIME epoch (1601-01-01) in seconds; FILETIME counts 100 ns intervals.
const WINDOWS_TICKS_PER_SECOND: u64 = 10_000_000;
const UNIX_TO_WINDOWS_EPOCH: u64 = 11_644_473_600;
/// Signing in in the browser can involve several redirects, passwords, passkeys or a new Xbox profile;
/// ten minutes matches the browser flow's patience.
const PASTE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10 * 60);
/// A device token within this much of expiring is re-authenticated instead of risking death mid-chain.
const DEVICE_TOKEN_MARGIN: i64 = 30;

fn windows_time(unix_seconds: u64) -> u64 {
    (unix_seconds + UNIX_TO_WINDOWS_EPOCH) * WINDOWS_TICKS_PER_SECOND
}

fn unix_now() -> u64 {
    auth::now()
}

// ---------------------------------------------------------------------------------------------------------------
// Device key persistence (`xbox-device.dat`)

#[derive(Serialize, Deserialize)]
struct DeviceStore {
    /// Random UUID identifying this device to Xbox services.
    id: String,
    /// PKCS#8 PEM of the P-256 private key.
    key_pem: String,
    /// Cached device token and its `NotAfter` as unix seconds; re-authenticated once expired.
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    token_not_after: Option<i64>,
}

/// A P-256 keypair + UUID identifying this install as one "device" to Xbox services. The key material only
/// ever lives in memory and inside the encrypted `xbox-device.dat`; it is never logged.
pub(crate) struct DeviceKey {
    signing: SigningKey,
    id: uuid::Uuid,
}

impl DeviceKey {
    fn generate() -> Result<DeviceKey> {
        // Rejection sampling instead of SigningKey::random so no RNG trait plumbing is needed and system
        // randomness failure surfaces as an error. A random 32-byte string is almost always a valid scalar.
        for _ in 0..64 {
            let mut bytes = [0_u8; 32];
            getrandom::fill(&mut bytes).context("no system randomness for the Xbox device key")?;
            if let Ok(signing) = SigningKey::from_slice(&bytes) {
                return Ok(DeviceKey { signing, id: uuid::Uuid::new_v4() });
            }
        }
        anyhow::bail!("couldn't generate an Xbox device key");
    }

    fn parse(store: &DeviceStore) -> Option<DeviceKey> {
        let signing = SigningKey::from_pkcs8_pem(&store.key_pem).ok()?;
        let id = uuid::Uuid::parse_str(&store.id).ok()?;
        Some(DeviceKey { signing, id })
    }

    /// The device id as Xbox expects it in the authenticate body: uppercase, hyphenated, braced.
    fn braced_id(&self) -> String {
        format!("{{{}}}", self.id.hyphenated().to_string().to_uppercase())
    }

    /// The proof-of-possession JWK (uncompressed-point coordinates, base64url without padding).
    fn proof_key(&self) -> serde_json::Value {
        let point = self.signing.verifying_key().as_affine().to_sec1_point(false);
        json!({
            "kty": "EC",
            "x": auth::base64url(point.x().map(|c| &c[..]).unwrap_or(&[])),
            "y": auth::base64url(point.y().map(|c| &c[..]).unwrap_or(&[])),
            "crv": "P-256",
            "alg": "ES256",
            "use": "sig",
        })
    }
}

fn device_file(paths: &Paths) -> std::path::PathBuf {
    paths.root.join(DEVICE_FILE)
}

fn load_store(paths: &Paths) -> Option<DeviceStore> {
    let bytes = std::fs::read(device_file(paths)).ok()?;
    let plain = crate::sys::unprotect(&bytes, &paths.root).ok()?;
    serde_json::from_slice(&plain).ok()
}

/// Writes the store encrypted, exactly like `accounts.dat`. Best effort: a device key is expendable — the
/// worst case of a failed write is a fresh device registration on the next sign-in, and the flow must not
/// fail over it. Signing still uses the in-memory key for the rest of this run.
fn save_store(paths: &Paths, store: &DeviceStore) {
    let saved = (|| -> Result<()> {
        let bytes = crate::sys::protect(&serde_json::to_vec(store)?, &paths.root)?;
        crate::fs::write_atomic(&device_file(paths), &bytes)?;
        Ok(())
    })();
    if let Err(err) = saved {
        eprintln!("ferro: couldn't persist the Xbox device key (sign-in continues; a new device is registered next time): {err:#}");
    }
}

/// The device key for this data root, generating and persisting one on first use.
fn device_key(paths: &Paths) -> Result<(DeviceKey, DeviceStore), AuthError> {
    if let Some(store) = load_store(paths)
        && let Some(key) = DeviceKey::parse(&store)
    {
        return Ok((key, store));
    }
    let key = DeviceKey::generate().map_err(|e| AuthError::simple(AuthErrorKind::Malformed, "Xbox sign-in", format!("couldn't create the device key: {e:#}")))?;
    let store = DeviceStore { id: key.id.hyphenated().to_string(), key_pem: pem_string(&key)?, token: None, token_not_after: None };
    save_store(paths, &store);
    Ok((key, store))
}

fn pem_string(key: &DeviceKey) -> Result<String, AuthError> {
    key.signing
        .to_pkcs8_pem(LineEnding::LF)
        .map(|pem| pem.to_string())
        .map_err(|e| AuthError::simple(AuthErrorKind::Malformed, "Xbox sign-in", format!("couldn't encode the device key: {e}")))
}

// ---------------------------------------------------------------------------------------------------------------
// Signed requests

/// Server-time threading: local time signs the first request, then every response's HTTP `Date` header
/// re-anchors the clock, so a skewed system clock can't produce signatures Xbox rejects.
pub(crate) struct ServerClock {
    offset_seconds: i64,
}

impl ServerClock {
    pub(crate) fn new() -> Self {
        Self { offset_seconds: 0 }
    }

    pub(crate) fn observe(&mut self, resp: &reqwest::Response) {
        if let Some(date) = resp.headers().get(reqwest::header::DATE).and_then(|v| v.to_str().ok()).and_then(|v| httpdate::parse_http_date(v).ok())
            && let Ok(since_epoch) = date.duration_since(std::time::UNIX_EPOCH)
        {
            self.offset_seconds = since_epoch.as_secs() as i64 - unix_now() as i64;
        }
    }

    pub(crate) fn unix_now(&self) -> u64 {
        (unix_now() as i64 + self.offset_seconds).max(0) as u64
    }

    fn windows_now(&self) -> u64 {
        windows_time(self.unix_now())
    }
}

/// The exact bytes the signature covers: version, timestamp, method, path, authorization and body, each
/// NUL-terminated in order. Any byte differing from what was sent invalidates the proof of possession, so the
/// same serialized body bytes are used for signing and sending.
pub(crate) fn signature_buffer(windows_ticks: u64, path: &str, authorization: &str, body: &[u8]) -> Vec<u8> {
    let mut buffer = Vec::with_capacity(5 + 9 + 5 + path.len() + authorization.len() + body.len() + 4);
    buffer.extend_from_slice(&1_u32.to_be_bytes());
    buffer.push(0);
    buffer.extend_from_slice(&windows_ticks.to_be_bytes());
    buffer.push(0);
    buffer.extend_from_slice(b"POST");
    buffer.push(0);
    buffer.extend_from_slice(path.as_bytes());
    buffer.push(0);
    buffer.extend_from_slice(authorization.as_bytes());
    buffer.push(0);
    buffer.extend_from_slice(body);
    buffer.push(0);
    buffer
}

/// Signs `signature_buffer` with the device key. P-256's `Signer` implementation hashes the message with
/// SHA-256 internally (ES256), so the raw buffer goes in and the 64-byte r‖s comes out; the header adds the
/// version and timestamp framing and is standard base64.
pub(crate) fn sign_request(signing: &SigningKey, windows_ticks: u64, path: &str, authorization: &str, body: &[u8]) -> String {
    let buffer = signature_buffer(windows_ticks, path, authorization, body);
    let signature: Signature = signing.sign(&buffer);
    let mut out = Vec::with_capacity(12 + 64);
    out.extend_from_slice(&1_i32.to_be_bytes());
    out.extend_from_slice(&windows_ticks.to_be_bytes());
    out.extend_from_slice(&signature.to_bytes());
    base64::engine::general_purpose::STANDARD.encode(out)
}

fn url_path(url: &str) -> String {
    reqwest::Url::parse(url).map(|u| u.path().to_string()).unwrap_or_else(|_| url.to_string())
}

/// POSTs a JSON body to one of the Xbox device/sisu/xsts services with the proof-of-possession signature.
/// `x-xbl-contract-version: 1` rides on every one of these calls except sisu/authorize — that oddity is how
/// the official launcher behaves, so it is deliberate here too.
async fn send_signed(
    http: &reqwest::Client,
    endpoints_key: &SigningKey,
    clock: &mut ServerClock,
    url: &str,
    body: serde_json::Value,
    contract_version: bool,
    context: &'static str,
) -> Result<reqwest::Response, AuthError> {
    let bytes = serde_json::to_vec(&body).map_err(|e| AuthError::malformed(context, e))?;
    let signature = sign_request(endpoints_key, clock.windows_now(), &url_path(url), "", &bytes);
    let resp = auth::send_with_retry(context, || {
        let mut request = http
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "application/json; charset=utf-8")
            .header(reqwest::header::ACCEPT, "application/json")
            .header("Signature", &signature)
            .body(bytes.clone());
        if contract_version {
            request = request.header("x-xbl-contract-version", "1");
        }
        request
    })
    .await?;
    clock.observe(&resp);
    Ok(resp)
}

// ---------------------------------------------------------------------------------------------------------------
// Wire types

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct DeviceTokenResponse {
    token: String,
    not_after: String,
}

#[derive(Deserialize)]
struct SisuAuthorizeResponse {
    #[serde(rename = "UserToken")]
    user_token: TokenHolder,
    #[serde(rename = "TitleToken")]
    title_token: TokenHolder,
}

#[derive(Deserialize)]
struct TokenHolder {
    #[serde(rename = "Token")]
    token: String,
}

/// Days from civil date (Howard Hinnant's algorithm), in unix days.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Parses Xbox's ISO-8601 UTC timestamps (`2026-12-20T15:04:33.1234567Z`, fractional seconds optional,
/// numeric offsets tolerated) into unix seconds. No new dependency for one date shape.
pub(crate) fn parse_iso8601_unix(text: &str) -> Option<i64> {
    fn digits(bytes: &[u8], start: usize, len: usize) -> Option<i64> {
        if start + len > bytes.len() {
            return None;
        }
        let mut value: i64 = 0;
        for &b in &bytes[start..start + len] {
            if !b.is_ascii_digit() {
                return None;
            }
            value = value * 10 + i64::from(b - b'0');
        }
        Some(value)
    }
    let bytes = text.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let year = digits(bytes, 0, 4)?;
    if bytes[4] != b'-' {
        return None;
    }
    let month = digits(bytes, 5, 2)?;
    if bytes[7] != b'-' {
        return None;
    }
    let day = digits(bytes, 8, 2)?;
    if bytes[10] != b'T' && bytes[10] != b't' && bytes[10] != b' ' {
        return None;
    }
    let hour = digits(bytes, 11, 2)?;
    if bytes[13] != b':' {
        return None;
    }
    let minute = digits(bytes, 14, 2)?;
    if bytes[16] != b':' {
        return None;
    }
    let second = digits(bytes, 17, 2)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let mut index = 19;
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        while bytes.get(index).is_some_and(|b| b.is_ascii_digit()) {
            index += 1;
        }
    }
    let offset: i64 = match bytes.get(index) {
        None | Some(b'Z') | Some(b'z') => 0,
        Some(sign @ (b'+' | b'-')) => {
            let hours = digits(bytes, index + 1, 2)?;
            let minutes = if bytes.get(index + 3) == Some(&b':') { digits(bytes, index + 4, 2)? } else { digits(bytes, index + 3, 2)? };
            let magnitude = hours * 3600 + minutes * 60;
            if *sign == b'+' { -magnitude } else { magnitude }
        }
        _ => return None,
    };
    Some(days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second + offset)
}

// ---------------------------------------------------------------------------------------------------------------
// Device token

/// The device token for signed requests, reusing the cached one while its `NotAfter` is comfortably in the
/// future (server-clock time, so a skewed local clock doesn't corrupt the comparison) and otherwise
/// re-authenticating the same device key. The cache persists so sign-in doesn't re-register every launch.
async fn device_token(http: &reqwest::Client, endpoints: &AuthEndpoints, key: &DeviceKey, store: &mut DeviceStore, clock: &mut ServerClock, paths: &Paths) -> Result<String, AuthError> {
    let now = clock.unix_now() as i64;
    if let (Some(token), Some(not_after)) = (&store.token, store.token_not_after)
        && not_after - DEVICE_TOKEN_MARGIN > now
    {
        return Ok(token.clone());
    }
    let body = json!({
        "Properties": {
            "AuthMethod": "ProofOfPossession",
            "Id": key.braced_id(),
            "DeviceType": "Win32",
            "Version": "10.16.0",
            "ProofKey": key.proof_key(),
        },
        "RelyingParty": "http://auth.xboxlive.com",
        "TokenType": "JWT",
    });
    let context = "Xbox device authentication";
    let resp = send_signed(http, &key.signing, clock, &endpoints.xbox_device_auth, body, true, context).await?;
    let body = auth::read_response(context, resp).await?;
    if !(200..300).contains(&body.status) {
        return Err(auth::xsts_error(context, body));
    }
    let parsed: DeviceTokenResponse = serde_json::from_str(&body.text).map_err(|e| AuthError::malformed(context, e))?;
    store.token = Some(parsed.token.clone());
    store.token_not_after = parse_iso8601_unix(&parsed.not_after);
    save_store(paths, store);
    Ok(parsed.token)
}

// ---------------------------------------------------------------------------------------------------------------
// Paste parsing

/// What a validated paste yields. `Declined` means the pasted URL is genuinely this session's redirect and
/// Microsoft put an error on it, so the sign-in ends as declined rather than waiting forever.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LoginPaste {
    Code(String),
    Declined { error: String, description: Option<String> },
}

fn looks_like_code(text: &str) -> bool {
    // Live authorization codes are long opaque tokens (`M.C…`-shaped, with any of `-_.~+/$$!` and friends);
    // requiring length and printable-ASCII-no-spaces keeps random prose ("hello", "it didn't work") from
    // being treated as a code. Anything narrower corrupts real codes — captured first-party tokens contain
    // `/`, `+` and `$$`.
    text.len() >= 16 && text.chars().all(|c| c.is_ascii_graphic())
}

/// Percent-decodes every valid `%XX` sequence, leaving anything else (including a stray `%`) untouched.
/// What the user copies out of the browser's address bar or off the final page is frequently the
/// percent-*encoded* form of the code (`%2B`, `%2F`, `%24`); pasting it verbatim would double-encode in
/// the token request's form body and corrupt the redemption. Already-decoded pastes pass through unchanged.
fn percent_decode(text: &str) -> String {
    if !text.contains('%') {
        return text.to_string();
    }
    fn hex(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 3 <= bytes.len() && let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
            out.push(hi << 4 | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    match String::from_utf8(out) {
        Ok(decoded) => decoded,
        // Decoding produced non-UTF-8: the paste is not a code either way, so keep the original text and
        // let the shape check reject it rather than corrupting a hypothetically valid paste.
        Err(_) => text.to_string(),
    }
}

/// Leniently parses what the user pasted after finishing browser sign-in: the full redirect URL (the code is
/// its query parameter), the bare query string, or just the code. A pasted URL carrying a `state` that isn't
/// this session's almost certainly came from an older attempt, so it is rejected instead of redeeming the
/// wrong code; a bare code can't be checked and is trusted.
pub(crate) fn parse_login_paste(input: &str, expected_state: &str) -> Result<LoginPaste, String> {
    let text = input.trim();
    if text.is_empty() {
        return Err("nothing was pasted".into());
    }
    // Whole URL, the query string starting at '?', or a bare query string (`code=…&state=…`) pasted without
    // its address. Anything else shaped like a URL fails both.
    let query = if let Some((_, query)) = text.split_once('?') {
        if text.starts_with("http://") || text.starts_with("https://") || !text.contains(' ') {
            Some(query)
        } else {
            None
        }
    } else if !text.contains(' ') && (text.starts_with("code=") || text.starts_with("error=") || text.contains("&code=") || text.contains("&error=")) {
        Some(text)
    } else {
        None
    };
    if let Some(query) = query {
        let params: std::collections::HashMap<String, String> = reqwest::Url::parse("http://paste.invalid/")
            .and_then(|base| base.join(&format!("?{query}")))
            .map(|url| url.query_pairs().into_owned().collect())
            .unwrap_or_default();
        if params.is_empty() {
            return Err("no sign-in code found in the pasted text; copy the full address of the final browser page".into());
        }
        let error = params.get("error").cloned();
        let code = params.get("code").cloned();
        match (params.get("state"), error, code) {
            (Some(state), _, _) if state != expected_state => {
                Err("the pasted address belongs to a different sign-in attempt; paste the address from the browser window this sign-in opened".into())
            }
            (_, Some(error), _) => Ok(LoginPaste::Declined { error, description: params.get("error_description").cloned() }),
            (_, None, Some(code)) if !code.is_empty() => Ok(LoginPaste::Code(code)),
            _ => Err("no sign-in code found in the pasted address; copy the full address of the final browser page".into()),
        }
    } else if text.contains("://") {
        // URL-shaped but carried no usable parameters: the user copied the wrong page's address. Never
        // treat it as a bare code — URL bodies are printable ASCII too.
        Err("no sign-in code found in the pasted address; copy the full address of the final browser page (it starts with https://login.live.com/oauth20_desktop.srf)".into())
    } else if looks_like_code(text) {
        Ok(LoginPaste::Code(percent_decode(text)))
    } else {
        Err("no sign-in code found in the pasted text; copy the full address of the final browser page (it starts with https://login.live.com/oauth20_desktop.srf)".into())
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The chain

/// POST oauth20_token.srf (form-encoded). Authorization codes are single-use, so — like the v2 redemption —
/// a 5xx is reported rather than retried into invalid_grant.
async fn live_token(http: &reqwest::Client, endpoints: &AuthEndpoints, form: &[(&str, &str)], context: &'static str) -> Result<MsToken, AuthError> {
    let resp = http.post(&endpoints.live_token).form(form).send().await.map_err(|e| AuthError::network(context, e))?;
    auth::ms_token_from_response(context, resp).await
}

/// sisu/authorize → xsts/authorize (device-bound) → the shared Minecraft tail. Shared by interactive sign-in
/// and refresh; `session_id` is only present on the interactive pass.
async fn minecraft_session(
    http: &reqwest::Client,
    endpoints: &AuthEndpoints,
    paths: &Paths,
    ms_access_token: &str,
    session_id: Option<&str>,
) -> Result<MinecraftSession, AuthError> {
    let (key, mut store) = device_key(paths)?;
    let mut clock = ServerClock::new();
    let device = device_token(http, endpoints, &key, &mut store, &mut clock, paths).await?;

    let context = "Xbox sign-in";
    let body = json!({
        "AccessToken": format!("t={ms_access_token}"),
        "AppId": FIRST_PARTY_CLIENT_ID,
        "DeviceToken": device,
        "ProofKey": key.proof_key(),
        "Sandbox": "RETAIL",
        "SessionId": session_id,
        "SiteName": "user.auth.xboxlive.com",
        "RelyingParty": "http://xboxlive.com",
        "UseModernGamertag": true,
    });
    // Deliberately no x-xbl-contract-version on sisu/authorize (see send_signed).
    let resp = send_signed(http, &key.signing, &mut clock, &endpoints.xbox_sisu_authorize, body, false, context).await?;
    let body = auth::read_response(context, resp).await?;
    if !(200..300).contains(&body.status) {
        return Err(auth::xsts_error(context, body));
    }
    let sisu: SisuAuthorizeResponse = serde_json::from_str(&body.text).map_err(|e| AuthError::malformed(context, e))?;

    let context = "Xbox authorization";
    let body = json!({
        "RelyingParty": "rp://api.minecraftservices.com/",
        "TokenType": "JWT",
        "Properties": {
            "SandboxId": "RETAIL",
            "UserTokens": [sisu.user_token.token],
            "DeviceToken": device,
            "TitleToken": sisu.title_token.token,
        },
    });
    let resp = send_signed(http, &key.signing, &mut clock, &endpoints.xsts_auth, body, true, context).await?;
    let body = auth::read_response(context, resp).await?;
    if !(200..300).contains(&body.status) {
        return Err(auth::xsts_error(context, body));
    }
    let xsts: auth::XboxToken = serde_json::from_str(&body.text).map_err(|e| AuthError::malformed(context, e))?;
    let uhs = xsts.uhs().ok_or_else(|| AuthError::simple(AuthErrorKind::Malformed, context, "the response had no user hash"))?;
    let xtoken = format!("XBL3.0 x={uhs};{}", xsts.token);
    auth::minecraft_session_from_xtoken(http, endpoints, &xtoken).await
}

/// The interactive first-party sign-in, up to the point where the user must paste the redirect back:
/// device auth → sisu authenticate → browser → paste wait → code redemption → sisu authorize → xsts →
/// Minecraft. `on_prompt` receives the URL to display once it is known; `paste_ready` fires when the flow
/// knows the state it will validate pastes against; the paste itself arrives on `paste_rx`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn sign_in(
    http: &reqwest::Client,
    endpoints: &AuthEndpoints,
    paths: &Paths,
    on_prompt: impl FnOnce(&LoginPrompt) + Send,
    paste_ready: impl FnOnce(&str) + Send,
    paste_rx: mpsc::UnboundedReceiver<LoginPaste>,
    cancel: SignInCancel,
    open_browser: BrowserOpener,
) -> Result<Account, AuthError> {
    let (key, mut store) = device_key(paths)?;
    let mut clock = ServerClock::new();
    let device = auth::cancelable(device_token(http, endpoints, &key, &mut store, &mut clock, paths), &cancel).await??;

    let state = auth::random_urlsafe(24)?;
    let (verifier, challenge) = auth::pkce_pair()?;
    let context = "Xbox sign-in";
    let body = json!({
        "AppId": FIRST_PARTY_CLIENT_ID,
        "DeviceToken": device.clone(),
        "Offers": [FIRST_PARTY_SCOPE],
        "Query": {
            "code_challenge": challenge,
            "code_challenge_method": "S256",
            "state": state,
            "prompt": "select_account",
        },
        "RedirectUri": FIRST_PARTY_REDIRECT,
        "Sandbox": "RETAIL",
        "TokenType": "code",
        "TitleId": "1794566092",
    });
    let resp = auth::cancelable(send_signed(http, &key.signing, &mut clock, &endpoints.xbox_sisu_authenticate, body, true, context), &cancel).await??;
    let session_id = resp
        .headers()
        .get("X-SessionId")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let body = auth::read_response(context, resp).await?;
    if !(200..300).contains(&body.status) {
        return Err(auth::xsts_error(context, body));
    }
    let value: serde_json::Value = serde_json::from_str(&body.text).map_err(|e| AuthError::malformed(context, e))?;
    let redirect = value
        .get("MsaOAuthRedirect")
        .or_else(|| value.get("MsaOauthRedirect"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| AuthError::simple(AuthErrorKind::Malformed, context, "the response had no sign-in redirect"))?
        .to_string();
    let Some(session_id) = session_id else {
        return Err(AuthError::simple(AuthErrorKind::Malformed, context, "the response had no session id"));
    };

    // From here the flow waits on the user: the paste slot must know the state before the prompt goes out,
    // so a paste can never arrive at a core that can't validate it yet.
    paste_ready(&state);
    on_prompt(&LoginPrompt::Url { url: redirect.clone() });
    // Opening the browser is a convenience — the URL is displayed and copyable either way, so a failed
    // open must not kill the sign-in (unlike the loopback flow, where there is nothing to copy).
    let _ = open_browser(&redirect);

    let paste = auth::cancelable(tokio::time::timeout(PASTE_TIMEOUT, wait_for_paste(paste_rx)), &cancel).await?;
    let outcome = match paste {
        Ok(outcome) => outcome,
        Err(_) => return Err(AuthError::simple(AuthErrorKind::SignInExpired, "Microsoft sign-in", "the sign-in timed out waiting for the pasted address")),
    };
    let code = match outcome {
        LoginPaste::Code(code) => code,
        LoginPaste::Declined { error, description } => {
            return Err(AuthError::simple(AuthErrorKind::SignInDeclined, "Microsoft sign-in", format!("the browser sign-in was declined or interrupted: {error}")).with_detail(description));
        }
    };

    let context = "Microsoft sign-in";
    let token = auth::cancelable(
        live_token(
            http,
            endpoints,
            &[
                ("client_id", FIRST_PARTY_CLIENT_ID),
                ("code", &code),
                ("code_verifier", &verifier),
                ("grant_type", "authorization_code"),
                ("redirect_uri", FIRST_PARTY_REDIRECT),
                ("scope", FIRST_PARTY_SCOPE),
            ],
            context,
        ),
        &cancel,
    )
    .await?;
    let token = token?;
    let session = auth::cancelable(minecraft_session(http, endpoints, paths, &token.access_token, Some(&session_id)), &cancel).await??;
    Ok(auth::account_from_parts(FIRST_PARTY_CLIENT_ID, token.refresh_token, session))
}

async fn wait_for_paste(mut paste_rx: mpsc::UnboundedReceiver<LoginPaste>) -> LoginPaste {
    match paste_rx.recv().await {
        Some(paste) => paste,
        // The only sender lives in the sign-in slot and outlives this wait; a close means cancellation
        // machinery tore down, which reads as a declined wait rather than a hang.
        None => LoginPaste::Declined { error: "cancelled".into(), description: None },
    }
}

/// OAuth tokens from the first-party refresh grant. Split from the Minecraft chain so `prepare_auth` can
/// persist the rotated refresh token before any later step can lose it (same invariant as the v2 chain).
pub(crate) struct FirstPartyGrant {
    pub ms: MsToken,
}

pub(crate) async fn refresh_grant(http: &reqwest::Client, endpoints: &AuthEndpoints, refresh_token: &str) -> Result<FirstPartyGrant, AuthError> {
    let ms = live_token(
        http,
        endpoints,
        &[
            ("client_id", FIRST_PARTY_CLIENT_ID),
            ("refresh_token", refresh_token),
            ("grant_type", "refresh_token"),
            ("redirect_uri", FIRST_PARTY_REDIRECT),
            ("scope", FIRST_PARTY_SCOPE),
        ],
        "Microsoft token refresh",
    )
    .await?;
    Ok(FirstPartyGrant { ms })
}

/// The refresh half of the chain after the grant: device token → sisu/authorize without a session → xsts →
/// Minecraft tail. Public within the crate for `Core::prepare_auth`.
pub(crate) async fn refresh_minecraft_session(http: &reqwest::Client, endpoints: &AuthEndpoints, paths: &Paths, ms_access_token: &str) -> Result<MinecraftSession, AuthError> {
    minecraft_session(http, endpoints, paths, ms_access_token, None).await
}

pub(crate) type PasteTx = mpsc::UnboundedSender<LoginPaste>;
pub(crate) type PasteRx = mpsc::UnboundedReceiver<LoginPaste>;

pub(crate) fn paste_channel() -> (PasteTx, PasteRx) {
    mpsc::unbounded_channel()
}

/// Directory helper for tests.
#[cfg(test)]
pub(crate) fn device_file_path(root: &std::path::Path) -> std::path::PathBuf {
    root.join(DEVICE_FILE)
}

// ---------------------------------------------------------------------------------------------------------------
// Tests

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{MockServer, Response};
    use p256::ecdsa::signature::Verifier;
    use std::sync::Arc;

    fn temp_paths(prefix: &str) -> (std::path::PathBuf, Paths) {
        let root = std::env::temp_dir().join(format!("ferro-{prefix}-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).unwrap();
        (root.clone(), Paths { root })
    }

    // A fixed P-256 key (test-only bytes) and the vector produced once from it, then frozen. The structural
    // assertions below do not trust sign_request: they reconstruct the signed bytes and verify the ECDSA
    // signature against the public key, so a format regression fails even though signing stays self-consistent.
    const KAT_KEY_HEX: &str = "0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20";

    fn kat_key() -> SigningKey {
        let bytes: Vec<u8> = (0..KAT_KEY_HEX.len()).step_by(2).map(|i| u8::from_str_radix(&KAT_KEY_HEX[i..i + 2], 16).unwrap()).collect();
        SigningKey::from_slice(&bytes).expect("test key")
    }

    #[test]
    fn windows_time_is_filetime() {
        assert_eq!(windows_time(0), 11_644_473_600 * 10_000_000);
        assert_eq!(windows_time(1_600_000_000), (1_600_000_000 + 11_644_473_600) * 10_000_000);
    }

    /// The wire layout, byte by byte: u32be(1) NUL u64be(ticks) NUL "POST" NUL path NUL auth NUL body NUL,
    /// and the header is standard base64 of i32be(1) ‖ u64be(ticks) ‖ the 64-byte r‖s signature.
    #[test]
    fn signature_buffer_layout_is_exact() {
        let buffer = signature_buffer(0x0102030405060708, "/authorize", "", b"{}");
        let mut expected = Vec::new();
        expected.extend_from_slice(&1_u32.to_be_bytes());
        expected.push(0);
        expected.extend_from_slice(&0x0102030405060708_u64.to_be_bytes());
        expected.push(0);
        expected.extend_from_slice(b"POST");
        expected.push(0);
        expected.extend_from_slice(b"/authorize");
        expected.push(0);
        // empty authorization: just its terminator
        expected.push(0);
        expected.extend_from_slice(b"{}");
        expected.push(0);
        assert_eq!(buffer, expected);
    }

    #[test]
    fn signed_header_frames_version_timestamp_and_verifiable_es256() {
        let key = kat_key();
        let ticks = windows_time(1_700_000_000);
        let header = sign_request(&key, ticks, "/authorize", "", b"{\"a\":1}");
        let raw = base64::engine::Engine::decode(&base64::engine::general_purpose::STANDARD, &header).expect("standard base64");
        assert_eq!(raw.len(), 12 + 64, "version ‖ timestamp ‖ r‖s");
        assert_eq!(&raw[..4], &1_i32.to_be_bytes());
        assert_eq!(&raw[4..12], &ticks.to_be_bytes());

        // Verify the signature against the independently reconstructed buffer — SHA-256 inside ECDSA (ES256).
        let signature = Signature::from_slice(&raw[12..]).expect("64-byte signature");
        let buffer = signature_buffer(ticks, "/authorize", "", b"{\"a\":1}");
        key.verifying_key().verify(&buffer, &signature).expect("the signature verifies over the exact buffer");
        // And over nothing else: a different path must fail.
        let other = signature_buffer(ticks, "/authenticate", "", b"{\"a\":1}");
        assert!(key.verifying_key().verify(&other, &signature).is_err());
    }

    #[test]
    fn iso8601_timestamps_parse() {
        // 2024-01-15T10:30:45Z == 1705314645
        assert_eq!(parse_iso8601_unix("2024-01-15T10:30:45Z"), Some(1705314645));
        assert_eq!(parse_iso8601_unix("2024-01-15T10:30:45.1234567Z"), Some(1705314645));
        assert_eq!(parse_iso8601_unix("2024-01-15T12:30:45+02:00"), Some(1705314645));
        assert_eq!(parse_iso8601_unix("2024-01-15T08:30:45-02:00"), Some(1705314645));
        assert_eq!(parse_iso8601_unix("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso8601_unix("garbage"), None);
        assert_eq!(parse_iso8601_unix("2024-13-15T10:30:45Z"), None, "month 13 is not a date");
        assert_eq!(parse_iso8601_unix("2024-01-15 10:30:45Z"), Some(1705314645), "a space separator is tolerated");
    }

    #[test]
    fn paste_parsing_is_lenient_but_state_checked() {
        let state = "session-state";
        let url = format!("https://login.live.com/oauth20_desktop.srf?code=M.C123_ABC-456~def&state={state}");
        assert_eq!(parse_login_paste(&url, state).unwrap(), LoginPaste::Code("M.C123_ABC-456~def".into()));
        // Whitespace around the paste and a bare code both work.
        assert_eq!(parse_login_paste(&format!("  {url}  "), state).unwrap(), LoginPaste::Code("M.C123_ABC-456~def".into()));
        assert_eq!(parse_login_paste("M.C123_ABC-456~def", state).unwrap(), LoginPaste::Code("M.C123_ABC-456~def".into()));
        // Query-only pastes, with or without the leading '?'.
        assert_eq!(parse_login_paste(&format!("?code=M.C123_ABC-456~def&state={state}"), state).unwrap(), LoginPaste::Code("M.C123_ABC-456~def".into()));
        assert_eq!(parse_login_paste(&format!("code=M.C123_ABC-456~def&state={state}"), state).unwrap(), LoginPaste::Code("M.C123_ABC-456~def".into()));
        // A foreign state almost certainly means an older browser tab: refuse rather than redeem the wrong code.
        let foreign = format!("https://login.live.com/oauth20_desktop.srf?code=M.C123_ABC-456~def&state=other");
        let err = parse_login_paste(&foreign, state).unwrap_err();
        assert!(err.contains("different sign-in attempt"), "{err}");
        // A declined sign-in on the right redirect ends the wait instead of hanging.
        let declined = format!("https://login.live.com/oauth20_desktop.srf?error=access_denied&error_description=nope&state={state}");
        match parse_login_paste(&declined, state).unwrap() {
            LoginPaste::Declined { error, .. } => assert_eq!(error, "access_denied"),
            other => panic!("expected declined, got {other:?}"),
        }
        // Prose and empty pastes are not codes.
        assert!(parse_login_paste("", state).is_err());
        assert!(parse_login_paste("hello", state).is_err());
        assert!(parse_login_paste("it didn't work for me", state).is_err());
        assert!(parse_login_paste("https://login.live.com/oauth20_desktop.srf", state).is_err(), "no parameters at all");
    }

    #[test]
    fn bare_code_pastes_survive_real_token_shapes() {
        let state = "session-state";
        // Real first-party codes carry `/`, `+` and `$$` — a charset narrower than printable ASCII
        // rejects decoded real codes outright.
        let realistic = "M.C123_ABC-456~def/ghi+jkl$$mno!pqr";
        assert_eq!(parse_login_paste(realistic, state).unwrap(), LoginPaste::Code(realistic.into()));
        // What the browser's address bar hands over is frequently the percent-encoded form; pasting it
        // verbatim would double-encode in the token request's form body and corrupt the redemption.
        let encoded = "M.C123_ABC-456~def%2Fghi%2Bjkl%24%24mno%21pqr";
        assert_eq!(parse_login_paste(encoded, state).unwrap(), LoginPaste::Code(realistic.into()));
        // Invalid sequences and stray `%` stay literal rather than corrupting the paste.
        let stray = "M.C123_ABC-456~def%zz/ghi%";
        assert_eq!(parse_login_paste(stray, state).unwrap(), LoginPaste::Code(stray.into()));
    }

    struct ChainFixture {
        device_id: std::sync::Mutex<Option<String>>,
        session: &'static str,
        redirect: &'static str,
    }

    /// The mock Xbox/Minecraft services for the happy path. Responses are static; assertions happen on the
    /// recorded requests afterwards.
    fn chain_response(fixture: &ChainFixture, req: &crate::testutil::Request) -> Response {
        match req.path.as_str() {
            "/device/authenticate" => {
                let id = req.json()["Properties"]["Id"].as_str().unwrap_or_default().to_string();
                *fixture.device_id.lock().unwrap() = Some(id);
                Response::json(200, r#"{"Token":"device-token","NotAfter":"2999-01-01T00:00:00Z"}"#)
            }
            "/sisu/authenticate" => {
                // Like the real service, the redirect URL carries this sign-in's state: validating the pasted
                // address against it is what keeps stale browser tabs from redeeming the wrong code.
                let state = req.json()["Query"]["state"].as_str().unwrap_or_default().to_string();
                let redirect = format!("{}?state={}", fixture.redirect, state);
                let mut response = Response::json(200, &format!(r#"{{"MsaOAuthRedirect":"{redirect}"}}"#));
                response.headers.push(("X-SessionId".into(), fixture.session.into()));
                response
            }
            "/sisu/authorize" => Response::json(200, r#"{"UserToken":{"Token":"user-token"},"TitleToken":{"Token":"title-token"}}"#),
            "/xsts" => Response::json(200, r#"{"Token":"xsts-token","DisplayClaims":{"xui":[{"uhs":"uhs-1"}]}}"#),
            "/live/token" => Response::json(200, r#"{"access_token":"ms-access","refresh_token":"ms-refresh"}"#),
            "/launcher/login" => Response::json(200, r#"{"access_token":"mc-access","expires_in":3600}"#),
            path if path.starts_with("/entitlements/license") => Response::json(200, r#"{"items":[{"name":"product_minecraft"}]}"#),
            "/minecraft/profile" => Response::json(200, r#"{"id":"0123456789abcdef0123456789abcdef","name":"PlayerOne"}"#),
            _ => Response::text(404, "not found"),
        }
    }

    /// Verifies one signed request end-to-end: header framing, a timestamp near now, and the ECDSA signature
    /// over the reconstructed buffer checked against the JWK coordinates the request itself carries.
    fn verify_signed_request(req: &crate::testutil::Request, proof_key: &serde_json::Value) {
        use base64::Engine;
        let header = req.header("signature").expect("Signature header");
        let raw = base64::engine::general_purpose::STANDARD.decode(header).expect("standard base64 signature header");
        assert_eq!(raw.len(), 76, "i32be version ‖ u64be ticks ‖ 64-byte r‖s");
        assert_eq!(&raw[..4], &1_i32.to_be_bytes());
        let ticks = u64::from_be_bytes(raw[4..12].try_into().unwrap());
        let now_ticks = windows_time(auth::now());
        let drift = now_ticks.abs_diff(ticks);
        assert!(drift < 120 * WINDOWS_TICKS_PER_SECOND, "the signature timestamp is threaded close to now");

        let decode = |s: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s).expect("base64url coordinate");
        let x = decode(proof_key["x"].as_str().expect("x coordinate"));
        let y = decode(proof_key["y"].as_str().expect("y coordinate"));
        let mut sec1 = vec![0x04_u8];
        sec1.extend_from_slice(&x);
        sec1.extend_from_slice(&y);
        let verifying = p256::ecdsa::VerifyingKey::from_sec1_bytes(&sec1).expect("JWK is a valid P-256 point");

        let signature = Signature::from_slice(&raw[12..]).expect("r‖s");
        let buffer = signature_buffer(ticks, &req.path, "", req.body.as_bytes());
        verifying.verify(&buffer, &signature).expect("the Signature header signs the exact request bytes");
    }

    async fn run_sign_in(server: &MockServer, paths: &Paths, redirect: &str) -> Result<Account, AuthError> {
        let endpoints = AuthEndpoints::loopback(server.base());
        let (tx, rx) = paste_channel();
        let (state_tx, mut state_rx) = mpsc::unbounded_channel::<String>();
        let opener: BrowserOpener = Arc::new(|_| Ok(()));
        let (_cancel_tx, cancel) = tokio::sync::watch::channel(false);
        let client = reqwest::Client::new();
        let sign = sign_in(
            &client,
            &endpoints,
            paths,
            move |prompt| {
                let LoginPrompt::Url { url } = prompt else { panic!("first-party sign-in prompts with the URL") };
                assert!(url.starts_with(redirect), "the dialog shows exactly what sisu returned: {url}");
                assert!(url.contains("state="), "the redirect carries the sign-in state");
            },
            move |state| {
                state_tx.send(state.to_string()).unwrap();
            },
            rx,
            cancel,
            opener,
        );
        tokio::pin!(sign);
        // Wait until the flow is parked on the paste, then deliver the final redirect for its own state —
        // the desktop page the browser lands on, carrying the echoed state and the authorization code. The
        // sign-in future must be polled for paste_ready to fire at all, so the wait races it.
        let state = tokio::select! {
            received = state_rx.recv() => received.expect("paste state"),
            result = &mut sign => panic!("sign-in finished before any paste was delivered: {result:?}"),
        };
        let pasted = format!("https://login.live.com/oauth20_desktop.srf?code=pasted-auth-code&state={state}");
        tx.send(parse_login_paste(&pasted, &state).expect("valid paste")).unwrap();
        sign.await
    }

    #[tokio::test]
    async fn full_chain_signs_every_step_and_produces_a_first_party_account() {
        let redirect = "https://login.live.com/oauth20_authorize.srf?code=placeholder&state=placeholder";
        let fixture = Arc::new(ChainFixture { device_id: std::sync::Mutex::new(None), session: "session-uuid-1", redirect });
        let handler = {
            let fixture = fixture.clone();
            move |req: &crate::testutil::Request| chain_response(&fixture, req)
        };
        let server = MockServer::start(handler).await;
        let (root, paths) = temp_paths("fp-chain");

        let account = run_sign_in(&server, &paths, redirect).await.expect("the chain completes");
        assert_eq!(account.name, "PlayerOne");
        let ms = account.microsoft().expect("microsoft account");
        assert_eq!(ms.client_id.as_deref(), Some(FIRST_PARTY_CLIENT_ID));
        assert_eq!(ms.refresh_token, "ms-refresh");
        assert_eq!(ms.access_token, "mc-access");

        let requests = server.requests();
        let find = |path: &str| requests.iter().find(|r| r.path == path).unwrap_or_else(|| panic!("{path} request"));

        // device/authenticate: contract version present, the id is a braced uppercase UUID, the proof key signs.
        let device = find("/device/authenticate");
        assert_eq!(device.header("x-xbl-contract-version"), Some("1"));
        assert_eq!(device.header("content-type"), Some("application/json; charset=utf-8"));
        let device_body = device.json();
        let id = device_body["Properties"]["Id"].as_str().unwrap().to_string();
        assert!(id.starts_with('{') && id.ends_with('}'), "braced device id: {id}");
        assert!(uuid::Uuid::parse_str(id.trim_matches(|c| c == '{' || c == '}')).is_ok(), "uuid inside the braces");
        assert_eq!(id, id.to_uppercase(), "uppercase");
        assert_eq!(device.json()["Properties"]["AuthMethod"], "ProofOfPossession");
        assert_eq!(device.json()["RelyingParty"], "http://auth.xboxlive.com");
        assert_eq!(device.json()["Properties"]["ProofKey"]["kty"], "EC");
        assert_eq!(device.json()["Properties"]["ProofKey"]["crv"], "P-256");
        verify_signed_request(device, &device.json()["Properties"]["ProofKey"]);

        // sisu/authenticate: signed, contract version present, carries the PKCE challenge and the scope offer.
        let auth = find("/sisu/authenticate");
        assert_eq!(auth.header("x-xbl-contract-version"), Some("1"));
        assert_eq!(auth.json()["AppId"], FIRST_PARTY_CLIENT_ID);
        assert_eq!(auth.json()["Offers"][0], FIRST_PARTY_SCOPE);
        assert_eq!(auth.json()["RedirectUri"], FIRST_PARTY_REDIRECT);
        assert_eq!(auth.json()["TokenType"], "code");
        assert_eq!(auth.json()["Query"]["code_challenge_method"], "S256");
        verify_signed_request(auth, &device.json()["Properties"]["ProofKey"]);

        // sisu/authorize: signed, the contract-version header is ABSENT — the oddity the official launcher has.
        let authorize = find("/sisu/authorize");
        assert!(authorize.header("x-xbl-contract-version").is_none(), "sisu/authorize must not carry x-xbl-contract-version");
        assert_eq!(authorize.json()["AccessToken"], "t=ms-access");
        assert_eq!(authorize.json()["SessionId"], "session-uuid-1", "the interactive pass carries the session id");
        assert_eq!(authorize.json()["DeviceToken"], "device-token");
        verify_signed_request(authorize, &device.json()["Properties"]["ProofKey"]);

        // xsts/authorize: device-bound (device+title tokens), contract version present, Minecraft relying party.
        let xsts = find("/xsts");
        assert_eq!(xsts.header("x-xbl-contract-version"), Some("1"));
        assert_eq!(xsts.json()["RelyingParty"], "rp://api.minecraftservices.com/");
        assert_eq!(xsts.json()["Properties"]["UserTokens"][0], "user-token");
        assert_eq!(xsts.json()["Properties"]["DeviceToken"], "device-token");
        assert_eq!(xsts.json()["Properties"]["TitleToken"], "title-token");
        verify_signed_request(xsts, &device.json()["Properties"]["ProofKey"]);

        // The legacy token endpoint: code redemption with the first-party id and the desktop redirect.
        let live = find("/live/token");
        let form = live.form();
        assert_eq!(form.get("client_id").map(String::as_str), Some(FIRST_PARTY_CLIENT_ID));
        assert_eq!(form.get("code").map(String::as_str), Some("pasted-auth-code"));
        assert_eq!(form.get("redirect_uri").map(String::as_str), Some(FIRST_PARTY_REDIRECT));
        assert_eq!(form.get("scope").map(String::as_str), Some(FIRST_PARTY_SCOPE));
        assert_eq!(form.get("grant_type").map(String::as_str), Some("authorization_code"));
        assert!(form.get("code_verifier").is_some_and(|v| !v.is_empty()), "PKCE verifier");

        // The Minecraft tail is the shared one.
        let login = find("/launcher/login");
        assert_eq!(login.json()["xtoken"], "XBL3.0 x=uhs-1;xsts-token");

        // The device key was persisted encrypted: the file exists and is not plaintext JSON.
        let blob = std::fs::read(device_file_path(&paths.root)).expect("xbox-device.dat written");
        assert!(!blob.starts_with(b"{"), "the store is protected at rest, not plaintext JSON");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn a_cached_device_token_is_reused_until_not_after() {
        let redirect = "https://login.live.com/oauth20_authorize.srf?x=1";
        let fixture = Arc::new(ChainFixture { device_id: std::sync::Mutex::new(None), session: "session-uuid-2", redirect });
        let handler = {
            let fixture = fixture.clone();
            move |req: &crate::testutil::Request| chain_response(&fixture, req)
        };
        let server = MockServer::start(handler).await;
        let (root, paths) = temp_paths("fp-cache");

        run_sign_in(&server, &paths, redirect).await.expect("first sign-in");
        run_sign_in(&server, &paths, redirect).await.expect("second sign-in");
        let device_auths = server.requests().iter().filter(|r| r.path == "/device/authenticate").count();
        assert_eq!(device_auths, 1, "the cached token authenticates the second chain without re-registering");
        assert_eq!(server.requests().iter().filter(|r| r.path == "/sisu/authenticate").count(), 2);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn refresh_uses_null_session_and_the_same_device_binding() {
        let fixture = Arc::new(ChainFixture { device_id: std::sync::Mutex::new(None), session: "unused", redirect: "unused" });
        let handler = {
            let fixture = fixture.clone();
            move |req: &crate::testutil::Request| chain_response(&fixture, req)
        };
        let server = MockServer::start(handler).await;
        let (root, paths) = temp_paths("fp-refresh");
        let endpoints = AuthEndpoints::loopback(server.base());

        let grant = refresh_grant(&reqwest::Client::new(), &endpoints, "refresh-in").await.expect("grant");
        assert_eq!(grant.ms.access_token, "ms-access");
        let session = refresh_minecraft_session(&reqwest::Client::new(), &endpoints, &paths, &grant.ms.access_token).await.expect("session");
        assert_eq!(session.name, "PlayerOne");

        let requests = server.requests();
        let live = requests.iter().find(|r| r.path == "/live/token").expect("live token request");
        let form = live.form();
        assert_eq!(form.get("grant_type").map(String::as_str), Some("refresh_token"));
        assert_eq!(form.get("refresh_token").map(String::as_str), Some("refresh-in"));
        assert_eq!(form.get("client_id").map(String::as_str), Some(FIRST_PARTY_CLIENT_ID));

        let authorize = requests.iter().find(|r| r.path == "/sisu/authorize").expect("sisu authorize");
        assert!(authorize.json()["SessionId"].is_null(), "refresh re-runs sisu with a null session id");
        assert!(authorize.header("x-xbl-contract-version").is_none());
        assert!(!requests.iter().any(|r| r.path == "/sisu/authenticate"), "refresh never re-runs the interactive step");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn xerr_in_sisu_maps_to_the_xbox_error_text() {
        let server = MockServer::start(|req| {
            if req.path == "/sisu/authorize" {
                Response::json(401, r#"{"XErr":2148916233,"Message":"no xbox profile","Redirect":"https://xbox.example.test/help"}"#)
            } else if req.path == "/device/authenticate" {
                Response::json(200, r#"{"Token":"device-token","NotAfter":"2999-01-01T00:00:00Z"}"#)
            } else {
                Response::text(500, "unexpected")
            }
        })
        .await;
        let (root, paths) = temp_paths("fp-xerr");
        let endpoints = AuthEndpoints::loopback(server.base());
        let err = refresh_minecraft_session(&reqwest::Client::new(), &endpoints, &paths, "ms-access").await.expect_err("XErr fails the chain");
        assert_eq!(err.kind(), AuthErrorKind::Xsts);
        assert!(err.to_string().contains("doesn't have an Xbox profile"), "{err}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn invalid_grant_on_the_legacy_endpoint_is_typed() {
        let server = MockServer::start(|_| Response::json(400, r#"{"error":"invalid_grant","error_description":"revoked"}"#)).await;
        let endpoints = AuthEndpoints::loopback(server.base());
        let result = refresh_grant(&reqwest::Client::new(), &endpoints, "dead-refresh").await;
        assert!(result.is_err(), "invalid grant fails");
        let err = match result {
            Err(err) => err,
            Ok(_) => unreachable!(),
        };
        assert_eq!(err.kind(), AuthErrorKind::InvalidGrant);
    }

    /// NOT a unit test — a live probe against the real Microsoft endpoints, run manually with:
    ///   FERRO_LIVE_AUTH_PROBE=1 cargo test -p ferro-core live_first_party_probe -- --ignored --nocapture
    /// Steps 1-2 of the first-party chain (device authenticate, sisu authenticate) need no user account,
    /// so they can validate the signature scheme against production before any human signs in. A 401/403
    /// with a signature complaint means the wire layout is wrong; success proves device key generation,
    /// signing, server-clock threading and the sisu request shape end to end.
    #[tokio::test]
    #[ignore]
    async fn live_first_party_probe() {
        if std::env::var("FERRO_LIVE_AUTH_PROBE").ok().as_deref() != Some("1") {
            return;
        }
        let http = reqwest::Client::new();
        let endpoints = AuthEndpoints::default();
        let (root, paths) = temp_paths("live-probe");
        let (key, mut store) = device_key(&paths).expect("device key");
        let mut clock = ServerClock::new();

        let device = match device_token(&http, &endpoints, &key, &mut store, &mut clock, &paths).await {
            Ok(token) => {
                eprintln!("[probe] device/authenticate: OK (token len {})", token.len());
                token
            }
            Err(err) => panic!("[probe] device/authenticate FAILED: {err}"),
        };

        let state = auth::random_urlsafe(24).expect("state");
        let (_verifier, challenge) = auth::pkce_pair().expect("pkce");
        let body = json!({
            "AppId": FIRST_PARTY_CLIENT_ID,
            "DeviceToken": device,
            "Offers": [FIRST_PARTY_SCOPE],
            "Query": {
                "code_challenge": challenge,
                "code_challenge_method": "S256",
                "state": state,
                "prompt": "select_account",
            },
            "RedirectUri": FIRST_PARTY_REDIRECT,
            "Sandbox": "RETAIL",
            "TokenType": "code",
            "TitleId": "1794566092",
        });
        match send_signed(&http, &key.signing, &mut clock, &endpoints.xbox_sisu_authenticate, body, true, "probe sisu").await {
            Ok(resp) => {
                let session = resp.headers().get("X-SessionId").and_then(|v| v.to_str().ok().map(str::to_string));
                let status = resp.status().as_u16();
                let text = resp.text().await.unwrap_or_default();
                eprintln!("[probe] sisu/authenticate: HTTP {status}, session id present: {}", session.is_some());
                assert!((200..300).contains(&status), "sisu/authenticate HTTP {status}: {text}");
                assert!(session.is_some(), "no X-SessionId header: {text}");
                let value: serde_json::Value = serde_json::from_str(&text).expect("sisu json");
                let redirect = value
                    .get("MsaOAuthRedirect")
                    .or_else(|| value.get("MsaOauthRedirect"))
                    .and_then(|v| v.as_str())
                    .expect("no MsaOAuthRedirect in sisu response")
                    .to_string();
                eprintln!("[probe] MsaOAuthRedirect: {redirect}");
                assert!(redirect.contains("login.live.com"), "unexpected redirect host: {redirect}");

                // The redirect must be a real, loadable sign-in page (a 4xx here means the flow dies in the browser).
                let page = http.get(&redirect).send().await.expect("redirect page fetch");
                eprintln!("[probe] redirect page: HTTP {}", page.status().as_u16());
                assert!(page.status().is_success() || page.status().is_redirection(), "sign-in page failed to load: HTTP {}", page.status().as_u16());
                eprintln!("[probe] ALL LIVE CHECKS PASSED — signature scheme is accepted by production Xbox services");
            }
            Err(err) => panic!("[probe] sisu/authenticate FAILED: {err}"),
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}


