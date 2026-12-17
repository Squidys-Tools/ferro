//! Parallel, hash-verified downloads. Files are written to `<name>.part` and renamed only after verification,
//! so an interrupted run never leaves a corrupt file behind and the next run can resume the partial download.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use futures_util::{StreamExt, TryStreamExt, stream};
use reqwest::header::{ACCEPT_ENCODING, CONTENT_RANGE, RANGE, RETRY_AFTER};
use sha1::{Digest, Sha1};
use sha2::Sha512;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

#[derive(Debug, Clone)]
pub struct Download {
    pub url: String,
    pub path: PathBuf,
    pub sha1: Option<String>,
    pub sha512: Option<String>,
    pub size: Option<u64>,
    pub max_size: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verify {
    /// Trust files that exist with the expected size. Cheap enough to run on every launch.
    Size,
    /// Re-hash every existing file. When a file has no embedded checksum and its published
    /// checksum can't be fetched, a cached copy is kept on its size check (with a warning).
    Hash,
    /// Explicit user-requested verification: like `Hash`, but a cached file that can't be checked
    /// against a checksum because its published one couldn't be fetched is an error, not a pass.
    Strict,
}

pub type ProgressFn = Arc<dyn Fn(&str, u64, u64) + Send + Sync>;

const RETRY_ATTEMPTS: usize = 4;
const RETRY_BASE_DELAY: Duration = Duration::from_millis(400);
const RETRY_MAX_DELAY: Duration = Duration::from_secs(8);
const RETRY_AFTER_CAP: Duration = Duration::from_secs(60);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);
const STALL_TIMEOUT: Duration = Duration::from_secs(30);
const METADATA_MAX_BYTES: u64 = 16 * 1024 * 1024;
const SIDECAR_TIMEOUT: Duration = Duration::from_secs(5);
const NEGATIVE_MAVEN_HASH_TTL: Duration = Duration::from_secs(60 * 60);
const MAVEN_HASH_HOSTS: &[&str] = &[
    "libraries.minecraft.net",
    "maven.fabricmc.net",
    "maven.neoforged.net",
    "maven.minecraftforge.net",
    "maven.quiltmc.org",
];

#[derive(Clone, Copy)]
struct RetryPolicy {
    attempts: usize,
    base_delay: Duration,
    max_delay: Duration,
    response_timeout: Duration,
    stall_timeout: Duration,
    offline_probe: OfflineProbe,
}

const DEFAULT_POLICY: RetryPolicy = RetryPolicy {
    attempts: RETRY_ATTEMPTS,
    base_delay: RETRY_BASE_DELAY,
    max_delay: RETRY_MAX_DELAY,
    response_timeout: RESPONSE_TIMEOUT,
    stall_timeout: STALL_TIMEOUT,
    offline_probe: OfflineProbe::System,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum OfflineProbe {
    System,
    #[cfg(test)]
    Never,
    #[cfg(test)]
    Always,
}

impl OfflineProbe {
    fn offline(self) -> bool {
        match self {
            OfflineProbe::System => system_offline(),
            #[cfg(test)]
            OfflineProbe::Never => false,
            #[cfg(test)]
            OfflineProbe::Always => true,
        }
    }
}

#[cfg(windows)]
fn network_hint_offline() -> bool {
    use windows_sys::Win32::NetworkManagement::IpHelper::GetNetworkConnectivityHint;
    use windows_sys::Win32::Networking::WinSock::{
        NL_NETWORK_CONNECTIVITY_HINT, NetworkConnectivityLevelHintHidden,
        NetworkConnectivityLevelHintLocalAccess, NetworkConnectivityLevelHintNone,
    };

    let mut hint = NL_NETWORK_CONNECTIVITY_HINT::default();
    if unsafe { GetNetworkConnectivityHint(&mut hint) } != 0 {
        return false;
    }
    let level = hint.ConnectivityLevel;
    level == NetworkConnectivityLevelHintNone
        || level == NetworkConnectivityLevelHintLocalAccess
        || level == NetworkConnectivityLevelHintHidden
}

#[cfg(not(windows))]
fn network_hint_offline() -> bool {
    false
}

fn system_offline() -> bool {
    static CACHE: std::sync::Mutex<Option<(Instant, bool)>> = std::sync::Mutex::new(None);
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((checked, offline)) = *cache
        && checked.elapsed() < Duration::from_secs(2)
    {
        return offline;
    }
    let offline = network_hint_offline();
    *cache = Some((Instant::now(), offline));
    offline
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FailureKind {
    Transient,
    Permanent,
    Offline,
    Restart,
}

#[derive(Debug)]
struct AttemptFailure {
    error: anyhow::Error,
    kind: FailureKind,
    retry_after: Option<Duration>,
    status: Option<reqwest::StatusCode>,
    advice: &'static str,
}

impl AttemptFailure {
    fn transient(error: anyhow::Error) -> Self {
        Self {
            error,
            kind: FailureKind::Transient,
            retry_after: None,
            status: None,
            advice: "Check your internet connection and try again; partial downloads resume automatically.",
        }
    }

    fn permanent(error: anyhow::Error) -> Self {
        Self {
            error,
            kind: FailureKind::Permanent,
            retry_after: None,
            status: None,
            advice: "Try again; if it keeps failing, the source file or the local data folder needs attention.",
        }
    }

    fn offline() -> Self {
        Self {
            error: anyhow!("you appear to be offline"),
            kind: FailureKind::Offline,
            retry_after: None,
            status: None,
            advice: "Connect to the internet, then try again.",
        }
    }

    fn restart(error: anyhow::Error) -> Self {
        Self {
            error,
            kind: FailureKind::Restart,
            retry_after: None,
            status: None,
            advice: "Try again; the partial download was discarded.",
        }
    }
}

pub fn client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .user_agent(crate::USER_AGENT)
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(STALL_TIMEOUT)
        .pool_max_idle_per_host(64)
}

pub fn client() -> reqwest::Client {
    client_builder().build().expect("http client")
}

fn parse_retry_after_value(value: &str, now: SystemTime) -> Option<Duration> {
    let value = value.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds).min(RETRY_AFTER_CAP));
    }
    let date = httpdate::parse_http_date(value).ok()?;
    Some(
        date.duration_since(now)
            .unwrap_or_default()
            .min(RETRY_AFTER_CAP),
    )
}

fn parse_retry_after(response: &reqwest::Response) -> Option<Duration> {
    let value = response.headers().get(RETRY_AFTER)?.to_str().ok()?;
    parse_retry_after_value(value, SystemTime::now())
}

fn status_failure(response: &reqwest::Response) -> AttemptFailure {
    let status = response.status();
    let retry = status == reqwest::StatusCode::REQUEST_TIMEOUT
        || status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status.is_server_error();
    let mut failure = if retry {
        AttemptFailure::transient(anyhow!("the server returned {status}"))
    } else {
        AttemptFailure::permanent(anyhow!("the server returned {status}"))
    };
    failure.retry_after = parse_retry_after(response);
    failure.status = Some(status);
    if !retry {
        failure.advice =
            "The file may have moved or been removed; try again later or update the launcher.";
    }
    failure
}

fn classify_reqwest_error(error: reqwest::Error, policy: RetryPolicy) -> AttemptFailure {
    let connect_or_dns = error.is_connect() || error.is_dns();
    let timeout = error.is_timeout();
    let interrupted = error.is_body() || error.is_decode();
    let connection_failure = connect_or_dns || timeout || error.is_request() || error.is_body();
    if connection_failure && policy.offline_probe.offline() {
        return AttemptFailure::offline();
    }
    let url = error.url().map(|url| redacted_url(url.as_str()));
    let error = error.without_url();
    let transient = connection_failure || interrupted;
    let reason = if timeout {
        "the connection timed out".to_string()
    } else if connect_or_dns {
        "the server could not be reached".to_string()
    } else if interrupted {
        "the connection was interrupted".to_string()
    } else {
        "the request failed".to_string()
    };
    let failure = match url {
        Some(url) => anyhow!("{reason} for {url}: {error}"),
        None => anyhow!("{reason}: {error}"),
    };
    if transient {
        AttemptFailure::transient(failure)
    } else {
        AttemptFailure::permanent(failure)
    }
}

async fn send_request(
    request: reqwest::RequestBuilder,
    policy: RetryPolicy,
) -> std::result::Result<reqwest::Response, AttemptFailure> {
    match tokio::time::timeout(policy.response_timeout, request.send()).await {
        Ok(Ok(response)) => Ok(response),
        Ok(Err(error)) => Err(classify_reqwest_error(error, policy)),
        Err(_) => {
            if policy.offline_probe.offline() {
                Err(AttemptFailure::offline())
            } else {
                Err(AttemptFailure::transient(anyhow!(
                    "the server did not respond within {} seconds",
                    policy.response_timeout.as_secs()
                )))
            }
        }
    }
}

async fn retry<T, F, Fut>(
    policy: RetryPolicy,
    mut operation: F,
) -> std::result::Result<T, AttemptFailure>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = std::result::Result<T, AttemptFailure>>,
{
    let attempts = policy.attempts.max(1);
    let mut retries_used = 0usize;
    loop {
        match operation().await {
            Ok(value) => return Ok(value),
            Err(failure) => {
                let can_retry =
                    failure.kind == FailureKind::Transient && retries_used + 1 < attempts;
                if !can_retry {
                    return Err(failure);
                }
                let delay = backoff_delay(policy, retries_used, failure.retry_after);
                retries_used += 1;
                tokio::time::sleep(delay).await;
            }
        }
    }
}

fn backoff_delay(
    policy: RetryPolicy,
    retry_index: usize,
    retry_after: Option<Duration>,
) -> Duration {
    let factor = 1u32
        .checked_shl(retry_index.min(16) as u32)
        .unwrap_or(1 << 16);
    let uncapped = policy.base_delay.saturating_mul(factor);
    let exponential = uncapped.min(policy.max_delay);
    let half = exponential / 2;
    let span_ms = (exponential - half).as_millis().max(1) as u64;
    let jitter = Duration::from_millis(jitter_seed() % (span_ms + 1));
    let mut delay = half + jitter;
    if let Some(after) = retry_after {
        delay = delay.max(after.min(RETRY_AFTER_CAP));
    }
    delay
}

fn jitter_seed() -> u64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    now.as_secs().rotate_left(21)
        ^ u64::from(now.subsec_nanos())
        ^ u64::from(std::process::id()).rotate_left(7)
}

async fn read_body(
    mut response: reqwest::Response,
    policy: RetryPolicy,
    max_bytes: Option<u64>,
) -> std::result::Result<Vec<u8>, AttemptFailure> {
    let mut bytes = Vec::new();
    if let Some(len) = response.content_length() {
        bytes.reserve(len.min(max_bytes.unwrap_or(len)).min(1024 * 1024) as usize);
    }
    loop {
        let chunk = match tokio::time::timeout(policy.stall_timeout, response.chunk()).await {
            Ok(chunk) => chunk,
            Err(_) => {
                return Err(AttemptFailure::transient(anyhow!(
                    "the connection stalled for {} seconds",
                    policy.stall_timeout.as_secs()
                )));
            }
        };
        let Some(chunk) = chunk.map_err(|error| classify_reqwest_error(error, policy))? else {
            break;
        };
        if let Some(max) = max_bytes
            && bytes.len() as u64 + chunk.len() as u64 > max
        {
            return Err(AttemptFailure::permanent(anyhow!(
                "the response is larger than {max} bytes"
            )));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn request_bytes_with_policy<F>(
    policy: RetryPolicy,
    build: F,
    max_bytes: Option<u64>,
) -> std::result::Result<Vec<u8>, AttemptFailure>
where
    F: FnMut() -> reqwest::RequestBuilder,
{
    let build = Arc::new(std::sync::Mutex::new(build));
    retry(policy, move || {
        let build = Arc::clone(&build);
        async move {
            let request = {
                let mut build = build
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                (build)()
            };
            let response = send_request(request, policy).await?;
            if !response.status().is_success() {
                return Err(status_failure(&response));
            }
            read_body(response, policy, max_bytes).await
        }
    })
    .await
}

pub(crate) fn redacted_url(url: &str) -> String {
    let Ok(mut parsed) = reqwest::Url::parse(url) else {
        return "invalid URL".to_string();
    };
    parsed.set_query(None);
    parsed.set_fragment(None);
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    parsed.to_string()
}

fn url_host(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| "unknown host".to_string())
}

fn url_origin_key(url: &str) -> String {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return "unknown origin".to_string();
    };
    let host = parsed.host_str().unwrap_or("unknown host");
    if let Some(port) = parsed.port_or_known_default() {
        format!("{}://{host}:{port}", parsed.scheme())
    } else {
        format!("{}://{host}", parsed.scheme())
    }
}

#[derive(Default)]
struct OriginOfflineTracker {
    failed: std::sync::Mutex<HashSet<String>>,
}

impl OriginOfflineTracker {
    fn is_failed(&self, url: &str) -> bool {
        self.failed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(&url_origin_key(url))
    }

    fn note_failure(&self, url: &str, failure: &AttemptFailure) {
        if failure.kind != FailureKind::Offline {
            return;
        }
        self.failed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(url_origin_key(url));
    }
}

fn url_file_name(url: &str) -> Option<String> {
    reqwest::Url::parse(url)
        .ok()?
        .path_segments()?
        .rfind(|part| !part.is_empty())
        .map(str::to_string)
}

fn failure_for_url(url: &str, failure: AttemptFailure) -> anyhow::Error {
    let name = url_file_name(url).unwrap_or_else(|| "file".to_string());
    let cause = format!("{:#}", failure.error);
    anyhow!(
        "could not download `{name}` from `{}`: {cause}. {}",
        url_host(url),
        failure.advice
    )
}

fn failure_for_download(d: &Download, failure: AttemptFailure) -> anyhow::Error {
    let name = url_file_name(&d.url)
        .or_else(|| d.path.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "file".to_string());
    let cause = format!("{:#}", failure.error);
    anyhow!(
        "could not download `{name}` from `{}`: {cause}. {}",
        url_host(&d.url),
        failure.advice
    )
}

async fn bytes_for_url<F>(url: &str, build: F, max_bytes: Option<u64>) -> Result<Vec<u8>>
where
    F: FnMut() -> reqwest::RequestBuilder,
{
    request_bytes_with_policy(DEFAULT_POLICY, build, max_bytes)
        .await
        .map_err(|failure| failure_for_url(url, failure))
}

pub async fn get_json<T: serde::de::DeserializeOwned>(
    http: &reqwest::Client,
    url: &str,
) -> Result<T> {
    let bytes = bytes_for_url(url, || http.get(url), Some(METADATA_MAX_BYTES)).await?;
    serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", redacted_url(url)))
}

pub async fn get_json_sha1<T: serde::de::DeserializeOwned>(
    http: &reqwest::Client,
    url: &str,
    sha1: &str,
) -> Result<T> {
    let bytes = bytes_for_url(url, || http.get(url), Some(METADATA_MAX_BYTES)).await?;
    let actual = hex::encode(Sha1::digest(&bytes));
    if !actual.eq_ignore_ascii_case(sha1) {
        let name = url_file_name(url).unwrap_or_else(|| "metadata".to_string());
        anyhow::bail!(
            "could not download `{name}` from `{}`: hash mismatch: expected {sha1}, got {actual}. Try again; if it keeps failing, the source file does not match its published checksum.",
            url_host(url)
        );
    }
    serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", redacted_url(url)))
}

pub async fn get_json_query<T, Q>(http: &reqwest::Client, url: &str, query: &Q) -> Result<T>
where
    T: serde::de::DeserializeOwned,
    Q: serde::Serialize + ?Sized,
{
    let bytes = bytes_for_url(url, || http.get(url).query(query), Some(METADATA_MAX_BYTES)).await?;
    serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", redacted_url(url)))
}

pub async fn post_json<T, B>(http: &reqwest::Client, url: &str, body: &B) -> Result<T>
where
    T: serde::de::DeserializeOwned,
    B: serde::Serialize + ?Sized,
{
    let bytes = bytes_for_url(url, || http.post(url).json(body), Some(METADATA_MAX_BYTES)).await?;
    serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", redacted_url(url)))
}

/// JSON from a request the caller builds (for headers such as an API key), with the usual retries, size cap and
/// redacted errors. `url` is only used for error messages.
pub(crate) async fn json_with<T, F>(url: &str, build: F) -> Result<T>
where
    T: serde::de::DeserializeOwned,
    F: FnMut() -> reqwest::RequestBuilder,
{
    let bytes = bytes_for_url(url, build, Some(METADATA_MAX_BYTES)).await?;
    serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", redacted_url(url)))
}

async fn text_with_policy(
    http: &reqwest::Client,
    url: &str,
    policy: RetryPolicy,
) -> std::result::Result<String, AttemptFailure> {
    let bytes =
        request_bytes_with_policy(policy, || http.get(url), Some(METADATA_MAX_BYTES)).await?;
    String::from_utf8(bytes).map_err(|error| {
        AttemptFailure::permanent(anyhow!("the response was not valid UTF-8: {error}"))
    })
}

pub async fn get_text(http: &reqwest::Client, url: &str) -> Result<String> {
    text_with_policy(http, url, DEFAULT_POLICY)
        .await
        .map_err(|failure| failure_for_url(url, failure))
}

/// Ensures every file in `items` is present, downloading the missing ones `concurrency` at a time.
pub async fn ensure_all(
    http: &reqwest::Client,
    stage: &str,
    items: Vec<Download>,
    verify: Verify,
    concurrency: usize,
    progress: &ProgressFn,
) -> Result<()> {
    ensure_all_with_policy(
        http,
        stage,
        items,
        verify,
        concurrency,
        progress,
        DEFAULT_POLICY,
    )
    .await
}

async fn ensure_all_with_policy(
    http: &reqwest::Client,
    stage: &str,
    items: Vec<Download>,
    verify: Verify,
    concurrency: usize,
    progress: &ProgressFn,
    policy: RetryPolicy,
) -> Result<()> {
    let mut seen = HashSet::new();
    let items: Vec<_> = items
        .into_iter()
        .filter(|d| seen.insert(d.path.clone()))
        .collect();
    let initial = tokio::task::spawn_blocking(move || {
        items
            .into_iter()
            .map(|d| {
                let size_present = is_present(&d, Verify::Size);
                (d, size_present)
            })
            .collect::<Vec<_>>()
    })
    .await?;
    let offline_origins = OriginOfflineTracker::default();
    let resolved = stream::iter(initial)
        .map(|(mut d, size_present)| {
            let offline_origins = &offline_origins;
            async move {
                let needs_sidecar = d.sha1.is_none()
                    && d.sha512.is_none()
                    && maven_hash_url(&d.url).is_some()
                    && (verify != Verify::Size || !size_present);
                let resolution = if !needs_sidecar {
                    Ok(())
                } else if offline_origins.is_failed(&d.url) {
                    Err(AttemptFailure::offline())
                } else {
                    let resolution = fill_maven_hash(http, &mut d, policy, verify).await;
                    if let Err(failure) = &resolution {
                        offline_origins.note_failure(&d.url, failure);
                    }
                    resolution
                };
                (d, resolution)
            }
        })
        .buffer_unordered(concurrency.max(1))
        .collect::<Vec<_>>()
        .await;
    let checked = tokio::task::spawn_blocking(move || {
        resolved
            .into_iter()
            .map(|(d, resolution)| {
                let present = is_present(&d, verify);
                (d, resolution, present)
            })
            .collect::<Vec<_>>()
    })
    .await?;
    let mut missing = Vec::new();
    for (d, resolution, present) in checked {
        if let Err(failure) = resolution {
            if !present {
                return Err(failure_for_download(&d, failure));
            }
            if verify == Verify::Strict {
                return Err(failure_for_download(&d, failure)).with_context(|| {
                    format!(
                        "could not verify `{}`: its published checksum is unavailable",
                        d.path.display()
                    )
                });
            }
            warn_sidecar_fallback(&d, &failure);
            continue;
        }
        if !present {
            missing.push(d);
        }
    }

    let total = missing.len() as u64;
    if total == 0 {
        return Ok(());
    }
    let done = &AtomicU64::new(0);
    progress(stage, 0, total);
    stream::iter(missing)
        .map(|d| async move {
            fetch_with_retry(http, &d, policy)
                .await
                .map_err(|failure| failure_for_download(&d, failure))?;
            progress(stage, done.fetch_add(1, Ordering::Relaxed) + 1, total);
            anyhow::Ok(())
        })
        .buffer_unordered(concurrency.max(1))
        .try_collect::<()>()
        .await
}

fn warn_sidecar_fallback(d: &Download, failure: &AttemptFailure) {
    let name = url_file_name(&d.url)
        .or_else(|| d.path.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "file".to_string());
    eprintln!(
        "warning: could not fetch the published checksum for `{name}` from `{}` ({:#}); falling back to the embedded checksum or size check",
        url_host(&d.url),
        failure.error
    );
}

fn is_present(d: &Download, verify: Verify) -> bool {
    let Ok(meta) = std::fs::metadata(&d.path) else {
        return false;
    };
    if d.size.is_some_and(|s| s != meta.len()) || d.max_size.is_some_and(|max| meta.len() > max) {
        return false;
    }
    if verify == Verify::Size {
        return true;
    }
    if let Some(expected) = &d.sha1
        && !sha1_file(&d.path).is_ok_and(|h| h.eq_ignore_ascii_case(expected))
    {
        return false;
    }
    if let Some(expected) = &d.sha512
        && !sha512_file(&d.path).is_ok_and(|h| h.eq_ignore_ascii_case(expected))
    {
        return false;
    }
    true
}

pub(crate) fn sha1_reader<R: std::io::Read>(mut reader: R) -> Result<String> {
    let mut hasher = Sha1::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

pub fn sha1_file(path: &Path) -> Result<String> {
    let file = std::fs::File::open(path)?;
    sha1_reader(file)
}

pub fn sha512_file(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha512::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn maven_hash_url(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    let maven_host = MAVEN_HASH_HOSTS.contains(&host) || (cfg!(test) && host == "127.0.0.1");
    if !maven_host || parsed.path().ends_with(".sha1") {
        return None;
    }
    let mut sidecar = parsed;
    let sidecar_path = format!("{}.sha1", sidecar.path());
    sidecar.set_path(&sidecar_path);
    sidecar.set_query(None);
    sidecar.set_fragment(None);
    Some(sidecar.to_string())
}

struct MavenHashCacheEntry {
    hash: Option<String>,
    fetched_at: SystemTime,
}

fn maven_hash_cache() -> &'static std::sync::Mutex<HashMap<String, MavenHashCacheEntry>> {
    static CACHE: OnceLock<std::sync::Mutex<HashMap<String, MavenHashCacheEntry>>> =
        OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

fn cached_maven_hash(sidecar: &str, verify: Verify) -> Option<Option<String>> {
    let mut cache = maven_hash_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let entry = cache.get(sidecar)?;
    if entry.hash.is_some() {
        return Some(entry.hash.clone());
    }
    if verify != Verify::Size {
        return None;
    }
    if entry.fetched_at.elapsed().unwrap_or_default() >= NEGATIVE_MAVEN_HASH_TTL {
        cache.remove(sidecar);
        return None;
    }
    Some(None)
}

fn cache_maven_hash_at(sidecar: &str, hash: Option<String>, fetched_at: SystemTime) {
    maven_hash_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(
            sidecar.to_string(),
            MavenHashCacheEntry { hash, fetched_at },
        );
}

fn cache_maven_hash(sidecar: &str, hash: Option<String>) {
    cache_maven_hash_at(sidecar, hash, SystemTime::now());
}

fn parse_sha1_sidecar(text: &str) -> Option<String> {
    let hash = text.split_whitespace().next()?.trim();
    (hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then(|| hash.to_string())
}

fn maven_sidecar_policy(policy: RetryPolicy) -> RetryPolicy {
    RetryPolicy {
        attempts: 1,
        response_timeout: policy.response_timeout.min(SIDECAR_TIMEOUT),
        stall_timeout: policy.stall_timeout.min(SIDECAR_TIMEOUT),
        ..policy
    }
}

async fn fill_maven_hash(
    http: &reqwest::Client,
    d: &mut Download,
    policy: RetryPolicy,
    verify: Verify,
) -> std::result::Result<(), AttemptFailure> {
    if d.sha1.is_some() || d.sha512.is_some() {
        return Ok(());
    }
    let Some(sidecar) = maven_hash_url(&d.url) else {
        return Ok(());
    };
    if let Some(cached) = cached_maven_hash(&sidecar, verify) {
        d.sha1 = cached;
        return Ok(());
    }
    match text_with_policy(http, &sidecar, maven_sidecar_policy(policy)).await {
        Ok(text) => {
            let Some(hash) = parse_sha1_sidecar(&text) else {
                return Err(AttemptFailure::permanent(anyhow!(
                    "the checksum sidecar did not contain a valid sha1"
                )));
            };
            cache_maven_hash(&sidecar, Some(hash.clone()));
            d.sha1 = Some(hash);
            Ok(())
        }
        Err(failure) if failure.status == Some(reqwest::StatusCode::NOT_FOUND) => {
            cache_maven_hash(&sidecar, None);
            Ok(())
        }
        Err(failure) => Err(failure),
    }
}

struct DownloadLockRegistry {
    entries: std::sync::Mutex<HashMap<String, std::sync::Weak<DownloadLockToken>>>,
}

impl DownloadLockRegistry {
    fn new() -> Self {
        Self {
            entries: std::sync::Mutex::new(HashMap::new()),
        }
    }

    fn lock(self: &Arc<Self>, path: &Path) -> DownloadLock {
        // In-process identity only (the cross-process exclusion is the .part file lock): the platform
        // comparison key makes the same file reached through different case spellings share one mutex.
        let key = crate::sys::fold_key(&crate::fs::normalized_absolute(path).unwrap_or_else(|_| path.to_path_buf()).to_string_lossy());
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(token) = entries.get(&key).and_then(std::sync::Weak::upgrade) {
            return DownloadLock { token };
        }
        let token = Arc::new(DownloadLockToken {
            key: key.clone(),
            mutex: Arc::new(tokio::sync::Mutex::new(())),
            registry: Arc::downgrade(self),
        });
        entries.insert(key, Arc::downgrade(&token));
        DownloadLock { token }
    }

    fn release_token(&self, key: &str, token: *const DownloadLockToken) {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let same_token = entries
            .get(key)
            .is_some_and(|existing| existing.as_ptr() == token);
        if same_token {
            entries.remove(key);
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }
}

struct DownloadLockToken {
    key: String,
    mutex: Arc<tokio::sync::Mutex<()>>,
    registry: std::sync::Weak<DownloadLockRegistry>,
}

impl Drop for DownloadLockToken {
    fn drop(&mut self) {
        if let Some(registry) = self.registry.upgrade() {
            registry.release_token(&self.key, self);
        }
    }
}

struct DownloadLock {
    token: Arc<DownloadLockToken>,
}

impl DownloadLock {
    async fn lock(self) -> DestinationLockGuard {
        let guard = self.token.mutex.clone().lock_owned().await;
        DestinationLockGuard {
            _guard: guard,
            _lock: self,
        }
    }
}

struct DestinationLockGuard {
    _guard: tokio::sync::OwnedMutexGuard<()>,
    _lock: DownloadLock,
}

fn download_lock_registry() -> &'static Arc<DownloadLockRegistry> {
    static REGISTRY: OnceLock<Arc<DownloadLockRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Arc::new(DownloadLockRegistry::new()))
}

fn download_lock(path: &Path) -> DownloadLock {
    download_lock_registry().lock(path)
}

fn blocking_task_failure(error: tokio::task::JoinError) -> AttemptFailure {
    AttemptFailure::permanent(anyhow!("a file operation task failed: {error}"))
}

async fn is_present_async(
    d: &Download,
    verify: Verify,
) -> std::result::Result<bool, AttemptFailure> {
    let d = d.clone();
    tokio::task::spawn_blocking(move || is_present(&d, verify))
        .await
        .map_err(blocking_task_failure)
}

/// Opens the `.part` file with cross-process write exclusion. Windows expresses this as a share mode
/// (delete-sharing only, so the finished download can still be renamed away); POSIX has no share modes, so
/// the opened file is `flock`ed instead — same effect: a second ferro process resuming the same download
/// fails here rather than interleaving writes. Within one process the download mutex registry serializes
/// writers to the same destination, so an in-process flock no-op can't corrupt anything.
fn open_part_exclusive_sync(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_DELETE;
        options.share_mode(FILE_SHARE_DELETE);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "another launcher process is downloading this file",
                ));
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error),
        }
    }
    Ok(file)
}

async fn open_part_exclusive(path: &Path) -> std::result::Result<tokio::fs::File, AttemptFailure> {
    let path = path.to_path_buf();
    let file = tokio::task::spawn_blocking(move || open_part_exclusive_sync(&path))
        .await
        .map_err(blocking_task_failure)?
        .map_err(|error| io_failure("opening the partial download", &error))?;
    Ok(tokio::fs::File::from_std(file))
}

async fn reset_part_file(file: &mut tokio::fs::File) -> std::result::Result<(), AttemptFailure> {
    file.set_len(0)
        .await
        .map_err(|error| io_failure("discarding the partial download", &error))?;
    file.rewind()
        .await
        .map_err(|error| io_failure("rewinding the partial download", &error))?;
    Ok(())
}

async fn discard_part_file(file: &mut tokio::fs::File, part: &Path) {
    let _ = reset_part_file(file).await;
    let _ = tokio::fs::remove_file(part).await;
}

async fn verify_part_on_disk(
    file: &mut tokio::fs::File,
    d: &Download,
) -> std::result::Result<(u64, Option<String>, Option<String>), AttemptFailure> {
    let len = file
        .metadata()
        .await
        .map_err(|error| io_failure("checking the finished download", &error))?
        .len();
    file.rewind()
        .await
        .map_err(|error| io_failure("reading the finished download", &error))?;
    let hashes = hash_part_prefix(file, d, len).await?;
    let (sha1, sha512) = hashes.finish();
    Ok((len, sha1, sha512))
}

async fn fetch_with_retry(
    http: &reqwest::Client,
    d: &Download,
    policy: RetryPolicy,
) -> std::result::Result<(), AttemptFailure> {
    let lock = download_lock(&d.path);
    let guard = lock.lock().await;
    if is_present_async(d, Verify::Hash).await? {
        return Ok(());
    }
    if let Some(parent) = d.path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|error| io_failure("creating the download folder", &error))?;
    }
    let part = part_path(&d.path);
    let mut file = Some(open_part_exclusive(&part).await?);
    let mut guard = Some(guard);
    let attempts = policy.attempts.max(1);
    let mut retries_used = 0usize;
    let mut restarts = 0usize;
    loop {
        let result = fetch_once(
            http,
            d,
            policy,
            file.as_mut().expect("partial download file"),
        )
        .await;
        match result {
            Ok(()) => {
                return move_part_into_place(
                    &part,
                    d,
                    file.take().expect("partial download file"),
                    guard.take().expect("download destination lock"),
                )
                .await;
            }
            Err(failure) => {
                if failure.kind == FailureKind::Restart && restarts < 2 {
                    restarts += 1;
                    retries_used = 0;
                    reset_part_file(file.as_mut().expect("partial download file")).await?;
                    continue;
                }
                let can_retry =
                    failure.kind == FailureKind::Transient && retries_used + 1 < attempts;
                if !can_retry {
                    return Err(failure);
                }
                let delay = backoff_delay(policy, retries_used, failure.retry_after);
                retries_used += 1;
                tokio::time::sleep(delay).await;
            }
        }
    }
}

fn part_path(path: &Path) -> PathBuf {
    let mut part = path.to_path_buf().into_os_string();
    part.push(".part");
    PathBuf::from(part)
}

fn io_failure(context: &str, error: &std::io::Error) -> AttemptFailure {
    let mut failure = AttemptFailure::permanent(anyhow!("{context}: {error}"));
    failure.advice = "Check that the disk has free space and the launcher can write its data folder, then try again.";
    failure
}

fn hash_mismatch<'a>(
    d: &'a Download,
    sha1: Option<&'a str>,
    sha512: Option<&'a str>,
) -> Option<(&'static str, &'a str, &'a str)> {
    if let Some(expected) = d.sha1.as_deref() {
        let actual = sha1.unwrap_or("missing");
        if !expected.eq_ignore_ascii_case(actual) {
            return Some(("sha1", expected, actual));
        }
    }
    if let Some(expected) = d.sha512.as_deref() {
        let actual = sha512.unwrap_or("missing");
        if !expected.eq_ignore_ascii_case(actual) {
            return Some(("sha512", expected, actual));
        }
    }
    None
}

fn valid_hash_state(d: &Download, sha1: Option<&str>, sha512: Option<&str>) -> bool {
    let sha1_ok = match (&d.sha1, sha1) {
        (Some(expected), Some(actual)) => expected.eq_ignore_ascii_case(actual),
        (Some(_), None) => false,
        (None, _) => true,
    };
    let sha512_ok = match (&d.sha512, sha512) {
        (Some(expected), Some(actual)) => expected.eq_ignore_ascii_case(actual),
        (Some(_), None) => false,
        (None, _) => true,
    };
    sha1_ok && sha512_ok
}

struct HashState {
    sha1: Option<Sha1>,
    sha512: Option<Sha512>,
}

impl HashState {
    fn new(d: &Download) -> Self {
        Self {
            sha1: d.sha1.as_ref().map(|_| Sha1::new()),
            sha512: d.sha512.as_ref().map(|_| Sha512::new()),
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        if let Some(hasher) = &mut self.sha1 {
            hasher.update(bytes);
        }
        if let Some(hasher) = &mut self.sha512 {
            hasher.update(bytes);
        }
    }

    fn finish(self) -> (Option<String>, Option<String>) {
        (
            self.sha1.map(|h| hex::encode(h.finalize())),
            self.sha512.map(|h| hex::encode(h.finalize())),
        )
    }
}

async fn hash_part_prefix(
    file: &mut tokio::fs::File,
    d: &Download,
    bytes: u64,
) -> std::result::Result<HashState, AttemptFailure> {
    let mut hashes = HashState::new(d);
    let mut remaining = bytes;
    let mut buf = vec![0u8; 256 * 1024];
    while remaining > 0 {
        let take = remaining.min(buf.len() as u64) as usize;
        let read = file
            .read(&mut buf[..take])
            .await
            .map_err(|error| io_failure("reading the partial download", &error))?;
        if read == 0 {
            return Err(AttemptFailure::restart(anyhow!(
                "the partial download shrank while it was being read"
            )));
        }
        hashes.update(&buf[..read]);
        remaining -= read as u64;
    }
    Ok(hashes)
}

fn content_range_start_total(value: &str) -> Option<(u64, Option<u64>)> {
    let value = value.strip_prefix("bytes ")?.trim();
    let (range, total) = value.split_once('/')?;
    let (start, _) = range.split_once('-')?;
    let start = start.trim().parse().ok()?;
    let total = if total.trim() == "*" {
        None
    } else {
        total.trim().parse().ok()
    };
    Some((start, total))
}

fn response_range_bounds(response: &reqwest::Response) -> Option<(u64, Option<u64>)> {
    let value = response.headers().get(CONTENT_RANGE)?.to_str().ok()?;
    content_range_start_total(value)
}

fn size_cap(d: &Download) -> Option<u64> {
    match (d.size, d.max_size) {
        (Some(size), Some(max)) => Some(size.min(max)),
        (Some(size), None) => Some(size),
        (None, Some(max)) => Some(max),
        (None, None) => None,
    }
}

async fn fetch_once(
    http: &reqwest::Client,
    d: &Download,
    policy: RetryPolicy,
    file: &mut tokio::fs::File,
) -> std::result::Result<(), AttemptFailure> {
    let part = part_path(&d.path);
    let part_len = file
        .metadata()
        .await
        .map_err(|error| io_failure("checking the partial download", &error))?
        .len();
    let mut offset = 0u64;
    if size_cap(d).is_some_and(|cap| part_len > cap) {
        reset_part_file(file).await?;
    } else if Some(part_len) == d.size && part_len > 0 {
        file.rewind()
            .await
            .map_err(|error| io_failure("reading the partial download", &error))?;
        let hashes = hash_part_prefix(file, d, part_len).await?;
        let (sha1, sha512) = hashes.finish();
        if valid_hash_state(d, sha1.as_deref(), sha512.as_deref()) {
            return Ok(());
        }
        reset_part_file(file).await?;
    } else if part_len > 0 && (d.sha1.is_some() || d.sha512.is_some()) {
        offset = part_len;
    } else if part_len > 0 {
        reset_part_file(file).await?;
    }

    let mut request = http.get(&d.url).header(ACCEPT_ENCODING, "identity");
    if offset > 0 {
        request = request.header(RANGE, format!("bytes={offset}-"));
    }
    let mut response = send_request(request, policy).await?;
    if offset > 0 && response.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
        return Err(AttemptFailure::restart(anyhow!(
            "the server rejected the partial download range"
        )));
    }
    if !response.status().is_success() {
        return Err(status_failure(&response));
    }

    let mut resumed = false;
    if offset > 0 {
        if response.status() == reqwest::StatusCode::PARTIAL_CONTENT {
            let valid = response_range_bounds(&response).is_some_and(|(start, total)| {
                start == offset
                    && d.size
                        .is_none_or(|size| total.is_none_or(|total| total == size))
            });
            if !valid {
                return Err(AttemptFailure::restart(anyhow!(
                    "the server returned a range that does not match the partial download"
                )));
            }
            resumed = true;
        } else {
            offset = 0;
        }
    }

    if resumed {
        file.seek(SeekFrom::Start(offset))
            .await
            .map_err(|error| io_failure("resuming the partial download", &error))?;
    } else {
        reset_part_file(file).await?;
    }

    let mut len = offset;
    loop {
        let chunk = match tokio::time::timeout(policy.stall_timeout, response.chunk()).await {
            Ok(chunk) => chunk,
            Err(_) => {
                return Err(AttemptFailure::transient(anyhow!(
                    "the connection stalled for {} seconds",
                    policy.stall_timeout.as_secs()
                )));
            }
        };
        let Some(chunk) = chunk.map_err(|error| classify_reqwest_error(error, policy))? else {
            break;
        };
        len += chunk.len() as u64;
        if size_cap(d).is_some_and(|cap| len > cap) {
            discard_part_file(file, &part).await;
            return Err(AttemptFailure::permanent(anyhow!(
                "the download is larger than the expected size"
            )));
        }
        file.write_all(&chunk)
            .await
            .map_err(|error| io_failure("writing the download", &error))?;
    }
    file.flush()
        .await
        .map_err(|error| io_failure("finishing the download", &error))?;

    let (disk_len, sha1, sha512) = verify_part_on_disk(file, d).await?;
    if disk_len != len {
        return Err(AttemptFailure::restart(anyhow!(
            "the finished download changed on disk (expected {len} bytes, found {disk_len})"
        )));
    }
    if let Some(expected) = d.size
        && disk_len != expected
    {
        if disk_len > expected {
            discard_part_file(file, &part).await;
            return Err(AttemptFailure::permanent(anyhow!(
                "size mismatch: expected {expected} bytes, got {disk_len}"
            )));
        }
        return Err(AttemptFailure::transient(anyhow!(
            "the download ended early at {disk_len} of {expected} bytes"
        )));
    }
    if !valid_hash_state(d, sha1.as_deref(), sha512.as_deref()) {
        let (algorithm, expected, actual) = hash_mismatch(d, sha1.as_deref(), sha512.as_deref())
            .unwrap_or(("hash", "unknown", "unknown"));
        let error = anyhow!("{algorithm} mismatch: expected {expected}, got {actual}");
        if resumed {
            let _ = reset_part_file(file).await;
            return Err(AttemptFailure::restart(error));
        }
        discard_part_file(file, &part).await;
        let mut failure = AttemptFailure::permanent(error);
        failure.advice = "Try again; if it keeps failing, the source file does not match its published checksum.";
        return Err(failure);
    }
    Ok(())
}

#[cfg(test)]
type CommitHook = Arc<dyn Fn() + Send + Sync>;

#[cfg(test)]
fn commit_hooks() -> &'static std::sync::Mutex<HashMap<PathBuf, CommitHook>> {
    static HOOKS: OnceLock<std::sync::Mutex<HashMap<PathBuf, CommitHook>>> = OnceLock::new();
    HOOKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

#[cfg(test)]
fn run_commit_hook(part: &Path) {
    let hook = commit_hooks()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(part)
        .cloned();
    if let Some(hook) = hook {
        hook();
    }
}

async fn move_part_into_place(
    part: &Path,
    d: &Download,
    file: tokio::fs::File,
    guard: DestinationLockGuard,
) -> std::result::Result<(), AttemptFailure> {
    let part = part.to_path_buf();
    let d = d.clone();
    tokio::task::spawn_blocking(move || {
        let _file = file;
        let _guard = guard;
        #[cfg(test)]
        run_commit_hook(&part);
        if let Err(error) = crate::fs::rename_replace(&part, &d.path) {
            if is_present(&d, Verify::Hash) {
                let _ = std::fs::remove_file(&part);
                return Ok(());
            }
            return Err(io_failure(
                "moving the finished download into place",
                &error,
            ));
        }
        Ok(())
    })
    .await
    .map_err(blocking_task_failure)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::net::SocketAddr;
    use std::sync::Mutex;
    use tokio::net::{TcpListener, TcpStream};

    fn fast_policy() -> RetryPolicy {
        RetryPolicy {
            attempts: 3,
            base_delay: Duration::from_millis(2),
            max_delay: Duration::from_millis(8),
            response_timeout: Duration::from_secs(1),
            stall_timeout: Duration::from_millis(80),
            offline_probe: OfflineProbe::Never,
        }
    }

    fn test_client() -> reqwest::Client {
        client_builder().no_proxy().build().unwrap()
    }

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ferro-download-{name}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn download(url: String, path: PathBuf, body: &[u8]) -> Download {
        Download {
            url,
            path,
            sha1: Some(hex::encode(Sha1::digest(body))),
            sha512: None,
            size: Some(body.len() as u64),
            max_size: None,
        }
    }

    #[derive(Clone)]
    struct TestResponse {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        close_after: Option<usize>,
        stall: bool,
        close_without_response: bool,
    }

    impl TestResponse {
        fn ok(body: &[u8]) -> Self {
            Self {
                status: 200,
                headers: vec![],
                body: body.to_vec(),
                close_after: None,
                stall: false,
                close_without_response: false,
            }
        }

        fn status(status: u16) -> Self {
            Self {
                status,
                headers: vec![],
                body: Vec::new(),
                close_after: None,
                stall: false,
                close_without_response: false,
            }
        }
    }

    struct TestServer {
        addr: SocketAddr,
        hits: Arc<AtomicU64>,
        ranges: Arc<Mutex<Vec<String>>>,
        paths: Arc<Mutex<Vec<String>>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl TestServer {
        fn url(&self) -> String {
            self.url_for("/file.bin")
        }

        fn url_for(&self, path: &str) -> String {
            format!("http://{}{path}", self.addr)
        }
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    async fn spawn_server<F>(handler: F) -> TestServer
    where
        F: Fn(HashMap<String, String>, u64) -> TestResponse + Send + Sync + 'static,
    {
        let handler = Arc::new(handler);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicU64::new(0));
        let ranges = Arc::new(Mutex::new(Vec::new()));
        let paths = Arc::new(Mutex::new(Vec::new()));
        let task = {
            let hits = hits.clone();
            let ranges = ranges.clone();
            let paths = paths.clone();
            tokio::spawn(async move {
                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        continue;
                    };
                    let hits = hits.clone();
                    let ranges = ranges.clone();
                    let paths = paths.clone();
                    let handler = handler.clone();
                    let response_count = hits.fetch_add(1, Ordering::SeqCst) + 1;
                    tokio::spawn(async move {
                        let mut stream = stream;
                        if let Some(request) = read_request(&mut stream).await {
                            if let Some(range) = request.get("range") {
                                ranges.lock().unwrap().push(range.clone());
                            }
                            if let Some(path) = request.get(":path") {
                                paths.lock().unwrap().push(path.clone());
                            }
                            write_response(stream, handler(request, response_count)).await;
                        }
                    });
                }
            })
        };
        TestServer {
            addr,
            hits,
            ranges,
            paths,
            task,
        }
    }

    async fn read_request(stream: &mut TcpStream) -> Option<HashMap<String, String>> {
        let mut bytes = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let read = stream.read(&mut buf).await.ok()?;
            if read == 0 {
                return None;
            }
            bytes.extend_from_slice(&buf[..read]);
            if bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
            if bytes.len() > 64 * 1024 {
                return None;
            }
        }
        let text = String::from_utf8_lossy(&bytes);
        let mut headers = HashMap::new();
        let mut lines = text.lines();
        if let Some(request_line) = lines.next()
            && let Some(target) = request_line.split_whitespace().nth(1)
        {
            headers.insert(":path".to_string(), target.to_string());
        }
        for line in lines {
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
            }
        }
        Some(headers)
    }

    async fn write_response(mut stream: TcpStream, response: TestResponse) {
        if response.close_without_response {
            return;
        }
        let reason = match response.status {
            200 => "OK",
            206 => "Partial Content",
            404 => "Not Found",
            408 => "Request Timeout",
            429 => "Too Many Requests",
            500 => "Internal Server Error",
            503 => "Service Unavailable",
            _ => "Status",
        };
        let mut head = format!(
            "HTTP/1.1 {} {}\r\nConnection: close\r\n",
            response.status, reason
        );
        if !response
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        {
            head.push_str(&format!("Content-Length: {}\r\n", response.body.len()));
        }
        for (name, value) in &response.headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("\r\n");
        if stream.write_all(head.as_bytes()).await.is_err() {
            return;
        }
        let body_len = response
            .close_after
            .unwrap_or(response.body.len())
            .min(response.body.len());
        if stream.write_all(&response.body[..body_len]).await.is_err() {
            return;
        }
        let _ = stream.flush().await;
        if response.stall {
            std::future::pending::<()>().await;
        }
    }

    #[tokio::test]
    async fn hash_mismatch_is_rejected_without_renaming_or_retrying() {
        let server = spawn_server(|_, _| TestResponse::ok(b"bad bytes")).await;
        let dir = test_dir("hash-mismatch");
        let path = dir.join("file.bin");
        let mut item = download(server.url(), path.clone(), b"good bytes");
        item.size = Some(9);
        let error = fetch_with_retry(&test_client(), &item, fast_policy())
            .await
            .unwrap_err();
        assert!(
            error.error.to_string().contains("sha1 mismatch"),
            "{error:?}"
        );
        assert!(!path.exists());
        assert!(!part_path(&path).exists());
        assert_eq!(server.hits.load(Ordering::SeqCst), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn partial_download_resumes_with_a_range_request() {
        let body: Vec<u8> = (0..64 * 1024).map(|i| (i % 251) as u8).collect();
        let server_body = body.clone();
        let server = spawn_server(move |headers, _| {
            let range = headers
                .get("range")
                .and_then(|r| r.strip_prefix("bytes="))
                .and_then(|r| r.strip_suffix('-'))
                .and_then(|r| r.parse::<usize>().ok());
            if let Some(start) = range {
                let end = server_body.len() - 1;
                let mut response = TestResponse::ok(&server_body[start..]);
                response.status = 206;
                response.headers.push((
                    "Content-Range".into(),
                    format!("bytes {start}-{end}/{}", server_body.len()),
                ));
                response
            } else {
                TestResponse::ok(&server_body)
            }
        })
        .await;
        let dir = test_dir("resume");
        let path = dir.join("file.bin");
        let part = part_path(&path);
        let partial = 32 * 1024;
        std::fs::write(&part, &body[..partial]).unwrap();
        let item = download(server.url(), path.clone(), &body);
        fetch_with_retry(&test_client(), &item, fast_policy())
            .await
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), body);
        assert!(!part.exists());
        assert_eq!(server.hits.load(Ordering::SeqCst), 1);
        assert_eq!(
            server.ranges.lock().unwrap().as_slice(),
            [format!("bytes={partial}-")]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn partial_download_restarts_cleanly_when_the_server_ignores_ranges() {
        let body: Vec<u8> = (0..64 * 1024).map(|i| (i % 251) as u8).collect();
        let server_body = body.clone();
        let server = spawn_server(move |_, _| TestResponse::ok(&server_body)).await;
        let dir = test_dir("range-restart");
        let path = dir.join("file.bin");
        let part = part_path(&path);
        std::fs::write(&part, &body[..32 * 1024]).unwrap();
        let item = download(server.url(), path.clone(), &body);
        fetch_with_retry(&test_client(), &item, fast_policy())
            .await
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), body);
        assert_eq!(server.hits.load(Ordering::SeqCst), 1);
        assert_eq!(
            server.ranges.lock().unwrap().as_slice(),
            ["bytes=32768-".to_string()]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn sha512_is_verified_when_the_source_supplies_it() {
        let body = b"sha512 verified bytes";
        let server = spawn_server(move |_, _| TestResponse::ok(body)).await;
        let dir = test_dir("sha512");
        let path = dir.join("file.bin");
        let mut item = download(server.url(), path.clone(), body);
        item.sha1 = None;
        item.sha512 = Some(hex::encode(Sha512::digest(body)));
        fetch_with_retry(&test_client(), &item, fast_policy())
            .await
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), body);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn interrupted_download_resumes_on_the_next_attempt() {
        let body: Vec<u8> = (0..64 * 1024).map(|i| (i % 251) as u8).collect();
        let partial = 32 * 1024;
        let server_body = body.clone();
        let server = spawn_server(move |headers, hit| {
            if hit == 1 {
                let mut response = TestResponse::ok(&server_body);
                response.close_after = Some(partial);
                return response;
            }
            let start = headers
                .get("range")
                .and_then(|r| r.strip_prefix("bytes="))
                .and_then(|r| r.strip_suffix('-'))
                .and_then(|r| r.parse::<usize>().ok())
                .unwrap_or(0);
            let end = server_body.len() - 1;
            let mut response = TestResponse::ok(&server_body[start..]);
            response.status = 206;
            response.headers.push((
                "Content-Range".into(),
                format!("bytes {start}-{end}/{}", server_body.len()),
            ));
            response
        })
        .await;
        let dir = test_dir("interrupted-resume");
        let path = dir.join("file.bin");
        let item = download(server.url(), path.clone(), &body);
        fetch_with_retry(&test_client(), &item, fast_policy())
            .await
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), body);
        assert_eq!(server.hits.load(Ordering::SeqCst), 2);
        assert_eq!(
            server.ranges.lock().unwrap().as_slice(),
            [format!("bytes={partial}-")]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn retries_5xx_and_429_then_succeeds() {
        for failing_status in [500u16, 429, 408] {
            let server = spawn_server(move |_, hit| {
                if hit == 1 {
                    let mut response = TestResponse::status(failing_status);
                    if failing_status == 429 {
                        response.headers.push(("Retry-After".into(), "0".into()));
                    }
                    response
                } else {
                    TestResponse::ok(b"eventual success")
                }
            })
            .await;
            let dir = test_dir("retry-status");
            let path = dir.join("file.bin");
            let item = download(server.url(), path.clone(), b"eventual success");
            fetch_with_retry(&test_client(), &item, fast_policy())
                .await
                .unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), b"eventual success");
            assert_eq!(
                server.hits.load(Ordering::SeqCst),
                2,
                "status {failing_status}"
            );
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn does_not_retry_404() {
        let server = spawn_server(|_, _| TestResponse::status(404)).await;
        let dir = test_dir("not-found");
        let path = dir.join("file.bin");
        let item = download(server.url(), path.clone(), b"missing");
        let error = fetch_with_retry(&test_client(), &item, fast_policy())
            .await
            .unwrap_err();
        assert!(error.error.to_string().contains("404"), "{error:?}");
        assert_eq!(server.hits.load(Ordering::SeqCst), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn body_stall_times_out_and_retries() {
        let server = spawn_server(|_, _| {
            let mut response = TestResponse::ok(b"never completely sent");
            response.stall = true;
            response.close_after = Some(0);
            response
        })
        .await;
        let dir = test_dir("stall");
        let path = dir.join("file.bin");
        let item = download(server.url(), path.clone(), b"never completely sent");
        let started = Instant::now();
        let error = fetch_with_retry(&test_client(), &item, fast_policy())
            .await
            .unwrap_err();
        assert!(error.error.to_string().contains("stalled"), "{error:?}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "took {:?}",
            started.elapsed()
        );
        assert_eq!(server.hits.load(Ordering::SeqCst), 3);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn offline_batch_fails_fast_once() {
        let dir = test_dir("offline");
        let progress: ProgressFn = Arc::new(|_, _, _| {});
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let items = (0..30)
            .map(|i| Download {
                url: format!("http://127.0.0.1:{port}/file-{i}.bin"),
                path: dir.join(format!("file-{i}.bin")),
                sha1: None,
                sha512: None,
                size: Some(1),
                max_size: None,
            })
            .collect();
        let mut policy = fast_policy();
        policy.offline_probe = OfflineProbe::Always;
        let started = Instant::now();
        let error = ensure_all_with_policy(
            &test_client(),
            "test",
            items,
            Verify::Size,
            8,
            &progress,
            policy,
        )
        .await
        .unwrap_err();
        let text = format!("{error:#}");
        assert!(text.contains("you appear to be offline"), "{text}");
        assert!(text.contains("Connect to the internet"), "{text}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "took {:?}",
            started.elapsed()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn present_files_do_not_require_network_even_when_offline() {
        let dir = test_dir("present-offline");
        let path = dir.join("file.bin");
        std::fs::write(&path, b"cached").unwrap();
        let item = download("http://127.0.0.1:9/file.bin".into(), path, b"cached");
        let progress: ProgressFn = Arc::new(|_, _, _| {});
        let mut policy = fast_policy();
        policy.offline_probe = OfflineProbe::Always;
        ensure_all_with_policy(
            &test_client(),
            "test",
            vec![item],
            Verify::Hash,
            1,
            &progress,
            policy,
        )
        .await
        .unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn cancelled_commit_cannot_publish_an_unverified_partial_download() {
        let first_body = b"first verified bytes";
        let second_body = b"second bytes that never finish";
        let first_server = spawn_server(move |_, _| TestResponse::ok(first_body)).await;
        let second_server = spawn_server(move |_, _| {
            let mut response = TestResponse::ok(second_body);
            response.close_after = Some(3);
            response.stall = true;
            response
        })
        .await;
        let dir = test_dir("cancelled-commit");
        let path = dir.join("file.bin");
        let part = part_path(&path);
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let entered_tx = std::sync::Mutex::new(Some(entered_tx));
        let release_rx = std::sync::Mutex::new(release_rx);
        commit_hooks().lock().unwrap().insert(
            part.clone(),
            Arc::new(move || {
                if let Some(tx) = entered_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                // Hold the commit until the test releases it. A timeout here let a slow poll loop below
                // outlast the hook, so the commit finished early and the second download legitimately took
                // the lock and wrote its partial file. recv() still returns if the test panics (the sender drops).
                let _ = release_rx.lock().unwrap().recv();
            }),
        );

        let first_item = download(first_server.url(), path.clone(), first_body);
        let first = tokio::spawn({
            let http = test_client();
            async move { fetch_with_retry(&http, &first_item, fast_policy()).await }
        });
        entered_rx.await.unwrap();
        first.abort();
        let _ = first.await;

        let second_item = download(second_server.url(), path.clone(), second_body);
        let second = tokio::spawn({
            let http = test_client();
            async move { fetch_with_retry(&http, &second_item, fast_policy()).await }
        });
        let mut second_partial = false;
        for _ in 0..100 {
            if std::fs::metadata(&part).is_ok_and(|meta| meta.len() == 3) {
                second_partial = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        second.abort();
        let _ = second.await;
        release_tx.send(()).unwrap();

        let mut committed = false;
        for _ in 0..200 {
            if path.exists() {
                committed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        commit_hooks().lock().unwrap().remove(&part);
        assert!(committed, "the cancelled commit did not finish");
        assert!(
            !second_partial,
            "the second download modified the partial file while the cancelled commit owned it"
        );
        assert_eq!(second_server.hits.load(Ordering::SeqCst), 0);
        assert_eq!(std::fs::read(&path).unwrap(), first_body);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn lock_registry_is_empty_after_the_last_guard_drops() {
        let registry = Arc::new(DownloadLockRegistry::new());
        let path = Path::new("lock-registry-test");
        {
            let lock = registry.lock(path);
            let _guard = lock.lock().await;
            assert_eq!(registry.len(), 1);
        }
        assert_eq!(registry.len(), 0);
    }

    #[tokio::test]
    async fn lock_registry_removes_entries_when_waiters_are_cancelled() {
        let registry = Arc::new(DownloadLockRegistry::new());
        let path = Path::new("lock-registry-cancelled-waiter");
        let first = registry.lock(path).lock().await;
        let waiters = (0..2)
            .map(|_| {
                tokio::spawn({
                    let registry = registry.clone();
                    async move {
                        let _guard = registry.lock(path).lock().await;
                    }
                })
            })
            .collect::<Vec<_>>();
        tokio::time::sleep(Duration::from_millis(20)).await;
        for waiter in waiters {
            waiter.abort();
            let _ = waiter.await;
        }
        drop(first);
        assert_eq!(registry.len(), 0);
    }

    #[tokio::test]
    async fn downloads_support_long_destination_paths() {
        let body = b"long path bytes";
        let server = spawn_server(move |_, _| TestResponse::ok(body)).await;
        let dir = test_dir("long-path");
        let first = "a".repeat(120);
        let second = "b".repeat(120);
        let path = dir.join(first).join(second).join("library.jar");
        assert!(path.as_os_str().len() > 260);
        let item = download(server.url(), path.clone(), body);
        fetch_with_retry(&test_client(), &item, fast_policy())
            .await
            .unwrap();
        let extended = crate::fs::normalized_absolute(&path).unwrap();
        assert_eq!(std::fs::read(&extended).unwrap(), body);
        std::fs::remove_dir_all(crate::fs::normalized_absolute(&dir).unwrap()).unwrap();
    }

    #[tokio::test]
    async fn concurrent_downloads_of_the_same_destination_are_serialized() {
        let body: Vec<u8> = (0..163_840).map(|i| (i % 251) as u8).collect();
        let server_body = body.clone();
        let server = spawn_server(move |_, _| TestResponse::ok(&server_body)).await;
        let dir = test_dir("concurrent");
        let path = dir.join("file.bin");
        let item = download(server.url(), path.clone(), &body);
        let http = test_client();
        let policy = fast_policy();
        let (first, second) = tokio::join!(
            fetch_with_retry(&http, &item, policy),
            fetch_with_retry(&http, &item, policy),
        );
        first.unwrap();
        second.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), body);
        assert_eq!(server.hits.load(Ordering::SeqCst), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn an_os_locked_part_file_is_not_interleaved() {
        let server = spawn_server(move |_, _| TestResponse::ok(b"new bytes")).await;
        let dir = test_dir("part-lock");
        let path = dir.join("file.bin");
        let part = part_path(&path);
        std::fs::write(&part, b"old partial").unwrap();
        let locked = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .open(&part)
                .unwrap()
        };
        let item = download(server.url(), path, b"new bytes");
        let error = fetch_with_retry(&test_client(), &item, fast_policy())
            .await
            .unwrap_err();
        assert!(
            error
                .error
                .to_string()
                .contains("opening the partial download"),
            "{error:?}"
        );
        assert_eq!(server.hits.load(Ordering::SeqCst), 0);
        drop(locked);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn offline_hint_is_advisory_when_the_network_works() {
        let server = spawn_server(move |_, _| TestResponse::ok(b"reachable")).await;
        let dir = test_dir("advisory-offline");
        let path = dir.join("file.bin");
        let item = download(server.url(), path.clone(), b"reachable");
        let mut policy = fast_policy();
        policy.offline_probe = OfflineProbe::Always;
        fetch_with_retry(&test_client(), &item, policy)
            .await
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"reachable");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn offline_hint_after_an_interrupted_connection_uses_the_offline_error() {
        let server = spawn_server(move |_, _| {
            let mut response = TestResponse::ok(b"never sent");
            response.close_without_response = true;
            response
        })
        .await;
        let dir = test_dir("offline-interrupted");
        let path = dir.join("file.bin");
        let item = download(server.url(), path, b"never sent");
        let mut policy = fast_policy();
        policy.offline_probe = OfflineProbe::Always;
        let error = fetch_with_retry(&test_client(), &item, policy)
            .await
            .unwrap_err();
        let text = format!("{:#}", error.error);
        assert!(text.contains("you appear to be offline"), "{text}");
        assert_eq!(server.hits.load(Ordering::SeqCst), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn maven_sidecar_hash_checks_existing_files_and_is_cached() {
        let body = b"maven library bytes".to_vec();
        let hash = hex::encode(Sha1::digest(&body));
        let hash_text = format!("{hash}  lib.jar\n");
        let server_body = body.clone();
        let server =
            spawn_server(
                move |headers, _| match headers.get(":path").map(String::as_str) {
                    Some("/lib.jar.sha1") => TestResponse::ok(hash_text.as_bytes()),
                    Some("/lib.jar") => TestResponse::ok(&server_body),
                    _ => TestResponse::status(404),
                },
            )
            .await;
        let dir = test_dir("maven-sidecar");
        let path = dir.join("lib.jar");
        std::fs::write(&path, vec![0u8; body.len()]).unwrap();
        let item = Download {
            url: server.url_for("/lib.jar"),
            path: path.clone(),
            sha1: None,
            sha512: None,
            size: Some(body.len() as u64),
            max_size: None,
        };
        let progress: ProgressFn = Arc::new(|_, _, _| {});
        ensure_all_with_policy(
            &test_client(),
            "test",
            vec![item.clone()],
            Verify::Hash,
            1,
            &progress,
            fast_policy(),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), body);
        assert_eq!(
            server.paths.lock().unwrap().as_slice(),
            ["/lib.jar.sha1".to_string(), "/lib.jar".to_string()]
        );
        let hits = server.hits.load(Ordering::SeqCst);
        ensure_all_with_policy(
            &test_client(),
            "test",
            vec![item],
            Verify::Hash,
            1,
            &progress,
            fast_policy(),
        )
        .await
        .unwrap();
        assert_eq!(
            server.hits.load(Ordering::SeqCst),
            hits,
            "the cached sidecar must not be refetched"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn offline_present_maven_file_does_not_need_an_uncached_sidecar() {
        let dir = test_dir("maven-offline");
        let path = dir.join("lib.jar");
        std::fs::write(&path, b"cached library").unwrap();
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let item = Download {
            url: format!("http://127.0.0.1:{port}/lib.jar"),
            path,
            sha1: None,
            sha512: None,
            size: Some(b"cached library".len() as u64),
            max_size: None,
        };
        let progress: ProgressFn = Arc::new(|_, _, _| {});
        let mut policy = fast_policy();
        policy.offline_probe = OfflineProbe::Always;
        ensure_all_with_policy(
            &test_client(),
            "test",
            vec![item],
            Verify::Hash,
            1,
            &progress,
            policy,
        )
        .await
        .unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn closed_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    #[tokio::test]
    async fn offline_fast_fail_still_tries_one_request_per_origin() {
        let body = b"healthy library bytes".to_vec();
        let hash_text = format!("{}  healthy.jar\n", hex::encode(Sha1::digest(&body)));
        let server_body = body.clone();
        let healthy =
            spawn_server(
                move |headers, _| match headers.get(":path").map(String::as_str) {
                    Some("/healthy.jar.sha1") => TestResponse::ok(hash_text.as_bytes()),
                    Some("/healthy.jar") => TestResponse::ok(&server_body),
                    _ => TestResponse::status(404),
                },
            )
            .await;
        let dead_port = closed_port();
        let dir = test_dir("offline-origins");
        let items = vec![
            Download {
                url: format!("http://127.0.0.1:{dead_port}/dead.jar"),
                path: dir.join("dead.jar"),
                sha1: None,
                sha512: None,
                size: Some(1),
                max_size: None,
            },
            Download {
                url: healthy.url_for("/healthy.jar"),
                path: dir.join("healthy.jar"),
                sha1: None,
                sha512: None,
                size: Some(body.len() as u64),
                max_size: None,
            },
        ];
        let progress: ProgressFn = Arc::new(|_, _, _| {});
        let mut policy = fast_policy();
        policy.offline_probe = OfflineProbe::Always;
        let error = ensure_all_with_policy(
            &test_client(),
            "test",
            items,
            Verify::Hash,
            1,
            &progress,
            policy,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("you appear to be offline"),
            "{error:#}"
        );
        assert!(
            healthy
                .paths
                .lock()
                .unwrap()
                .iter()
                .any(|path| path == "/healthy.jar.sha1"),
            "the healthy origin was never tried: {:?}",
            healthy.paths.lock().unwrap()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn offline_fast_fail_never_skips_an_entry_that_already_has_a_checksum() {
        let body = b"healthy checksummed bytes";
        let healthy =
            spawn_server(
                move |headers, _| match headers.get(":path").map(String::as_str) {
                    Some("/healthy.jar") => TestResponse::ok(body),
                    _ => TestResponse::status(404),
                },
            )
            .await;
        let dead_port = closed_port();
        let dir = test_dir("offline-checksummed-origin");
        let dead_cached = b"cached dead bytes";
        std::fs::write(dir.join("dead.jar"), dead_cached).unwrap();
        let items = vec![
            Download {
                url: format!("http://127.0.0.1:{dead_port}/dead.jar"),
                path: dir.join("dead.jar"),
                sha1: None,
                sha512: None,
                size: Some(dead_cached.len() as u64),
                max_size: None,
            },
            download(
                healthy.url_for("/healthy.jar"),
                dir.join("healthy.jar"),
                body,
            ),
        ];
        let progress: ProgressFn = Arc::new(|_, _, _| {});
        let mut policy = fast_policy();
        policy.offline_probe = OfflineProbe::Always;
        ensure_all_with_policy(
            &test_client(),
            "test",
            items,
            Verify::Hash,
            1,
            &progress,
            policy,
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(dir.join("healthy.jar")).unwrap(), body);
        assert_eq!(
            healthy.paths.lock().unwrap().as_slice(),
            ["/healthy.jar".to_string()],
            "the embedded checksum must be enough; no sidecar is needed"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn size_verified_present_files_make_zero_network_requests() {
        let server = spawn_server(|_, _| TestResponse::status(500)).await;
        let dir = test_dir("size-no-network");
        let path = dir.join("lib.jar");
        std::fs::write(&path, b"cached library").unwrap();
        let item = Download {
            url: server.url_for("/lib.jar"),
            path,
            sha1: None,
            sha512: None,
            size: Some(b"cached library".len() as u64),
            max_size: None,
        };
        let progress: ProgressFn = Arc::new(|_, _, _| {});
        ensure_all_with_policy(
            &test_client(),
            "test",
            vec![item],
            Verify::Size,
            1,
            &progress,
            fast_policy(),
        )
        .await
        .unwrap();
        assert_eq!(server.hits.load(Ordering::SeqCst), 0);
        assert!(server.paths.lock().unwrap().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn hash_verify_revalidates_negative_sidecar_cache_entries() {
        let body = b"negative cache library bytes".to_vec();
        let hash_text = format!("{}  negative.jar\n", hex::encode(Sha1::digest(&body)));
        let sidecar_hits = Arc::new(AtomicU64::new(0));
        let file_hits = Arc::new(AtomicU64::new(0));
        let server = {
            let sidecar_hits = sidecar_hits.clone();
            let file_hits = file_hits.clone();
            let server_body = body.clone();
            spawn_server(
                move |headers, _| match headers.get(":path").map(String::as_str) {
                    Some("/negative.jar.sha1") => {
                        let hit = sidecar_hits.fetch_add(1, Ordering::SeqCst) + 1;
                        if hit == 1 {
                            TestResponse::status(404)
                        } else {
                            TestResponse::ok(hash_text.as_bytes())
                        }
                    }
                    Some("/negative.jar") => {
                        file_hits.fetch_add(1, Ordering::SeqCst);
                        TestResponse::ok(&server_body)
                    }
                    _ => TestResponse::status(404),
                },
            )
            .await
        };
        let dir = test_dir("negative-sidecar");
        let item = Download {
            url: server.url_for("/negative.jar"),
            path: dir.join("negative.jar"),
            sha1: None,
            sha512: None,
            size: Some(body.len() as u64),
            max_size: None,
        };
        let progress: ProgressFn = Arc::new(|_, _, _| {});
        ensure_all_with_policy(
            &test_client(),
            "test",
            vec![item.clone()],
            Verify::Size,
            1,
            &progress,
            fast_policy(),
        )
        .await
        .unwrap();
        assert_eq!(sidecar_hits.load(Ordering::SeqCst), 1);
        assert_eq!(file_hits.load(Ordering::SeqCst), 1);
        ensure_all_with_policy(
            &test_client(),
            "test",
            vec![item],
            Verify::Hash,
            1,
            &progress,
            fast_policy(),
        )
        .await
        .unwrap();
        assert_eq!(
            sidecar_hits.load(Ordering::SeqCst),
            2,
            "hash verification must revalidate a cached 404"
        );
        assert_eq!(
            file_hits.load(Ordering::SeqCst),
            1,
            "the revalidated hash matches the existing file"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn expired_negative_sidecar_cache_entries_are_refetched() {
        let body = b"expired negative cache bytes".to_vec();
        let hash_text = format!("{}  expired.jar\n", hex::encode(Sha1::digest(&body)));
        let server_body = body.clone();
        let server =
            spawn_server(
                move |headers, _| match headers.get(":path").map(String::as_str) {
                    Some("/expired.jar.sha1") => TestResponse::ok(hash_text.as_bytes()),
                    Some("/expired.jar") => TestResponse::ok(&server_body),
                    _ => TestResponse::status(404),
                },
            )
            .await;
        cache_maven_hash_at(&server.url_for("/expired.jar.sha1"), None, UNIX_EPOCH);
        let dir = test_dir("expired-negative-sidecar");
        let item = Download {
            url: server.url_for("/expired.jar"),
            path: dir.join("expired.jar"),
            sha1: None,
            sha512: None,
            size: Some(body.len() as u64),
            max_size: None,
        };
        let progress: ProgressFn = Arc::new(|_, _, _| {});
        ensure_all_with_policy(
            &test_client(),
            "test",
            vec![item],
            Verify::Size,
            1,
            &progress,
            fast_policy(),
        )
        .await
        .unwrap();
        assert!(
            server
                .paths
                .lock()
                .unwrap()
                .iter()
                .any(|path| path == "/expired.jar.sha1"),
            "the expired negative entry was not revalidated: {:?}",
            server.paths.lock().unwrap()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn hash_verify_falls_back_to_size_when_the_sidecar_returns_5xx() {
        let body = b"cached bytes despite sidecar failure";
        let server = spawn_server(
            |headers, _| match headers.get(":path").map(String::as_str) {
                Some("/lib.jar.sha1") => TestResponse::status(503),
                Some("/lib.jar") => TestResponse::ok(body),
                _ => TestResponse::status(404),
            },
        )
        .await;
        let dir = test_dir("sidecar-5xx");
        let path = dir.join("lib.jar");
        std::fs::write(&path, body).unwrap();
        let item = Download {
            url: server.url_for("/lib.jar"),
            path,
            sha1: None,
            sha512: None,
            size: Some(body.len() as u64),
            max_size: None,
        };
        let progress: ProgressFn = Arc::new(|_, _, _| {});
        ensure_all_with_policy(
            &test_client(),
            "test",
            vec![item],
            Verify::Hash,
            1,
            &progress,
            fast_policy(),
        )
        .await
        .unwrap();
        assert_eq!(
            server.hits.load(Ordering::SeqCst),
            1,
            "sidecars get one short attempt"
        );
        assert_eq!(
            server.paths.lock().unwrap().as_slice(),
            ["/lib.jar.sha1".to_string()]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn strict_verify_fails_when_the_sidecar_is_unavailable() {
        let server = spawn_server(
            |headers, _| match headers.get(":path").map(String::as_str) {
                Some("/evil.jar.sha1") => TestResponse::status(503),
                Some("/evil.jar") => TestResponse::ok(b"good"),
                _ => TestResponse::status(404),
            },
        )
        .await;
        let dir = test_dir("sidecar-strict");
        let path = dir.join("evil.jar");
        std::fs::write(&path, b"evil").unwrap();
        let item = Download {
            url: server.url_for("/evil.jar"),
            path: path.clone(),
            sha1: None,
            sha512: None,
            size: Some(4),
            max_size: None,
        };
        let progress: ProgressFn = Arc::new(|_, _, _| {});
        let err = ensure_all_with_policy(
            &test_client(),
            "test",
            vec![item],
            Verify::Strict,
            1,
            &progress,
            fast_policy(),
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("could not verify"), "{err:#}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn hash_verify_falls_back_to_size_when_the_sidecar_cannot_connect() {
        let body = b"cached bytes despite connect failure";
        let dir = test_dir("sidecar-connect failure");
        let path = dir.join("lib.jar");
        std::fs::write(&path, body).unwrap();
        let item = Download {
            url: format!("http://127.0.0.1:{}/lib.jar", closed_port()),
            path,
            sha1: None,
            sha512: None,
            size: Some(body.len() as u64),
            max_size: None,
        };
        let progress: ProgressFn = Arc::new(|_, _, _| {});
        ensure_all_with_policy(
            &test_client(),
            "test",
            vec![item],
            Verify::Hash,
            1,
            &progress,
            fast_policy(),
        )
        .await
        .unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn hash_verify_falls_back_to_size_when_the_sidecar_stalls() {
        let body = b"cached bytes despite sidecar stall";
        let server = spawn_server(|headers, _| {
            if headers
                .get(":path")
                .is_some_and(|path| path == "/lib.jar.sha1")
            {
                let mut response = TestResponse::ok(b"unfinished sha1");
                response.close_after = Some(0);
                response.stall = true;
                response
            } else {
                TestResponse::status(404)
            }
        })
        .await;
        let dir = test_dir("sidecar-stall");
        let path = dir.join("lib.jar");
        std::fs::write(&path, body).unwrap();
        let item = Download {
            url: server.url_for("/lib.jar"),
            path,
            sha1: None,
            sha512: None,
            size: Some(body.len() as u64),
            max_size: None,
        };
        let progress: ProgressFn = Arc::new(|_, _, _| {});
        ensure_all_with_policy(
            &test_client(),
            "test",
            vec![item],
            Verify::Hash,
            1,
            &progress,
            fast_policy(),
        )
        .await
        .unwrap();
        assert_eq!(
            server.hits.load(Ordering::SeqCst),
            1,
            "stalled sidecars are not retried"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    fn open_without_delete_sharing(path: &Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(path)
            .unwrap()
    }

    #[cfg(windows)]
    #[tokio::test(flavor = "current_thread")]
    async fn final_rename_does_not_block_the_tokio_worker() {
        let server = spawn_server(move |_, _| TestResponse::ok(b"finished bytes")).await;
        let dir = test_dir("blocking-rename");
        let path = dir.join("file.bin");
        std::fs::write(&path, b"stale bytes").unwrap();
        let locked = open_without_delete_sharing(&path);
        let item = download(server.url(), path, b"finished bytes");
        let watchdog_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let watchdog = watchdog_done.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            watchdog.store(true, Ordering::SeqCst);
        });
        let _ = fetch_with_retry(&test_client(), &item, fast_policy()).await;
        assert!(
            watchdog_done.load(Ordering::SeqCst),
            "the rename retry loop blocked the Tokio worker"
        );
        drop(locked);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn retry_after_http_date_delays_the_retry() {
        let retry_at = httpdate::fmt_http_date(SystemTime::now() + Duration::from_secs(2));
        let server = spawn_server(move |_, hit| {
            if hit == 1 {
                let mut response = TestResponse::status(429);
                response
                    .headers
                    .push(("Retry-After".into(), retry_at.clone()));
                response
            } else {
                TestResponse::ok(b"after the date")
            }
        })
        .await;
        let dir = test_dir("retry-date");
        let path = dir.join("file.bin");
        let item = download(server.url(), path, b"after the date");
        let started = Instant::now();
        fetch_with_retry(&test_client(), &item, fast_policy())
            .await
            .unwrap();
        assert!(
            started.elapsed() >= Duration::from_millis(700),
            "finished too early: {:?}",
            started.elapsed()
        );
        assert_eq!(server.hits.load(Ordering::SeqCst), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn request_errors_redact_query_strings() {
        let server = spawn_server(move |_, _| {
            let mut response = TestResponse::status(301);
            response
                .headers
                .push(("Location".into(), "/file.bin?access_token=hunter2".into()));
            response
        })
        .await;
        let dir = test_dir("redacted-url");
        let path = dir.join("file.bin");
        let item = download(
            format!("{}?access_token=hunter2", server.url()),
            path,
            b"never downloaded",
        );
        let error = fetch_with_retry(&test_client(), &item, fast_policy())
            .await
            .unwrap_err();
        let text = format!("{:#}", error.error);
        assert!(!text.contains("hunter2"), "{text}");
        assert!(!text.contains("access_token"), "{text}");
        assert!(text.contains("http://127.0.0.1"), "{text}");
        assert!(text.contains("/file.bin"), "{text}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn redacted_urls_keep_only_scheme_host_port_and_path() {
        assert_eq!(
            redacted_url("https://user:secret@example.com:8443/files/mod.jar?token=hunter2#frag"),
            "https://example.com:8443/files/mod.jar"
        );
        assert_eq!(
            parse_retry_after_value("3600", SystemTime::now()),
            Some(RETRY_AFTER_CAP)
        );
    }

    #[test]
    fn retry_backoff_is_capped_jittered_and_honours_retry_after() {
        let policy = fast_policy();
        for _ in 0..20 {
            let first = backoff_delay(policy, 0, None);
            assert!(first >= Duration::from_millis(1) && first <= Duration::from_millis(2));
            let later = backoff_delay(policy, 20, None);
            assert!(later >= Duration::from_millis(4) && later <= Duration::from_millis(8));
            let retry_after = backoff_delay(policy, 0, Some(Duration::from_millis(20)));
            assert!(retry_after >= Duration::from_millis(20));
        }
    }
}
