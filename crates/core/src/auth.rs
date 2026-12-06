//! Microsoft account sign-in (device code flow) and the Xbox Live → XSTS → Minecraft token chain.
//! Accounts are stored DPAPI-encrypted, so only the current Windows user can read the tokens.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::paths::Paths;

const MS_DEVICE_CODE: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0/devicecode";
const MS_TOKEN: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0/token";
const XBL_AUTH: &str = "https://user.auth.xboxlive.com/user/authenticate";
const XSTS_AUTH: &str = "https://xsts.auth.xboxlive.com/xsts/authorize";
const MC_LOGIN: &str = "https://api.minecraftservices.com/authentication/login_with_xbox";
const MC_PROFILE: &str = "https://api.minecraftservices.com/minecraft/profile";
const SCOPE: &str = "XboxLive.signin offline_access";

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
    Microsoft { refresh_token: String, access_token: String, expires_at: u64 },
    /// Local development only: no token, so online servers and Realms reject it.
    Offline,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct AccountStore {
    pub accounts: Vec<Account>,
    pub default: Option<String>,
}

impl AccountStore {
    pub fn load(paths: &Paths) -> Result<Self> {
        let Ok(bytes) = std::fs::read(paths.accounts()) else { return Ok(Self::default()) };
        let plain = crate::win::unprotect(&bytes)?;
        Ok(serde_json::from_slice(&plain)?)
    }

    pub fn save(&self, paths: &Paths) -> Result<()> {
        std::fs::create_dir_all(&paths.root)?;
        let bytes = crate::win::protect(&serde_json::to_vec(self)?)?;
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

/// Values substituted into the game's `${auth_*}` arguments.
#[derive(Debug, Clone)]
pub struct LaunchAuth {
    pub name: String,
    pub uuid: String,
    pub access_token: String,
    pub user_type: &'static str,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DeviceCode {
    pub user_code: String,
    pub device_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
    pub message: String,
}

#[derive(Deserialize)]
struct MsToken {
    access_token: String,
    refresh_token: String,
}

#[derive(Deserialize)]
struct MsError {
    error: String,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

pub fn offline(name: &str) -> Account {
    Account { uuid: uuid::Uuid::new_v4().simple().to_string(), name: name.to_string(), kind: AccountKind::Offline }
}

/// Runs the device code flow. `on_code` is called once with the code the user must enter.
pub async fn login_microsoft(http: &reqwest::Client, client_id: &str, on_code: impl FnOnce(&DeviceCode)) -> Result<Account> {
    let code: DeviceCode = http
        .post(MS_DEVICE_CODE)
        .form(&[("client_id", client_id), ("scope", SCOPE)])
        .send()
        .await?
        .error_for_status()
        .context("requesting device code (is the Azure client id valid?)")?
        .json()
        .await?;
    on_code(&code);

    let deadline = now() + code.expires_in;
    let mut interval = code.interval.max(1);
    let token = loop {
        tokio::time::sleep(Duration::from_secs(interval)).await;
        if now() > deadline {
            bail!("sign-in code expired");
        }
        let resp = http
            .post(MS_TOKEN)
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("client_id", client_id),
                ("device_code", &code.device_code),
            ])
            .send()
            .await?;
        if resp.status().is_success() {
            break resp.json::<MsToken>().await?;
        }
        match resp.json::<MsError>().await?.error.as_str() {
            "authorization_pending" => {}
            "slow_down" => interval += 5,
            "authorization_declined" => bail!("sign-in was declined"),
            "expired_token" => bail!("sign-in code expired"),
            other => bail!("Microsoft sign-in failed: {other}"),
        }
    };
    account_from_ms_token(http, token).await
}

async fn refresh(http: &reqwest::Client, client_id: &str, refresh_token: &str) -> Result<Account> {
    let token: MsToken = http
        .post(MS_TOKEN)
        .form(&[("grant_type", "refresh_token"), ("client_id", client_id), ("refresh_token", refresh_token), ("scope", SCOPE)])
        .send()
        .await?
        .error_for_status()
        .context("refreshing Microsoft token; sign in again")?
        .json()
        .await?;
    account_from_ms_token(http, token).await
}

async fn account_from_ms_token(http: &reqwest::Client, ms: MsToken) -> Result<Account> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct XboxToken {
        token: String,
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

    let xbl: XboxToken = http
        .post(XBL_AUTH)
        .json(&json!({
            "Properties": { "AuthMethod": "RPS", "SiteName": "user.auth.xboxlive.com", "RpsTicket": format!("d={}", ms.access_token) },
            "RelyingParty": "http://auth.xboxlive.com",
            "TokenType": "JWT"
        }))
        .send()
        .await?
        .error_for_status()
        .context("Xbox Live authentication")?
        .json()
        .await?;

    let resp = http
        .post(XSTS_AUTH)
        .json(&json!({
            "Properties": { "SandboxId": "RETAIL", "UserTokens": [xbl.token] },
            "RelyingParty": "rp://api.minecraftservices.com/",
            "TokenType": "JWT"
        }))
        .send()
        .await?;
    if resp.status().as_u16() == 401 {
        let body: serde_json::Value = resp.json().await.unwrap_or_default();
        bail!(match body["XErr"].as_u64() {
            Some(2148916233) => "this Microsoft account has no Xbox profile; create one at xbox.com first",
            Some(2148916235) => "Xbox Live is not available in your region",
            Some(2148916238) => "child accounts must be added to a Microsoft family first",
            _ => "Xbox (XSTS) authorization was refused",
        });
    }
    let xsts: XboxToken = resp.error_for_status()?.json().await?;
    let uhs = &xsts.display_claims.xui.first().context("XSTS response had no user hash")?.uhs;

    let mc: McLogin = http
        .post(MC_LOGIN)
        .json(&json!({ "identityToken": format!("XBL3.0 x={uhs};{}", xsts.token) }))
        .send()
        .await?
        .error_for_status()
        .context("Minecraft services login (new Azure apps must be approved by Mojang)")?
        .json()
        .await?;

    let resp = http.get(MC_PROFILE).bearer_auth(&mc.access_token).send().await?;
    if resp.status().as_u16() == 404 {
        bail!("this account does not own Minecraft: Java Edition");
    }
    let profile: Profile = resp.error_for_status()?.json().await?;

    Ok(Account {
        uuid: profile.id,
        name: profile.name,
        kind: AccountKind::Microsoft {
            refresh_token: ms.refresh_token,
            access_token: mc.access_token,
            expires_at: now() + mc.expires_in,
        },
    })
}

/// Produces launch credentials, refreshing the Minecraft token if it expires within five minutes.
/// Returns `true` when the account changed and must be saved.
pub async fn launch_auth(http: &reqwest::Client, client_id: Option<&str>, account: &mut Account) -> Result<(LaunchAuth, bool)> {
    let mut changed = false;
    if let AccountKind::Microsoft { refresh_token, expires_at, .. } = &account.kind
        && *expires_at < now() + 300 {
            let client_id = client_id.context("Microsoft client id is not configured")?;
            *account = refresh(http, client_id, refresh_token).await?;
            changed = true;
        }
    let (access_token, user_type) = match &account.kind {
        AccountKind::Microsoft { access_token, .. } => (access_token.clone(), "msa"),
        AccountKind::Offline => ("0".to_string(), "legacy"),
    };
    Ok((LaunchAuth { name: account.name.clone(), uuid: account.uuid.clone(), access_token, user_type }, changed))
}
