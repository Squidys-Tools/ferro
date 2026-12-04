//! Parallel, hash-verified downloads. Files are written to `<name>.part` and renamed only after the hash checks out,
//! so an interrupted run never leaves a corrupt file behind and the next run simply resumes the missing set.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures_util::{StreamExt, TryStreamExt, stream};
use sha1::{Digest, Sha1};
use tokio::io::AsyncWriteExt;

#[derive(Debug, Clone)]
pub struct Download {
    pub url: String,
    pub path: PathBuf,
    pub sha1: Option<String>,
    pub size: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verify {
    /// Trust files that exist with the expected size. Cheap enough to run on every launch.
    Size,
    /// Re-hash every existing file.
    Hash,
}

pub type ProgressFn = Arc<dyn Fn(&str, u64, u64) + Send + Sync>;

pub fn client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .user_agent(crate::USER_AGENT)
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(30))
        .pool_max_idle_per_host(64)
}

pub fn client() -> reqwest::Client {
    client_builder().build().expect("http client")
}

pub async fn get_json<T: serde::de::DeserializeOwned>(http: &reqwest::Client, url: &str) -> Result<T> {
    let bytes = http.get(url).send().await?.error_for_status()?.bytes().await?;
    serde_json::from_slice(&bytes).with_context(|| format!("parsing {url}"))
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
    let mut seen = HashSet::new();
    let items: Vec<_> = items.into_iter().filter(|d| seen.insert(d.path.clone())).collect();
    let missing = tokio::task::spawn_blocking(move || {
        items.into_iter().filter(|d| !is_present(d, verify)).collect::<Vec<_>>()
    })
    .await?;

    let total = missing.len() as u64;
    if total == 0 {
        return Ok(());
    }
    let done = &AtomicU64::new(0);
    progress(stage, 0, total);
    stream::iter(missing)
        .map(|d| async move {
            fetch_with_retry(http, &d).await?;
            progress(stage, done.fetch_add(1, Ordering::Relaxed) + 1, total);
            anyhow::Ok(())
        })
        .buffer_unordered(concurrency)
        .try_collect::<()>()
        .await
}

fn is_present(d: &Download, verify: Verify) -> bool {
    let Ok(meta) = std::fs::metadata(&d.path) else { return false };
    if d.size.is_some_and(|s| s != meta.len()) {
        return false;
    }
    match (verify, &d.sha1) {
        (Verify::Hash, Some(expected)) => sha1_file(&d.path).is_ok_and(|h| h.eq_ignore_ascii_case(expected)),
        _ => true,
    }
}

pub fn sha1_file(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha1::new();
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

async fn fetch_with_retry(http: &reqwest::Client, d: &Download) -> Result<()> {
    let mut attempt = 0;
    loop {
        match fetch(http, d).await {
            Ok(()) => return Ok(()),
            Err(_) if attempt < 3 => {
                attempt += 1;
                tokio::time::sleep(Duration::from_millis(250 * (1 << attempt))).await;
            }
            Err(e) => return Err(e.context(format!("downloading {}", d.url))),
        }
    }
}

async fn fetch(http: &reqwest::Client, d: &Download) -> Result<()> {
    if let Some(parent) = d.path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let mut part = d.path.clone().into_os_string();
    part.push(".part");
    let part = PathBuf::from(part);

    let mut resp = http.get(&d.url).send().await?.error_for_status()?;
    let mut file = tokio::fs::File::create(&part).await?;
    let mut hasher = Sha1::new();
    let mut len = 0u64;
    while let Some(chunk) = resp.chunk().await? {
        hasher.update(&chunk);
        len += chunk.len() as u64;
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    drop(file);

    if let Some(size) = d.size.filter(|&s| s != len) {
        let _ = tokio::fs::remove_file(&part).await;
        bail!("size mismatch: expected {size}, got {len}");
    }
    let actual = hex::encode(hasher.finalize());
    if let Some(expected) = d.sha1.as_deref().filter(|e| !e.eq_ignore_ascii_case(&actual)) {
        let _ = tokio::fs::remove_file(&part).await;
        bail!("sha1 mismatch: expected {expected}, got {actual}");
    }
    tokio::fs::rename(&part, &d.path).await?;
    Ok(())
}
