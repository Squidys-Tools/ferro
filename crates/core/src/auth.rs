//! Microsoft account sign-in and the Xbox Live → XSTS → Minecraft services token chain.
//! Accounts are stored encrypted at rest: DPAPI on Windows (only the current user can read them), an
//! AES-256-GCM blob keyed by the login keychain on macOS (`sys/macos/secrets.rs`). Blobs are not portable
//! across platforms or users; the error for a copied-over foreign store says to sign in again.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::Digest;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::watch;

use crate::paths::Paths;

const MS_AUTHORIZE: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0/authorize";
const MS_DEVICE_CODE: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0/devicecode";
const MS_TOKEN: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0/token";
const XBL_AUTH: &str = "https://user.auth.xboxlive.com/user/authenticate";
const XSTS_AUTH: &str = "https://xsts.auth.xboxlive.com/xsts/authorize";
const MC_LAUNCHER_LOGIN: &str = "https://api.minecraftservices.com/launcher/login";
const MC_LEGACY_LOGIN: &str = "https://api.minecraftservices.com/authentication/login_with_xbox";
const MC_ENTITLEMENTS: &str = "https://api.minecraftservices.com/entitlements/license";
const MC_PROFILE: &str = "https://api.minecraftservices.com/minecraft/profile";
pub(crate) const SCOPE: &str = "XboxLive.signin XboxLive.offline_access";

// First-party (device-key) chain endpoints: the legacy live.com OAuth surface and the Xbox device/Sisu
// services the official Minecraft Launcher uses. See first_party.rs.
const LIVE_TOKEN: &str = "https://login.live.com/oauth20_token.srf";
const XBOX_DEVICE_AUTH: &str = "https://device.auth.xboxlive.com/device/authenticate";
const XBOX_SISU_AUTHENTICATE: &str = "https://sisu.xboxlive.com/authenticate";
const XBOX_SISU_AUTHORIZE: &str = "https://sisu.xboxlive.com/authorize";

pub(crate) const OFFLINE_GATE_MESSAGE: &str = "Offline accounts become available after a Microsoft account that owns Minecraft has signed in on this install. Open Settings > Accounts and choose Sign in.";

/// Every remote endpoint in the sign-in chain. Tests point these at a loopback server.
#[derive(Debug, Clone)]
pub(crate) struct AuthEndpoints {
    pub authorize: String,
    pub device_code: String,
    pub token: String,
    pub xbl_auth: String,
    pub xsts_auth: String,
    pub mc_launcher_login: String,
    pub mc_legacy_login: String,
    pub mc_entitlements: String,
    pub mc_profile: String,
    /// First-party chain (first_party.rs): legacy live.com OAuth token endpoint and Xbox device/Sisu services.
    pub live_token: String,
    pub xbox_device_auth: String,
    pub xbox_sisu_authenticate: String,
    pub xbox_sisu_authorize: String,
    pub device_poll_interval: Option<Duration>,
}

impl Default for AuthEndpoints {
    fn default() -> Self {
        let production = Self {
            authorize: MS_AUTHORIZE.into(),
            device_code: MS_DEVICE_CODE.into(),
            token: MS_TOKEN.into(),
            xbl_auth: XBL_AUTH.into(),
            xsts_auth: XSTS_AUTH.into(),
            mc_launcher_login: MC_LAUNCHER_LOGIN.into(),
            mc_legacy_login: MC_LEGACY_LOGIN.into(),
            mc_entitlements: MC_ENTITLEMENTS.into(),
            mc_profile: MC_PROFILE.into(),
            live_token: LIVE_TOKEN.into(),
            xbox_device_auth: XBOX_DEVICE_AUTH.into(),
            xbox_sisu_authenticate: XBOX_SISU_AUTHENTICATE.into(),
            xbox_sisu_authorize: XBOX_SISU_AUTHORIZE.into(),
            device_poll_interval: None,
        };
        #[cfg(debug_assertions)]
        {
            // Dev-only loopback override so the UI's sign-in flow can be smoke-tested end to end without real
            // Microsoft traffic, mirroring FERRO_UPDATE_URL. Release builds never read it.
            if let Some(base) = std::env::var("FERRO_AUTH_TEST_BASE").ok().and_then(nonblank) {
                return Self::loopback(&base);
            }
        }
        production
    }
}

impl AuthEndpoints {
    pub(crate) fn loopback(base: &str) -> Self {
        Self {
            authorize: format!("{base}/authorize"),
            device_code: format!("{base}/devicecode"),
            token: format!("{base}/token"),
            xbl_auth: format!("{base}/xbl"),
            xsts_auth: format!("{base}/xsts"),
            mc_launcher_login: format!("{base}/launcher/login"),
            mc_legacy_login: format!("{base}/authentication/login_with_xbox"),
            mc_entitlements: format!("{base}/entitlements/license"),
            mc_profile: format!("{base}/minecraft/profile"),
            live_token: format!("{base}/live/token"),
            xbox_device_auth: format!("{base}/device/authenticate"),
            xbox_sisu_authenticate: format!("{base}/sisu/authenticate"),
            xbox_sisu_authorize: format!("{base}/sisu/authorize"),
            device_poll_interval: Some(Duration::from_millis(10)),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Account {
    /// Minecraft profile UUID without dashes.
    pub uuid: String,
    pub name: String,
    pub kind: AccountKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum AccountKind {
    Microsoft {
        refresh_token: String,
        access_token: String,
        expires_at: u64,
        /// The Azure public-client application id this account signed in through.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_id: Option<String>,
        /// Unix time when the Minecraft entitlement and Java profile checks last passed.
        /// Accounts written before this field existed only exist because the old profile check passed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ownership_verified: Option<u64>,
        /// The Microsoft refresh token was revoked or belongs to another application; the account needs interactive sign-in.
        #[serde(default)]
        needs_reauth: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reauth_reason: Option<String>,
    },
    /// Local development only: no token, so online servers and Realms reject it.
    Offline,
}

/// Owned copy of a Microsoft account's mutable credential fields.
#[derive(Debug, Clone)]
pub(crate) struct MicrosoftAccount {
    pub refresh_token: String,
    pub access_token: String,
    pub expires_at: u64,
    pub client_id: Option<String>,
    pub ownership_verified: Option<u64>,
    pub needs_reauth: bool,
    pub reauth_reason: Option<String>,
}

impl Account {
    pub(crate) fn microsoft(&self) -> Option<MicrosoftAccount> {
        match &self.kind {
            AccountKind::Microsoft { refresh_token, access_token, expires_at, client_id, ownership_verified, needs_reauth, reauth_reason } => Some(MicrosoftAccount {
                refresh_token: refresh_token.clone(),
                access_token: access_token.clone(),
                expires_at: *expires_at,
                client_id: client_id.clone(),
                ownership_verified: *ownership_verified,
                needs_reauth: *needs_reauth,
                reauth_reason: reauth_reason.clone(),
            }),
            AccountKind::Offline => None,
        }
    }

    pub(crate) fn set_microsoft(&mut self, ms: MicrosoftAccount) {
        self.kind = AccountKind::Microsoft {
            refresh_token: ms.refresh_token,
            access_token: ms.access_token,
            expires_at: ms.expires_at,
            client_id: ms.client_id,
            ownership_verified: ms.ownership_verified,
            needs_reauth: ms.needs_reauth,
            reauth_reason: ms.reauth_reason,
        };
    }

    /// Whether this install has proof that this Microsoft account can play Minecraft.
    /// A missing verification timestamp on an account without an application id means it was written by the old
    /// sign-in flow, which only completed after the Java profile existed. Demo sign-ins are local fixtures and never count,
    /// and neither does an account that must sign in again (revoked token or a different application id).
    pub fn verified_ownership(&self) -> bool {
        match &self.kind {
            AccountKind::Microsoft { ownership_verified, client_id, needs_reauth, .. } => {
                !needs_reauth && client_id.as_deref() != Some("demo") && (ownership_verified.is_some() || client_id.is_none())
            }
            AccountKind::Offline => false,
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct AccountStore {
    pub accounts: Vec<Account>,
    pub default: Option<String>,
}

/// Exclusive cross-process lock on the account store. Microsoft refresh tokens rotate, so two ferro processes
/// must never redeem the same stored token at once; the lock file itself contains no account data.
pub(crate) struct AccountStoreLock {
    _file: crate::filelock::FileLock,
}

pub(crate) async fn lock_account_store(paths: &Paths) -> Result<AccountStoreLock> {
    std::fs::create_dir_all(&paths.root).context("creating the account folder")?;
    let path = paths.root.join("accounts.lock");
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        match crate::filelock::try_lock_file(&path) {
            Ok(Some(lock)) => return Ok(AccountStoreLock { _file: lock }),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    return Err(anyhow!("another ferro window or command is updating accounts; try again in a moment"));
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(e) => return Err(e).context("locking the account store"),
        }
    }
}

impl AccountStore {
    pub fn load(paths: &Paths) -> Result<Self> {
        let bytes = match std::fs::read(paths.accounts()) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e).context("reading the account store"),
        };
        let plain = crate::sys::unprotect(&bytes, &paths.root)?;
        Ok(serde_json::from_slice(&plain)?)
    }

    pub fn save(&self, paths: &Paths) -> Result<()> {
        std::fs::create_dir_all(&paths.root)?;
        let bytes = crate::sys::protect(&serde_json::to_vec(self)?, &paths.root)?;
        crate::fs::write_atomic(&paths.accounts(), &bytes)?;
        Ok(())
    }

    pub fn upsert(&mut self, account: Account) {
        self.default.get_or_insert_with(|| account.uuid.clone());
        match self.accounts.iter_mut().find(|a| a.uuid == account.uuid) {
            Some(existing) => *existing = account,
            None => self.accounts.push(account),
        }
    }

    /// Forgets an account; the next one becomes the default if it was.
    pub fn remove(&mut self, uuid: &str) -> Result<()> {
        let before = self.accounts.len();
        self.accounts.retain(|a| a.uuid != uuid);
        if self.accounts.len() == before {
            return Err(anyhow!("no account with id {uuid}"));
        }
        if self.default.as_deref() == Some(uuid) {
            self.default = self.accounts.first().map(|a| a.uuid.clone());
        }
        Ok(())
    }

    /// The account with this uuid or name, or the default when `which` is `None`.
    pub fn select(&mut self, which: Option<&str>) -> Result<&mut Account> {
        let key = which.map(str::to_string).or_else(|| self.default.clone());
        let idx = match key {
            Some(k) => self.accounts.iter().position(|a| a.uuid == k || a.name.eq_ignore_ascii_case(&k)),
            None => (!self.accounts.is_empty()).then_some(0),
        };
        idx.map(|i| &mut self.accounts[i]).ok_or_else(|| anyhow!("no account found; add one with `ferro account login`"))
    }
}

/// Compile-time-only escape hatch for development builds. Release builds must not ship this enabled.
pub(crate) fn dev_offline_override() -> bool {
    cfg!(debug_assertions) || matches!(option_env!("FERRO_DEV_OFFLINE"), Some("1"))
}

pub(crate) fn offline_accounts_allowed_with(store: &AccountStore, demo: bool, dev_override: bool) -> bool {
    demo || dev_override || store.accounts.iter().any(Account::verified_ownership)
}

pub(crate) fn offline_accounts_allowed(store: &AccountStore, demo: bool) -> bool {
    offline_accounts_allowed_with(store, demo, dev_offline_override())
}

fn nonblank(text: impl AsRef<str>) -> Option<String> {
    let trimmed = text.as_ref().trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Runtime configuration first, then the id compiled into this build. Blank values are absent.
pub(crate) fn resolve_client_id(configured: Option<String>) -> Option<String> {
    std::env::var("FERRO_MSA_CLIENT_ID")
        .ok()
        .and_then(nonblank)
        .or_else(|| configured.and_then(nonblank))
        .or_else(|| option_env!("FERRO_MSA_CLIENT_ID").and_then(nonblank))
}

/// Values substituted into the game's `${auth_*}` arguments.
#[derive(Debug, Clone)]
pub struct LaunchAuth {
    pub name: String,
    pub uuid: String,
    pub access_token: String,
    pub user_type: &'static str,
}

pub(crate) fn launch_auth(account: &Account) -> LaunchAuth {
    let (access_token, user_type) = match &account.kind {
        AccountKind::Microsoft { access_token, .. } => (access_token.clone(), "msa"),
        AccountKind::Offline => ("0".to_string(), "legacy"),
    };
    LaunchAuth { name: account.name.clone(), uuid: account.uuid.clone(), access_token, user_type }
}

/// An account whose interactive Microsoft sign-in must be renewed.
#[derive(Debug, Clone)]
pub struct ReauthRequired {
    pub account: String,
    pub name: String,
    pub reason: String,
}

impl fmt::Display for ReauthRequired {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} needs Microsoft sign-in again: {}", self.name, self.reason)
    }
}

impl std::error::Error for ReauthRequired {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AuthErrorKind {
    Cancelled,
    AppNotApproved,
    InvalidGrant,
    RateLimited,
    ServiceUnavailable,
    Network,
    Xsts,
    Banned,
    NoEntitlement,
    NoProfile,
    SignInDeclined,
    SignInExpired,
    Browser,
    Malformed,
    Http,
}

impl AuthErrorKind {
    /// Stable machine-readable wire value for UI/API error events.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::AppNotApproved => "app_not_approved",
            Self::InvalidGrant => "invalid_grant",
            Self::RateLimited => "rate_limited",
            Self::ServiceUnavailable => "service_unavailable",
            Self::Network => "network",
            Self::Xsts => "xsts",
            Self::Banned => "banned",
            Self::NoEntitlement => "no_entitlement",
            Self::NoProfile => "no_profile",
            Self::SignInDeclined => "sign_in_declined",
            Self::SignInExpired => "sign_in_expired",
            Self::Browser => "browser",
            Self::Malformed => "malformed",
            Self::Http => "http",
        }
    }

    /// Outages that say nothing about the account, so a still-valid Minecraft token may keep launching.
    pub(crate) fn is_transient(self) -> bool {
        matches!(self, Self::Network | Self::ServiceUnavailable | Self::RateLimited)
    }

    /// Answers that prove the account can no longer play, so its ownership verification is withdrawn.
    pub(crate) fn revokes_ownership(self) -> bool {
        matches!(self, Self::NoEntitlement | Self::Banned)
    }
}

/// Response metadata kept out of the hot `Result` path; errors are exceptional, so one box is cheap here.
#[derive(Debug, Default)]
struct AuthErrorDetails {
    detail: Option<String>,
    status: Option<u16>,
    retry_after: Option<Duration>,
    redirect: Option<String>,
    body: Option<String>,
}

/// Shorthand for fallible sign-in steps; keeps multi-chain dispatch code readable.
pub(crate) type AuthResult<T> = Result<T, AuthError>;

/// Sign-in/refresh failure with its response details intact for diagnostics, but a concise user-facing Display.
#[derive(Debug)]
pub(crate) struct AuthError {
    kind: AuthErrorKind,
    context: &'static str,
    message: String,
    details: Box<AuthErrorDetails>,
}

impl AuthError {
    fn new(kind: AuthErrorKind, context: &'static str, message: impl Into<String>) -> Self {
        Self { kind, context, message: message.into(), details: Box::default() }
    }

    pub(crate) fn cancelled() -> Self {
        Self::new(AuthErrorKind::Cancelled, "Microsoft sign-in", "sign-in cancelled")
    }

    pub(crate) fn simple(kind: AuthErrorKind, context: &'static str, message: impl Into<String>) -> Self {
        Self::new(kind, context, message)
    }

    pub(crate) fn malformed(context: &'static str, err: impl fmt::Display) -> Self {
        Self::new(AuthErrorKind::Malformed, context, format!("the service returned an unexpected response ({err})"))
    }

    pub(crate) fn network(context: &'static str, err: impl fmt::Display) -> Self {
        Self::new(AuthErrorKind::Network, context, format!("couldn't reach the service: {err}"))
    }

    pub(crate) fn with_detail(mut self, detail: Option<String>) -> Self {
        self.details.detail = detail.filter(|s| !s.trim().is_empty());
        self
    }

    fn with_body(mut self, body: String) -> Self {
        self.details.body = Some(body);
        self
    }

    pub(crate) fn kind(&self) -> AuthErrorKind {
        self.kind
    }

    pub(crate) fn status(&self) -> Option<u16> {
        self.details.status
    }

    #[cfg(test)]
    pub(crate) fn retry_after(&self) -> Option<Duration> {
        self.details.retry_after
    }

    #[cfg(test)]
    pub(crate) fn redirect(&self) -> Option<&str> {
        self.details.redirect.as_deref()
    }

    /// Raw service body (truncated); tests inspect it here, but diagnostics only record status and classification.
    #[cfg(test)]
    pub(crate) fn body(&self) -> Option<&str> {
        self.details.body.as_deref()
    }
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.context, self.message)?;
        if let Some(detail) = &self.details.detail
            && !self.message.contains(detail)
        {
            write!(f, " ({detail})")?;
        }
        if let Some(redirect) = &self.details.redirect {
            write!(f, " More information: {redirect}")?;
        }
        if let Some(retry) = self.details.retry_after {
            write!(f, " Try again after {} seconds.", retry.as_secs().max(1))?;
        }
        Ok(())
    }
}

impl std::error::Error for AuthError {}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DeviceCode {
    pub user_code: String,
    pub device_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
    pub message: String,
}

/// What an interactive sign-in needs the user to see, whichever chain is running: either the device code of
/// the configured-application flow, or the first-party sign-in URL to open (and, after the final redirect,
/// paste the address back).
#[derive(Debug, Clone)]
pub enum LoginPrompt {
    Device(DeviceCode),
    Url { url: String },
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct MsToken {
    pub access_token: String,
    /// Microsoft rotates this on every refresh; it must be persisted before the rest of the chain continues.
    pub refresh_token: String,
}

#[derive(Debug, Clone)]
pub(crate) struct MinecraftSession {
    pub access_token: String,
    pub expires_at: u64,
    pub uuid: String,
    pub name: String,
    pub ownership_verified: u64,
}

pub(crate) fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

pub fn offline(name: &str) -> Account {
    Account { uuid: uuid::Uuid::new_v4().simple().to_string(), name: name.to_string(), kind: AccountKind::Offline }
}

pub(crate) type SignInCancel = watch::Receiver<bool>;
pub(crate) type BrowserOpener = Arc<dyn Fn(&str) -> Result<()> + Send + Sync>;

/// Runs `future`, dropping it as soon as the caller cancels. Dropping the future closes listeners and HTTP work.
pub(crate) async fn cancelable<T>(future: impl Future<Output = T>, cancel: &SignInCancel) -> Result<T, AuthError> {
    if *cancel.borrow() {
        return Err(AuthError::cancelled());
    }
    let mut rx = cancel.clone();
    tokio::pin!(future);
    tokio::select! {
        out = &mut future => Ok(out),
        changed = rx.changed() => {
            let _ = changed;
            Err(AuthError::cancelled())
        },
    }
}

pub(crate) struct ResponseBody {
    pub(crate) status: u16,
    pub(crate) retry_after: Option<Duration>,
    pub(crate) text: String,
}

fn truncate_body(text: String) -> String {
    const LIMIT: usize = 4096;
    if text.len() <= LIMIT {
        return text;
    }
    let mut out: String = text.chars().take(LIMIT).collect();
    out.push('…');
    out
}

pub(crate) async fn read_response(context: &'static str, resp: reqwest::Response) -> Result<ResponseBody, AuthError> {
    let status = resp.status().as_u16();
    let retry_after = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok().map(Duration::from_secs).or_else(|| httpdate::parse_http_date(v).ok().and_then(|d| d.duration_since(SystemTime::now()).ok())));
    let text = resp.text().await.map_err(|e| AuthError::network(context, e)).map(truncate_body)?;
    Ok(ResponseBody { status, retry_after, text })
}

fn json_string<'a>(value: &'a serde_json::Value, names: &[&str]) -> Option<&'a str> {
    names.iter().find_map(|name| value.get(*name).and_then(|v| v.as_str()))
}

fn response_error_parts(text: &str) -> (String, Option<String>) {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else { return (String::new(), None) };
    let error = json_string(&value, &["error", "errorType"]).unwrap_or_default().to_string();
    let detail = json_string(&value, &["error_description", "errorMessage", "message", "Message"]).map(str::to_string);
    (error, detail)
}

pub(crate) fn http_error(context: &'static str, body: ResponseBody) -> AuthError {
    let (error, detail) = response_error_parts(&body.text);
    let lower = format!("{} {} {}", error, detail.as_deref().unwrap_or_default(), body.text).to_lowercase();
    let mut kind = AuthErrorKind::Http;
    let mut message = format!("the service returned HTTP {}", body.status);
    if error == "invalid_grant" || lower.contains("invalid_grant") {
        kind = AuthErrorKind::InvalidGrant;
        message = "Microsoft rejected the saved sign-in token; it was revoked, expired or belongs to another application".into();
    } else if body.status == 429 {
        kind = AuthErrorKind::RateLimited;
        message = "the service is rate limiting requests".to_string();
    } else if (500..600).contains(&body.status) {
        kind = AuthErrorKind::ServiceUnavailable;
        message = format!("the service is temporarily unavailable (HTTP {})", body.status);
    } else if body.status == 403 && lower.contains("invalid app registration") {
        kind = AuthErrorKind::AppNotApproved;
        message = "this build's Microsoft application id has not been approved by Mojang yet, so Minecraft sign-in can't finish; this is a launcher build limitation, not a problem with your account".into();
    } else if lower.contains("banned") || lower.contains("suspended") {
        kind = AuthErrorKind::Banned;
        message = "this account is suspended or banned".into();
    }
    let mut err = AuthError::new(kind, context, message).with_detail(detail).with_body(body.text);
    err.details.status = Some(body.status);
    err.details.retry_after = body.retry_after;
    err
}

pub(crate) async fn send_with_retry(context: &'static str, mut request: impl FnMut() -> reqwest::RequestBuilder) -> Result<reqwest::Response, AuthError> {
    let first = request().send().await.map_err(|e| AuthError::network(context, e))?;
    if !first.status().is_server_error() {
        return Ok(first);
    }
    // One bounded retry for a transient 5xx; no retry at all for 429 because Retry-After is authoritative.
    tokio::time::sleep(Duration::from_millis(250)).await;
    request().send().await.map_err(|e| AuthError::network(context, e))
}

pub(crate) async fn ms_token_from_response(context: &'static str, resp: reqwest::Response) -> Result<MsToken, AuthError> {
    let body = read_response(context, resp).await?;
    if !(200..300).contains(&body.status) {
        return Err(http_error(context, body));
    }
    serde_json::from_str(&body.text).map_err(|e| AuthError::malformed(context, e))
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct XboxToken {
    pub(crate) token: String,
    display_claims: Claims,
}

#[derive(Deserialize)]
struct Claims {
    xui: Vec<Xui>,
}

#[derive(Deserialize)]
struct Xui {
    uhs: String,
}

impl XboxToken {
    pub(crate) fn uhs(&self) -> Option<&str> {
        self.display_claims.xui.first().map(|x| x.uhs.as_str())
    }
}

#[derive(Deserialize)]
struct McLogin {
    access_token: String,
    expires_in: u64,
}

#[derive(Deserialize)]
struct Profile {
    id: String,
    name: String,
}

#[derive(Deserialize)]
struct Entitlements {
    #[serde(default)]
    items: Vec<Entitlement>,
}

#[derive(Deserialize)]
struct Entitlement {
    #[serde(default)]
    name: String,
}

pub(crate) fn xsts_error(context: &'static str, body: ResponseBody) -> AuthError {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&body.text) else { return http_error(context, body) };
    let code = value.get("XErr").and_then(|v| v.as_u64());
    let redirect = value.get("Redirect").and_then(|v| v.as_str()).map(str::to_string);
    let detail = json_string(&value, &["Message", "message", "errorMessage"]).map(str::to_string);
    let message = match code {
        Some(2148916233) => "this Microsoft account doesn't have an Xbox profile yet; create one at xbox.com, then try again",
        Some(2148916234) => "Xbox Live's terms of use haven't been accepted for this account; open Microsoft's link, accept them, then try again",
        Some(2148916235) => "Xbox Live isn't available in this account's region",
        Some(2148916236) => "this Microsoft account needs adult verification before Xbox Live can be used",
        Some(2148916237) => "Xbox Live requires additional verification for this account; complete it at Microsoft's link, then try again",
        Some(2148916238) => "this is a child account; add it to a Microsoft family and allow Xbox multiplayer, then try again",
        Some(2148916227) => "this Xbox account is suspended or banned",
        Some(code) => {
            let mut err = AuthError::new(AuthErrorKind::Xsts, context, format!("Xbox authorization was refused (XErr {code})"));
            err.details.detail = detail;
            err.details.redirect = redirect;
            err.details.status = Some(body.status);
            err.details.body = Some(body.text);
            return err;
        }
        None => return http_error(context, body),
    };
    let kind = if code == Some(2148916227) { AuthErrorKind::Banned } else { AuthErrorKind::Xsts };
    let mut err = AuthError::new(kind, context, message).with_detail(detail).with_body(body.text);
    err.details.redirect = redirect;
    err.details.status = Some(body.status);
    err
}

/// Microsoft token → Xbox Live user token → XSTS token → Minecraft services token → ownership/profile checks.
pub(crate) async fn minecraft_session(http: &reqwest::Client, endpoints: &AuthEndpoints, ms_access_token: &str) -> Result<MinecraftSession, AuthError> {
    let xbl_resp = send_with_retry("Xbox Live authentication", || {
        http.post(&endpoints.xbl_auth)
            .header(reqwest::header::ACCEPT, "application/json")
            .header("x-xbl-contract-version", "1")
            .json(&json!({
                "Properties": { "AuthMethod": "RPS", "SiteName": "user.auth.xboxlive.com", "RpsTicket": format!("d={ms_access_token}") },
                "RelyingParty": "http://auth.xboxlive.com",
                "TokenType": "JWT"
            }))
    })
    .await?;
    let xbl_body = read_response("Xbox Live authentication", xbl_resp).await?;
    if !(200..300).contains(&xbl_body.status) {
        return Err(http_error("Xbox Live authentication", xbl_body));
    }
    let xbl: XboxToken = serde_json::from_str(&xbl_body.text).map_err(|e| AuthError::malformed("Xbox Live authentication", e))?;
    let xbl_uhs = xbl.uhs().ok_or_else(|| AuthError::simple(AuthErrorKind::Malformed, "Xbox Live authentication", "the response had no user hash"))?.to_string();

    let xsts_resp = send_with_retry("Xbox authorization", || {
        http.post(&endpoints.xsts_auth)
            .header(reqwest::header::ACCEPT, "application/json")
            .header("x-xbl-contract-version", "1")
            .json(&json!({
                "Properties": { "SandboxId": "RETAIL", "UserTokens": [xbl.token] },
                "RelyingParty": "rp://api.minecraftservices.com/",
                "TokenType": "JWT"
            }))
    })
    .await?;
    let xsts_body = read_response("Xbox authorization", xsts_resp).await?;
    if !(200..300).contains(&xsts_body.status) {
        return Err(xsts_error("Xbox authorization", xsts_body));
    }
    let xsts: XboxToken = serde_json::from_str(&xsts_body.text).map_err(|e| AuthError::malformed("Xbox authorization", e))?;
    let xsts_uhs = xsts.uhs().ok_or_else(|| AuthError::simple(AuthErrorKind::Malformed, "Xbox authorization", "the response had no user hash"))?.to_string();
    if xsts_uhs != xbl_uhs {
        return Err(AuthError::simple(AuthErrorKind::Malformed, "Xbox authorization", "Xbox services returned mismatched user ids"));
    }

    let xtoken = format!("XBL3.0 x={xsts_uhs};{}", xsts.token);
    minecraft_session_from_xtoken(http, endpoints, &xtoken).await
}

/// Everything after the XSTS token: Minecraft services login, then the ownership and profile checks. The
/// third-party chain and the first-party device-key chain both end here; the only difference is how the
/// xtoken was produced.
pub(crate) async fn minecraft_session_from_xtoken(http: &reqwest::Client, endpoints: &AuthEndpoints, xtoken: &str) -> Result<MinecraftSession, AuthError> {
    let mc = minecraft_login(http, endpoints, xtoken).await?;

    let ent_url = format!("{}?requestId={}", endpoints.mc_entitlements, uuid::Uuid::new_v4());
    let ent_resp = send_with_retry("Minecraft ownership check", || http.get(&ent_url).header(reqwest::header::ACCEPT, "application/json").bearer_auth(&mc.access_token)).await?;
    let ent_body = read_response("Minecraft ownership check", ent_resp).await?;
    if !(200..300).contains(&ent_body.status) {
        return Err(http_error("Minecraft ownership check", ent_body));
    }
    let entitlements: Entitlements = serde_json::from_str(&ent_body.text).map_err(|e| AuthError::malformed("Minecraft ownership check", e))?;
    if !entitlements.items.iter().any(|item| item.name == "product_minecraft" || item.name == "game_minecraft") {
        return Err(AuthError::simple(
            AuthErrorKind::NoEntitlement,
            "Minecraft ownership check",
            "this Microsoft account doesn't own Minecraft: Java Edition and doesn't have it through PC Game Pass",
        )
        .with_body(ent_body.text));
    }

    let profile_resp = send_with_retry("Minecraft profile lookup", || {
        http.get(&endpoints.mc_profile).header(reqwest::header::ACCEPT, "application/json").bearer_auth(&mc.access_token)
    })
    .await?;
    let profile_body = read_response("Minecraft profile lookup", profile_resp).await?;
    if profile_body.status == 404 {
        return Err(AuthError::simple(
            AuthErrorKind::NoProfile,
            "Minecraft profile lookup",
            "this account owns Minecraft: Java Edition but has no Java profile yet; create its profile name at minecraft.net, then try again",
        )
        .with_body(profile_body.text));
    }
    if !(200..300).contains(&profile_body.status) {
        return Err(http_error("Minecraft profile lookup", profile_body));
    }
    let profile: Profile = serde_json::from_str(&profile_body.text).map_err(|e| AuthError::malformed("Minecraft profile lookup", e))?;
    Ok(MinecraftSession { access_token: mc.access_token, expires_at: now() + mc.expires_in, uuid: profile.id, name: profile.name, ownership_verified: now() })
}

async fn minecraft_login(http: &reqwest::Client, endpoints: &AuthEndpoints, xtoken: &str) -> Result<McLogin, AuthError> {
    let primary_resp = send_with_retry("Minecraft services login", || {
        http.post(&endpoints.mc_launcher_login).header(reqwest::header::ACCEPT, "application/json").json(&json!({ "xtoken": xtoken, "platform": "PC_LAUNCHER" }))
    })
    .await?;
    let primary = read_response("Minecraft services login", primary_resp).await?;
    if (200..300).contains(&primary.status) {
        return serde_json::from_str(&primary.text).map_err(|e| AuthError::malformed("Minecraft services login", e));
    }
    let lower = primary.text.to_lowercase();
    let unsupported = primary.status == 404 || primary.status == 405 || lower.contains("unsupported");
    if !unsupported {
        return Err(http_error("Minecraft services login", primary));
    }

    let legacy_resp = send_with_retry("Minecraft services login", || {
        http.post(&endpoints.mc_legacy_login).header(reqwest::header::ACCEPT, "application/json").json(&json!({ "identityToken": xtoken }))
    })
    .await?;
    let legacy = read_response("Minecraft services login", legacy_resp).await?;
    if !(200..300).contains(&legacy.status) {
        return Err(http_error("Minecraft services login", legacy));
    }
    serde_json::from_str(&legacy.text).map_err(|e| AuthError::malformed("Minecraft services login", e))
}

pub(crate) async fn refresh_ms_token(http: &reqwest::Client, endpoints: &AuthEndpoints, client_id: &str, refresh_token: &str) -> Result<MsToken, AuthError> {
    let resp = http
        .post(&endpoints.token)
        .form(&[("grant_type", "refresh_token"), ("client_id", client_id), ("refresh_token", refresh_token), ("scope", SCOPE)])
        .send()
        .await
        .map_err(|e| AuthError::network("Microsoft token refresh", e))?;
    ms_token_from_response("Microsoft token refresh", resp).await
}

fn percent_encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub(crate) fn base64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

pub(crate) fn random_urlsafe(bytes: usize) -> Result<String, AuthError> {
    let mut random = vec![0_u8; bytes];
    getrandom::fill(&mut random).map_err(|e| AuthError::simple(AuthErrorKind::Browser, "browser sign-in", format!("no system randomness for sign-in: {e}")))?;
    Ok(base64url(&random))
}

pub(crate) fn pkce_pair() -> Result<(String, String), AuthError> {
    let verifier = random_urlsafe(32)?;
    let challenge = base64url(&sha2::Sha256::digest(verifier.as_bytes()));
    Ok((verifier, challenge))
}

fn authorize_url(endpoint: &str, client_id: &str, redirect_uri: &str, state: &str, challenge: &str) -> String {
    format!(
        "{}?client_id={}&response_type=code&redirect_uri={}&scope={}&state={}&code_challenge={}&code_challenge_method=S256",
        endpoint,
        percent_encode(client_id),
        percent_encode(redirect_uri),
        percent_encode(SCOPE),
        percent_encode(state),
        percent_encode(challenge)
    )
}

async fn read_loop_request(stream: &mut tokio::net::TcpStream) -> std::io::Result<String> {
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 1024];
    loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > 16 * 1024 {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn callback_params(target: &str) -> HashMap<String, String> {
    let text = if target.starts_with("http") { target.to_string() } else { format!("http://localhost{target}") };
    reqwest::Url::parse(&text).ok().map(|url| url.query_pairs().into_owned().collect()).unwrap_or_default()
}

fn browser_page(title: &str, message: &str) -> String {
    format!(
        "<!doctype html><meta charset=\"utf-8\"><title>{title}</title><body style=\"font-family:sans-serif;background:#15171c;color:#f3f4f6;display:grid;place-items:center;min-height:100vh\"><main><h1>{title}</h1><p>{message}</p><p>You can close this tab.</p></main></body>"
    )
}

async fn write_loop_response(stream: &mut tokio::net::TcpStream, title: &str, message: &str) {
    let body = browser_page(title, message);
    let response = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}", body.len());
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

async fn redeem_auth_code(http: &reqwest::Client, endpoints: &AuthEndpoints, client_id: &str, redirect_uri: &str, code: &str, verifier: &str) -> Result<MsToken, AuthError> {
    // Authorization codes are single-use, so a retry after a 5xx would only turn the outage into invalid_grant.
    let resp = http
        .post(&endpoints.token)
        .form(&[
            ("grant_type", "authorization_code"),
            ("client_id", client_id),
            ("redirect_uri", redirect_uri),
            ("code", code),
            ("code_verifier", verifier),
        ])
        .send()
        .await
        .map_err(|e| AuthError::network("Microsoft sign-in", e))?;
    ms_token_from_response("Microsoft sign-in", resp).await
}

/// Browser authorization-code + PKCE flow on a loopback listener. The redirect is `http://localhost:<ephemeral>`.
async fn browser_ms_token(http: &reqwest::Client, endpoints: &AuthEndpoints, client_id: &str, cancel: SignInCancel, open_browser: BrowserOpener) -> Result<MsToken, AuthError> {
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|e| AuthError::simple(AuthErrorKind::Browser, "browser sign-in", format!("couldn't start the local sign-in listener: {e}")))?;
    let port = listener.local_addr().map_err(|e| AuthError::simple(AuthErrorKind::Browser, "browser sign-in", format!("couldn't inspect the local sign-in listener: {e}")))?.port();
    let redirect_uri = format!("http://localhost:{port}");
    let state = random_urlsafe(24)?;
    let (verifier, challenge) = pkce_pair()?;
    let url = authorize_url(&endpoints.authorize, client_id, &redirect_uri, &state, &challenge);
    open_browser(&url).map_err(|e| AuthError::simple(AuthErrorKind::Browser, "browser sign-in", format!("couldn't open the browser: {e:#}")))?;

    let started = tokio::time::Instant::now();
    let limit = Duration::from_secs(10 * 60);
    loop {
        let elapsed = started.elapsed();
        if elapsed >= limit {
            return Err(AuthError::simple(AuthErrorKind::SignInExpired, "browser sign-in", "the browser sign-in timed out"));
        }
        let remaining = limit - elapsed;
        let accepted = cancelable(tokio::time::timeout(remaining, listener.accept()), &cancel).await?;
        let mut stream = match accepted {
            Ok(Ok((stream, _))) => stream,
            Ok(Err(err)) => return Err(AuthError::simple(AuthErrorKind::Browser, "browser sign-in", format!("couldn't accept the browser callback: {err}"))),
            Err(_) => return Err(AuthError::simple(AuthErrorKind::SignInExpired, "browser sign-in", "the browser sign-in timed out")),
        };
        let request = match cancelable(tokio::time::timeout(Duration::from_secs(10), read_loop_request(&mut stream)), &cancel).await? {
            Ok(Ok(request)) => request,
            Ok(Err(_)) => continue,
            Err(_) => continue,
        };
        let target = request.split_whitespace().nth(1).unwrap_or("/").to_string();
        let params = callback_params(&target);
        if params.get("state").map(String::as_str) != Some(state.as_str()) {
            write_loop_response(&mut stream, "Waiting for sign-in", "This local page is only used while Microsoft sign-in finishes.").await;
            continue;
        }
        if let Some(error) = params.get("error") {
            write_loop_response(&mut stream, "Sign-in didn't finish", "You can close this tab and try again in ferro.").await;
            let detail = params.get("error_description").cloned();
            return Err(AuthError::simple(AuthErrorKind::SignInDeclined, "Microsoft sign-in", format!("Microsoft sign-in didn't finish: {error}")).with_detail(detail));
        }
        let Some(code) = params.get("code").cloned() else {
            write_loop_response(&mut stream, "Sign-in didn't finish", "Microsoft didn't return a sign-in code.").await;
            return Err(AuthError::simple(AuthErrorKind::Malformed, "Microsoft sign-in", "Microsoft didn't return an authorization code"));
        };
        write_loop_response(&mut stream, "Sign-in finished", "Return to ferro.").await;
        drop(listener);
        return cancelable(redeem_auth_code(http, endpoints, client_id, &redirect_uri, &code, &verifier), &cancel).await?;
    }
}

fn oauth_error(text: &str) -> (String, Option<String>) {
    response_error_parts(text)
}

fn poll_error(context: &'static str, kind: AuthErrorKind, message: &'static str, text: &str) -> AuthError {
    let (_, detail) = oauth_error(text);
    AuthError::simple(kind, context, message).with_detail(detail).with_body(text.to_string())
}

/// Device-code flow. `on_code` is called once with the code the user can type at the verification page.
async fn device_ms_token(http: &reqwest::Client, endpoints: &AuthEndpoints, client_id: &str, on_code: impl FnOnce(&DeviceCode), cancel: SignInCancel) -> Result<MsToken, AuthError> {
    let resp = cancelable(send_with_retry("requesting a Microsoft sign-in code", || http.post(&endpoints.device_code).form(&[("client_id", client_id), ("scope", SCOPE)])), &cancel).await??;
    let body = read_response("requesting a Microsoft sign-in code", resp).await?;
    if !(200..300).contains(&body.status) {
        return Err(http_error("requesting a Microsoft sign-in code", body));
    }
    let code: DeviceCode = serde_json::from_str(&body.text).map_err(|e| AuthError::malformed("requesting a Microsoft sign-in code", e))?;
    on_code(&code);

    let started = tokio::time::Instant::now();
    let limit = Duration::from_secs(code.expires_in);
    let service_interval = Duration::from_secs(code.interval.max(1));
    let mut interval = endpoints.device_poll_interval.unwrap_or(service_interval);
    let slow_down_by = endpoints.device_poll_interval.unwrap_or(Duration::from_secs(5));
    loop {
        cancelable(tokio::time::sleep(interval), &cancel).await?;
        if started.elapsed() >= limit {
            return Err(AuthError::simple(AuthErrorKind::SignInExpired, "Microsoft sign-in", "the sign-in code expired"));
        }
        let resp = cancelable(
            send_with_retry("Microsoft sign-in", || {
                http.post(&endpoints.token).form(&[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ("client_id", client_id),
                    ("device_code", &code.device_code),
                ])
            }),
            &cancel,
        )
        .await??;
        let body = read_response("Microsoft sign-in", resp).await?;
        if (200..300).contains(&body.status) {
            return serde_json::from_str(&body.text).map_err(|e| AuthError::malformed("Microsoft sign-in", e));
        }
        let (error, _) = oauth_error(&body.text);
        match error.as_str() {
            "authorization_pending" => {}
            "slow_down" => interval += slow_down_by,
            "authorization_declined" => return Err(poll_error("Microsoft sign-in", AuthErrorKind::SignInDeclined, "sign-in was declined", &body.text)),
            "expired_token" => return Err(poll_error("Microsoft sign-in", AuthErrorKind::SignInExpired, "the sign-in code expired", &body.text)),
            _ => return Err(http_error("Microsoft sign-in", body)),
        }
    }
}

async fn race_ms_token(
    device: impl Future<Output = Result<MsToken, AuthError>>,
    browser: impl Future<Output = Result<MsToken, AuthError>>,
) -> Result<MsToken, AuthError> {
    tokio::pin!(device);
    tokio::pin!(browser);
    let mut device_done = false;
    let mut browser_done = false;
    let mut errors = Vec::new();
    while !device_done || !browser_done {
        tokio::select! {
            out = &mut device, if !device_done => {
                device_done = true;
                match out {
                    Ok(token) => return Ok(token),
                    Err(err) => errors.push(err),
                }
            }
            out = &mut browser, if !browser_done => {
                browser_done = true;
                match out {
                    Ok(token) => return Ok(token),
                    Err(err) => errors.push(err),
                }
            }
        }
    }
    if errors.iter().any(|e| e.kind() == AuthErrorKind::Cancelled) {
        return Err(AuthError::cancelled());
    }
    Err(errors.into_iter().next().unwrap_or_else(|| AuthError::simple(AuthErrorKind::Http, "Microsoft sign-in", "neither sign-in method finished")))
}

pub(crate) async fn sign_in(
    http: &reqwest::Client,
    endpoints: &AuthEndpoints,
    client_id: &str,
    on_prompt: impl FnOnce(&LoginPrompt) + Send,
    cancel: SignInCancel,
    open_browser: BrowserOpener,
) -> Result<Account, AuthError> {
    let device_cancel = cancel.clone();
    let browser_cancel = cancel.clone();
    let device = device_ms_token(http, endpoints, client_id, |code| on_prompt(&LoginPrompt::Device(code.clone())), device_cancel);
    let browser = browser_ms_token(http, endpoints, client_id, browser_cancel, open_browser);
    let token = cancelable(race_ms_token(device, browser), &cancel).await??;
    let session = cancelable(minecraft_session(http, endpoints, &token.access_token), &cancel).await??;
    Ok(account_from_parts(client_id, token.refresh_token, session))
}

pub(crate) fn account_from_parts(client_id: &str, refresh_token: String, session: MinecraftSession) -> Account {
    Account {
        uuid: session.uuid,
        name: session.name,
        kind: AccountKind::Microsoft {
            refresh_token,
            access_token: session.access_token,
            expires_at: session.expires_at,
            client_id: Some(client_id.to_string()),
            ownership_verified: Some(session.ownership_verified),
            needs_reauth: false,
            reauth_reason: None,
        },
    }
}

/// Demo roots don't talk to Microsoft. This deterministic fake sign-in exercises the real UI and cancellation path.
pub(crate) async fn demo_sign_in(on_prompt: impl FnOnce(&LoginPrompt) + Send, cancel: SignInCancel) -> Result<Account, AuthError> {
    on_prompt(&LoginPrompt::Device(DeviceCode {
        user_code: "FERRO-DEMO".into(),
        device_code: "demo-device-code".into(),
        verification_uri: "https://www.microsoft.com/link".into(),
        expires_in: 900,
        interval: 5,
        message: "Demo sign-in: no network request is made.".into(),
    }));
    cancelable(tokio::time::sleep(Duration::from_secs(5)), &cancel).await?;
    Ok(account_from_parts(
        "demo",
        "demo-refresh-token".into(),
        MinecraftSession {
            access_token: "demo-access-token".into(),
            expires_at: now() + 24 * 60 * 60,
            uuid: "00000000000000000000000000000001".into(),
            name: "DemoMicrosoft".into(),
            ownership_verified: now(),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{MockServer, Response};
    use std::sync::Mutex;

    const CLIENT_ID: &str = "11111111-2222-3333-4444-555555555555";

    fn cancel_pair() -> (watch::Sender<bool>, SignInCancel) {
        watch::channel(false)
    }

    fn xbox_body(token: &str, uhs: &str) -> String {
        format!(r#"{{"Token":"{token}","DisplayClaims":{{"xui":[{{"uhs":"{uhs}"}}]}}}}"#)
    }

    fn chain_response(path: &str) -> Response {
        match path {
            "/xbl" => Response::json(200, &xbox_body("xbl-token", "uhs-1")),
            "/xsts" => Response::json(200, &xbox_body("xsts-token", "uhs-1")),
            "/launcher/login" => Response::json(200, r#"{"access_token":"mc-access","expires_in":3600}"#),
            path if path.starts_with("/entitlements/license") => Response::json(200, r#"{"items":[{"name":"product_minecraft"}]}"#),
            "/minecraft/profile" => Response::json(200, r#"{"id":"0123456789abcdef0123456789abcdef","name":"PlayerOne"}"#),
            _ => Response::text(404, "not found"),
        }
    }

    async fn chain_session() -> (MockServer, Result<MinecraftSession, AuthError>) {
        let server = MockServer::start(|req| chain_response(&req.path)).await;
        let endpoints = AuthEndpoints::loopback(server.base());
        let result = minecraft_session(&reqwest::Client::new(), &endpoints, "ms-access").await;
        (server, result)
    }

    #[tokio::test]
    async fn minecraft_chain_uses_launcher_login_headers_entitlement_and_profile() {
        let (server, result) = chain_session().await;
        let session = result.expect("chain succeeds");
        assert_eq!(session.access_token, "mc-access");
        assert_eq!(session.name, "PlayerOne");
        assert!(session.ownership_verified > 0);

        let requests = server.requests();
        let xbl = requests.iter().find(|r| r.path == "/xbl").expect("xbl request");
        assert_eq!(xbl.method, "POST");
        assert_eq!(xbl.header("x-xbl-contract-version"), Some("1"));
        assert_eq!(xbl.header("accept"), Some("application/json"));
        let xsts = requests.iter().find(|r| r.path == "/xsts").expect("xsts request");
        assert_eq!(xsts.header("x-xbl-contract-version"), Some("1"));
        let login = requests.iter().find(|r| r.path == "/launcher/login").expect("launcher login");
        assert_eq!(login.json()["platform"], "PC_LAUNCHER");
        assert_eq!(login.json()["xtoken"], "XBL3.0 x=uhs-1;xsts-token");
        assert!(requests.iter().all(|r| r.path != "/authentication/login_with_xbox"));
        assert!(requests.iter().any(|r| r.path.starts_with("/entitlements/license?requestId=")));
    }

    #[tokio::test]
    async fn legacy_minecraft_login_is_only_a_fallback() {
        let server = MockServer::start(|req| {
            if req.path == "/authentication/login_with_xbox" {
                Response::json(200, r#"{"access_token":"legacy-mc","expires_in":3600}"#)
            } else if req.path == "/launcher/login" {
                Response::text(404, "unsupported")
            } else {
                chain_response(&req.path)
            }
        })
        .await;
        let endpoints = AuthEndpoints::loopback(server.base());
        let session = minecraft_session(&reqwest::Client::new(), &endpoints, "ms-access").await.expect("legacy fallback succeeds");
        assert_eq!(session.access_token, "legacy-mc");
        let requests = server.requests();
        let legacy = requests.iter().find(|r| r.path == "/authentication/login_with_xbox").expect("legacy request");
        assert_eq!(legacy.json()["identityToken"], "XBL3.0 x=uhs-1;xsts-token");
    }

    #[tokio::test]
    async fn xsts_error_codes_have_readable_text_redirects_and_bodies() {
        let cases = [
            (2148916233_u64, "doesn't have an Xbox profile", AuthErrorKind::Xsts),
            (2148916234, "terms of use", AuthErrorKind::Xsts),
            (2148916235, "region", AuthErrorKind::Xsts),
            (2148916236, "adult verification", AuthErrorKind::Xsts),
            (2148916237, "additional verification", AuthErrorKind::Xsts),
            (2148916238, "child account", AuthErrorKind::Xsts),
            (2148916227, "suspended or banned", AuthErrorKind::Banned),
        ];
        for (code, snippet, kind) in cases {
            let text = format!(r#"{{"XErr":{code},"Message":"xsts detail","Redirect":"https://xbox.example.test/help"}}"#);
            let err = xsts_error("Xbox authorization", ResponseBody { status: 401, retry_after: None, text: text.clone() });
            assert_eq!(err.kind(), kind, "{code}");
            assert_eq!(err.redirect(), Some("https://xbox.example.test/help"));
            assert_eq!(err.body(), Some(text.as_str()));
            let shown = err.to_string();
            assert!(shown.contains(snippet), "{shown}");
            assert!(shown.contains("https://xbox.example.test/help"), "{shown}");
        }
    }

    #[tokio::test]
    async fn minecraft_403_invalid_app_registration_is_not_the_users_fault() {
        let server = MockServer::start(|req| {
            if req.path == "/launcher/login" {
                Response::json(403, r#"{"error":"invalid_app_registration","errorMessage":"Invalid app registration"}"#)
            } else {
                chain_response(&req.path)
            }
        })
        .await;
        let endpoints = AuthEndpoints::loopback(server.base());
        let err = minecraft_session(&reqwest::Client::new(), &endpoints, "ms-access").await.expect_err("unapproved app fails");
        assert_eq!(err.kind(), AuthErrorKind::AppNotApproved);
        let shown = err.to_string();
        assert!(shown.contains("not been approved by Mojang"), "{shown}");
        assert!(shown.contains("Invalid app registration"), "{shown}");
    }

    #[tokio::test]
    async fn authorization_code_redemption_is_not_retried_on_5xx() {
        let server = MockServer::start(|_| Response::text(503, "busy")).await;
        let endpoints = AuthEndpoints::loopback(server.base());
        let err = redeem_auth_code(&reqwest::Client::new(), &endpoints, CLIENT_ID, "http://localhost:1", "code", "verifier")
            .await
            .expect_err("the outage is reported");
        assert_eq!(err.kind(), AuthErrorKind::ServiceUnavailable);
        assert_eq!(server.requests().len(), 1, "a single-use code is sent once");
    }

    #[test]
    fn accounts_needing_reauth_do_not_open_the_offline_gate() {
        let mut store = AccountStore::default();
        store.upsert(Account {
            uuid: "0123456789abcdef0123456789abcdef".into(),
            name: "PlayerOne".into(),
            kind: AccountKind::Microsoft {
                refresh_token: "r".into(),
                access_token: "a".into(),
                expires_at: now() + 3600,
                client_id: Some(CLIENT_ID.into()),
                ownership_verified: Some(now()),
                needs_reauth: true,
                reauth_reason: Some("revoked".into()),
            },
        });
        assert!(!offline_accounts_allowed_with(&store, false, false));
    }

    #[tokio::test]
    async fn entitlement_and_profile_states_are_distinguished() {
        for (entitlements, profile_status, expected) in [
            (r#"{"items":[]}"#, 200, AuthErrorKind::NoEntitlement),
            (r#"{"items":[{"name":"product_minecraft"}]}"#, 404, AuthErrorKind::NoProfile),
        ] {
            let server = MockServer::start(move |req| {
                if req.path.starts_with("/entitlements/license") {
                    Response::json(200, entitlements)
                } else if req.path == "/minecraft/profile" {
                    Response::text(profile_status, "missing")
                } else {
                    chain_response(&req.path)
                }
            })
            .await;
            let endpoints = AuthEndpoints::loopback(server.base());
            let err = minecraft_session(&reqwest::Client::new(), &endpoints, "ms-access").await.expect_err("state is an error");
            assert_eq!(err.kind(), expected);
        }
    }

    #[tokio::test]
    async fn xsts_user_hash_mismatch_is_rejected() {
        let server = MockServer::start(|req| {
            if req.path == "/xsts" {
                Response::json(200, &xbox_body("xsts-token", "different-uhs"))
            } else {
                chain_response(&req.path)
            }
        })
        .await;
        let endpoints = AuthEndpoints::loopback(server.base());
        let err = minecraft_session(&reqwest::Client::new(), &endpoints, "ms-access").await.expect_err("mismatch fails");
        assert_eq!(err.kind(), AuthErrorKind::Malformed);
        assert!(err.to_string().contains("mismatched user ids"));
    }

    #[tokio::test]
    async fn rate_limit_keeps_retry_after_and_is_not_retried() {
        let server = MockServer::start(|req| {
            if req.path == "/launcher/login" {
                let mut response = Response::json(429, r#"{"error":"too_many_requests","errorMessage":"slow down"}"#);
                response.headers.push(("retry-after".into(), "17".into()));
                response
            } else {
                chain_response(&req.path)
            }
        })
        .await;
        let endpoints = AuthEndpoints::loopback(server.base());
        let err = minecraft_session(&reqwest::Client::new(), &endpoints, "ms-access").await.expect_err("429 fails");
        assert_eq!(err.kind(), AuthErrorKind::RateLimited);
        assert_eq!(err.retry_after(), Some(Duration::from_secs(17)));
        assert_eq!(server.requests().iter().filter(|r| r.path == "/launcher/login").count(), 1);
    }

    #[tokio::test]
    async fn service_unavailable_gets_one_bounded_retry() {
        let failures = Arc::new(Mutex::new(0_usize));
        let failures_handler = failures.clone();
        let server = MockServer::start(move |req| {
            if req.path == "/xbl" {
                let mut failures = failures_handler.lock().expect("failures");
                *failures += 1;
                if *failures == 1 {
                    return Response::text(503, "try later");
                }
            }
            chain_response(&req.path)
        })
        .await;
        let endpoints = AuthEndpoints::loopback(server.base());
        minecraft_session(&reqwest::Client::new(), &endpoints, "ms-access").await.expect("retry succeeds");
        assert_eq!(server.requests().iter().filter(|r| r.path == "/xbl").count(), 2);
    }

    #[tokio::test]
    async fn refresh_token_grant_is_not_retried_on_5xx() {
        let server = MockServer::start(|req| {
            assert_eq!(req.path, "/token");
            Response::text(503, "unavailable")
        })
        .await;
        let endpoints = AuthEndpoints::loopback(server.base());
        let err = refresh_ms_token(&reqwest::Client::new(), &endpoints, CLIENT_ID, "old-refresh").await.expect_err("5xx fails");
        assert_eq!(err.kind(), AuthErrorKind::ServiceUnavailable);
        assert_eq!(server.requests().iter().filter(|r| r.path == "/token").count(), 1);
    }

    #[tokio::test]
    async fn device_code_polling_handles_pending_slow_down_and_success() {
        let polls = Arc::new(Mutex::new(0_usize));
        let poll_state = polls.clone();
        let server = MockServer::start(move |req| match req.path.as_str() {
            "/devicecode" => Response::json(
                200,
                r#"{"user_code":"ABCD-EFGH","device_code":"device-secret","verification_uri":"https://www.microsoft.com/link","expires_in":900,"interval":0,"message":"enter the code"}"#,
            ),
            "/token" => {
                let mut polls = poll_state.lock().expect("polls");
                *polls += 1;
                match *polls {
                    1 => Response::json(400, r#"{"error":"authorization_pending","error_description":"waiting"}"#),
                    2 => Response::json(400, r#"{"error":"slow_down","error_description":"slow down"}"#),
                    3 => Response::json(400, r#"{"error":"authorization_pending"}"#),
                    _ => Response::json(200, r#"{"access_token":"ms-access","refresh_token":"ms-refresh"}"#),
                }
            }
            _ => Response::text(404, "not found"),
        })
        .await;
        let endpoints = AuthEndpoints::loopback(server.base());
        let (_tx, rx) = cancel_pair();
        let mut shown_code = String::new();
        let token = device_ms_token(&reqwest::Client::new(), &endpoints, CLIENT_ID, |code| shown_code = code.user_code.clone(), rx).await.expect("device sign-in succeeds");
        assert_eq!(shown_code, "ABCD-EFGH");
        assert_eq!(token.refresh_token, "ms-refresh");
        assert_eq!(*polls.lock().expect("polls"), 4);
        let device = server.requests().into_iter().find(|r| r.path == "/devicecode").expect("device request");
        assert_eq!(device.form()["scope"], SCOPE);
        assert!(device.form()["scope"].contains("XboxLive.offline_access"));
    }

    #[tokio::test]
    async fn device_code_declined_and_expired_are_distinct() {
        for (wire, expected, snippet) in [
            ("authorization_declined", AuthErrorKind::SignInDeclined, "declined"),
            ("expired_token", AuthErrorKind::SignInExpired, "expired"),
        ] {
            let server = MockServer::start(move |req| match req.path.as_str() {
                "/devicecode" => Response::json(
                    200,
                    r#"{"user_code":"ABCD-EFGH","device_code":"device-secret","verification_uri":"https://www.microsoft.com/link","expires_in":900,"interval":0,"message":"enter the code"}"#,
                ),
                "/token" => Response::json(400, &format!(r#"{{"error":"{wire}","error_description":"device state"}}"#)),
                _ => Response::text(404, "not found"),
            })
            .await;
            let endpoints = AuthEndpoints::loopback(server.base());
            let (_tx, rx) = cancel_pair();
            let err = device_ms_token(&reqwest::Client::new(), &endpoints, CLIENT_ID, |_| {}, rx).await.expect_err("polling state fails");
            assert_eq!(err.kind(), expected, "{wire}");
            assert!(err.to_string().contains(snippet), "{wire}: {err}");
            assert!(err.to_string().contains("device state"), "service detail stays visible: {err}");
        }
    }

    async fn wait_for_opened(opened: &Arc<Mutex<Option<String>>>) -> String {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Some(url) = opened.lock().expect("opened").clone() {
                    return url;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("browser opener called")
    }

    async fn start_browser_test() -> (MockServer, tokio::task::JoinHandle<Result<MsToken, AuthError>>, String, Arc<Mutex<Vec<String>>>, watch::Sender<bool>) {
        let token_requests = Arc::new(Mutex::new(Vec::new()));
        let token_seen = token_requests.clone();
        let server = MockServer::start(move |req| {
            if req.path == "/token" {
                token_seen.lock().expect("token requests").push(req.body.clone());
            }
            Response::json(200, r#"{"access_token":"browser-ms-access","refresh_token":"browser-ms-refresh"}"#)
        })
        .await;
        let endpoints = AuthEndpoints::loopback(server.base());
        let opened = Arc::new(Mutex::new(None::<String>));
        let opened_opener = opened.clone();
        let opener: BrowserOpener = Arc::new(move |url| {
            *opened_opener.lock().expect("opened") = Some(url.to_string());
            Ok(())
        });
        let (tx, rx) = cancel_pair();
        let http = reqwest::Client::new();
        let browser_endpoints = endpoints.clone();
        let task = tokio::spawn(async move { browser_ms_token(&http, &browser_endpoints, CLIENT_ID, rx, opener).await });
        let url = wait_for_opened(&opened).await;
        (server, task, url, token_requests, tx)
    }

    fn authorize_parts(url: &str) -> (String, String) {
        let parsed = reqwest::Url::parse(url).expect("authorize url");
        let params: HashMap<_, _> = parsed.query_pairs().into_owned().collect();
        assert_eq!(params["client_id"], CLIENT_ID);
        assert_eq!(params["scope"], SCOPE);
        assert_eq!(params["code_challenge_method"], "S256");
        assert!(params["code_challenge"].len() >= 43);
        (params["redirect_uri"].clone(), params["state"].clone())
    }

    async fn send_callback(redirect: &str, query: &str) -> String {
        reqwest::Client::new()
            .get(format!("{redirect}/?{query}"))
            .send()
            .await
            .expect("callback response")
            .text()
            .await
            .expect("callback body")
    }

    fn loopback_port(redirect: &str) -> u16 {
        reqwest::Url::parse(redirect).expect("redirect url").port().expect("loopback port")
    }

    async fn assert_loopback_closed(redirect: &str) {
        let port = loopback_port(redirect);
        for _ in 0..50 {
            if tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)).await.is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("loopback listener is still accepting connections");
    }

    async fn write_garbage(redirect: &str) {
        let mut stream = tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, loopback_port(redirect))).await.expect("connect garbage");
        stream.write_all(b"\xff\xfe\x00not-a-valid-http-callback\r\n\r\n").await.expect("write garbage");
        stream.shutdown().await.expect("finish garbage");
    }

    async fn finish_browser_success(task: tokio::task::JoinHandle<Result<MsToken, AuthError>>) -> MsToken {
        task.await.expect("browser task").expect("browser sign-in succeeds")
    }

    #[tokio::test]
    async fn pkce_loopback_success_redeems_code_with_verifier_and_closes_listener() {
        let (server, task, url, token_requests, _tx) = start_browser_test().await;
        let (redirect, state) = authorize_parts(&url);
        let page = send_callback(&redirect, &format!("code=auth-code&state={state}")).await;
        assert!(page.contains("Sign-in finished"), "{page}");
        let token = finish_browser_success(task).await;
        assert_eq!(token.refresh_token, "browser-ms-refresh");
        let request_count = {
            let requests = token_requests.lock().expect("token requests");
            assert_eq!(requests.len(), 1);
            let parsed = reqwest::Url::parse(&format!("http://loopback/?{}", requests[0])).expect("form");
            let form: HashMap<_, _> = parsed.query_pairs().into_owned().collect();
            assert_eq!(form["grant_type"], "authorization_code");
            assert_eq!(form["code"], "auth-code");
            assert_eq!(form["code_verifier"].len(), 43);
            requests.len()
        };
        assert_eq!(request_count, 1);
        assert!(server.requests().iter().any(|r| r.path == "/token"));
        assert_loopback_closed(&redirect).await;
    }

    #[tokio::test]
    async fn pkce_loopback_wrong_state_recovers_for_the_real_callback() {
        let (_server, task, url, token_requests, _tx) = start_browser_test().await;
        let (redirect, state) = authorize_parts(&url);
        let page = send_callback(&redirect, "code=wrong-code&state=wrong-state").await;
        assert!(page.contains("Waiting for sign-in"), "{page}");
        let page = send_callback(&redirect, &format!("code=auth-code&state={state}")).await;
        assert!(page.contains("Sign-in finished"), "{page}");
        let token = finish_browser_success(task).await;
        assert_eq!(token.refresh_token, "browser-ms-refresh");
        assert_eq!(token_requests.lock().expect("token requests").len(), 1);
    }

    #[tokio::test]
    async fn pkce_loopback_error_before_matching_state_does_not_abort() {
        let (_server, task, url, token_requests, _tx) = start_browser_test().await;
        let (redirect, state) = authorize_parts(&url);
        for query in ["error=access_denied&error_description=stray", "error=access_denied&state=wrong-state"] {
            let page = send_callback(&redirect, query).await;
            assert!(page.contains("Waiting for sign-in"), "{query}: {page}");
        }
        send_callback(&redirect, &format!("code=auth-code&state={state}")).await;
        let token = finish_browser_success(task).await;
        assert_eq!(token.refresh_token, "browser-ms-refresh");
        assert_eq!(token_requests.lock().expect("token requests").len(), 1);
    }

    #[tokio::test]
    async fn pkce_loopback_garbage_input_does_not_abort() {
        let (_server, task, url, token_requests, _tx) = start_browser_test().await;
        let (redirect, state) = authorize_parts(&url);
        write_garbage(&redirect).await;
        send_callback(&redirect, &format!("code=auth-code&state={state}")).await;
        let token = finish_browser_success(task).await;
        assert_eq!(token.refresh_token, "browser-ms-refresh");
        assert_eq!(token_requests.lock().expect("token requests").len(), 1);
    }

    #[tokio::test]
    async fn pkce_loopback_cancellation_stops_listener() {
        let (_server, task, url, token_requests, tx) = start_browser_test().await;
        let (redirect, _state) = authorize_parts(&url);
        tx.send(true).expect("send cancel");
        let err = task.await.expect("browser task").expect_err("cancelled");
        assert_eq!(err.kind(), AuthErrorKind::Cancelled);
        assert!(token_requests.lock().expect("token requests").is_empty());
        assert_loopback_closed(&redirect).await;
    }

    #[tokio::test]
    async fn sign_in_cancellation_stops_the_race() {
        let server = MockServer::start(move |req| match req.path.as_str() {
            "/devicecode" => Response::json(
                200,
                r#"{"user_code":"CANCEL-CODE","device_code":"device-secret","verification_uri":"https://www.microsoft.com/link","expires_in":900,"interval":0,"message":"enter the code"}"#,
            ),
            "/token" => Response::json(400, r#"{"error":"authorization_pending"}"#),
            _ => Response::text(404, "not found"),
        })
        .await;
        let endpoints = AuthEndpoints::loopback(server.base());
        let opener: BrowserOpener = Arc::new(|_| Ok(()));
        let (tx, rx) = cancel_pair();
        let http = reqwest::Client::new();
        let task = tokio::spawn(async move { sign_in(&http, &endpoints, CLIENT_ID, |_| {}, rx, opener).await });
        tokio::time::timeout(Duration::from_secs(3), async {
            while !server.requests().iter().any(|r| r.path == "/devicecode") {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("device code requested");
        tx.send(true).expect("send cancel");
        let err = tokio::time::timeout(Duration::from_secs(3), task).await.expect("sign-in stops promptly").expect("sign-in task").expect_err("cancelled");
        assert_eq!(err.kind(), AuthErrorKind::Cancelled);
    }

    #[tokio::test]
    async fn sign_in_races_device_success_and_stores_client_and_ownership() {
        let polls = Arc::new(Mutex::new(0_usize));
        let poll_state = polls.clone();
        let server = MockServer::start(move |req| match req.path.as_str() {
            "/devicecode" => Response::json(
                200,
                r#"{"user_code":"RACE-CODE","device_code":"device-secret","verification_uri":"https://www.microsoft.com/link","expires_in":900,"interval":0,"message":"enter the code"}"#,
            ),
            "/token" => {
                *poll_state.lock().expect("polls") += 1;
                Response::json(200, r#"{"access_token":"ms-access","refresh_token":"ms-refresh"}"#)
            }
            _ => chain_response(&req.path),
        })
        .await;
        let endpoints = AuthEndpoints::loopback(server.base());
        let opener: BrowserOpener = Arc::new(|_| Ok(()));
        let (_tx, rx) = cancel_pair();
        let mut user_code = String::new();
        let account = sign_in(&reqwest::Client::new(), &endpoints, CLIENT_ID, |prompt| {
            let LoginPrompt::Device(code) = prompt else { panic!("the configured-application flow prompts with a device code") };
            user_code = code.user_code.clone();
        }, rx, opener)
        .await
        .expect("sign-in succeeds");
        assert_eq!(user_code, "RACE-CODE");
        assert_eq!(account.name, "PlayerOne");
        assert!(account.verified_ownership());
        let ms = account.microsoft().expect("microsoft account");
        assert_eq!(ms.client_id.as_deref(), Some(CLIENT_ID));
        assert_eq!(ms.refresh_token, "ms-refresh");
        assert!(!ms.needs_reauth);
    }

    fn microsoft_account(verified: Option<u64>, client_id: Option<&str>) -> Account {
        Account {
            uuid: "uuid".into(),
            name: "Player".into(),
            kind: AccountKind::Microsoft {
                refresh_token: "refresh".into(),
                access_token: "access".into(),
                expires_at: now() + 3600,
                client_id: client_id.map(str::to_string),
                ownership_verified: verified,
                needs_reauth: false,
                reauth_reason: None,
            },
        }
    }

    #[tokio::test]
    async fn account_store_lock_excludes_a_second_writer() {
        let root = std::env::temp_dir().join(format!("ferro-account-lock-{}", uuid::Uuid::new_v4().simple()));
        let paths = crate::paths::Paths::resolve(Some(root.clone())).unwrap();
        let first = lock_account_store(&paths).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(100), lock_account_store(&paths)).await.is_err(), "the second open waits while the first is held");
        drop(first);
        let second = tokio::time::timeout(Duration::from_secs(2), lock_account_store(&paths)).await.expect("lock is released").unwrap();
        drop(second);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn account_store_read_errors_do_not_look_like_an_empty_store() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = std::env::temp_dir().join(format!("ferro-account-read-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).unwrap();
        let paths = crate::paths::Paths { root: root.clone() };
        let mut store = AccountStore::default();
        store.upsert(offline("Dev"));
        store.save(&paths).unwrap();

        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(paths.accounts()).unwrap();
        assert!(AccountStore::load(&paths).is_err(), "a transient read failure must propagate rather than masquerade as no accounts");
        drop(held);
        assert_eq!(AccountStore::load(&paths).unwrap().accounts.len(), 1, "the original store was not overwritten");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// POSIX twin of the Windows share-mode version: an unreadable store file stands in for the transient read
    /// failure Windows expresses as a sharing violation.
    #[cfg(unix)]
    #[test]
    fn account_store_read_errors_do_not_look_like_an_empty_store() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("ferro-account-read-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).unwrap();
        let paths = crate::paths::Paths { root: root.clone() };
        let mut store = AccountStore::default();
        store.upsert(offline("Dev"));
        store.save(&paths).unwrap();

        std::fs::set_permissions(paths.accounts(), std::fs::Permissions::from_mode(0o000)).unwrap();
        assert!(AccountStore::load(&paths).is_err(), "a transient read failure must propagate rather than masquerade as no accounts");
        std::fs::set_permissions(paths.accounts(), std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(AccountStore::load(&paths).unwrap().accounts.len(), 1, "the original store was not overwritten");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_microsoft_account_shape_still_loads() {
        let account: Account = serde_json::from_str(
            r#"{"uuid":"legacy-uuid","name":"LegacyPlayer","kind":{"kind":"microsoft","refresh_token":"refresh","access_token":"access","expires_at":1}}"#,
        )
        .expect("old account shape migrates");
        let ms = account.microsoft().expect("microsoft account");
        assert_eq!(ms.client_id, None);
        assert_eq!(ms.ownership_verified, None);
        assert!(!ms.needs_reauth);
        assert!(account.verified_ownership(), "the old flow only completed after a Minecraft Java profile existed");
    }

    #[test]
    fn offline_accounts_require_a_current_verified_microsoft_account() {
        let mut store = AccountStore::default();
        assert!(!offline_accounts_allowed_with(&store, false, false));
        store.accounts.push(offline("Dev"));
        assert!(!offline_accounts_allowed_with(&store, false, false));
        store.accounts.push(microsoft_account(None, Some(CLIENT_ID)));
        assert!(!offline_accounts_allowed_with(&store, false, false), "an unverified Microsoft account is not enough");
        store.accounts[1] = microsoft_account(Some(now()), Some(CLIENT_ID));
        assert!(offline_accounts_allowed_with(&store, false, false));
        store.accounts[1] = microsoft_account(None, None);
        assert!(offline_accounts_allowed_with(&store, false, false), "legacy accounts only existed after profile verification");
        store.accounts[1] = microsoft_account(Some(now()), Some("demo"));
        assert!(!offline_accounts_allowed_with(&store, false, false), "a demo sign-in is not proof outside demo mode");
        assert!(offline_accounts_allowed_with(&AccountStore::default(), true, false), "demo mode is unchanged");
        assert!(offline_accounts_allowed_with(&AccountStore::default(), false, true), "compile-time development override");
    }
}
