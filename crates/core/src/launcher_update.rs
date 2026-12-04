//! The launcher's own release check. It reads GitCafe's public latest-release endpoint and never downloads anything.

use anyhow::Result;
use serde::Deserialize;

pub const LATEST_RELEASE_URL: &str = "https://git.cafe/api/repos/squidllee/ferro/releases/latest";
pub const RELEASES_PAGE_URL: &str = "https://git.cafe/squidllee/ferro/releases";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LauncherUpdate {
    pub version: String,
    pub url: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Release {
    tag_name: String,
}

/// Numeric comparison of tags such as `v0.2.0` or `0.2`; anything else is ignored rather than guessed.
pub fn is_newer_version(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(candidate), Some(current)) => candidate > current,
        _ => false,
    }
}

fn parse_version(version: &str) -> Option<[u64; 3]> {
    let version = version.trim().trim_start_matches(['v', 'V']);
    let core = version.split(['-', '+']).next()?;
    let mut parts = [0; 3];
    let mut count = 0;
    for part in core.split('.') {
        if count >= parts.len() || part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        parts[count] = part.parse().ok()?;
        count += 1;
    }
    (count > 0).then_some(parts)
}

pub async fn latest_release(http: &reqwest::Client) -> Result<Option<LauncherUpdate>> {
    latest_release_from(http, LATEST_RELEASE_URL, crate::LAUNCHER_VERSION).await
}

async fn latest_release_from(http: &reqwest::Client, url: &str, current: &str) -> Result<Option<LauncherUpdate>> {
    let response = http.get(url).send().await?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let release: Release = response.error_for_status()?.json().await?;
    let version = release.tag_name.trim_start_matches(['v', 'V']).to_string();
    Ok(is_newer_version(&version, current).then(|| LauncherUpdate { version, url: RELEASES_PAGE_URL.to_string() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_release_versions() {
        assert!(is_newer_version("v0.2.0", "0.1.0"));
        assert!(is_newer_version("0.2", "0.1.9"));
        assert!(is_newer_version("1.0.0", "0.99.99"));
        assert!(!is_newer_version("0.1.0", "0.1.0"));
        assert!(!is_newer_version("v0.1.0", "0.2.0"));
        assert!(!is_newer_version("release-notes", "0.1.0"));
        assert!(!is_newer_version("0.1.0.1", "0.1.0"));
    }

    fn serve_once(body: &'static str, status: &'static str) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind test server");
        let url = format!("http://{}", listener.local_addr().expect("server address"));
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept test request");
            let mut request = [0; 2048];
            let _ = stream.read(&mut request);
            write!(stream, "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).expect("write test response");
        });
        url
    }

    fn run<T>(future: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread().enable_all().build().expect("test runtime").block_on(future)
    }

    #[test]
    fn latest_release_reports_only_newer_tags() {
        let url = serve_once(r#"{"tagName":"v99.0.0"}"#, "200 OK");
        let client = crate::download::client();
        let update = run(latest_release_from(&client, &url, "0.1.0")).unwrap().unwrap();
        assert_eq!(update.version, "99.0.0");
        assert_eq!(update.url, RELEASES_PAGE_URL);

        let url = serve_once(r#"{"tagName":"v0.1.0"}"#, "200 OK");
        assert!(run(latest_release_from(&client, &url, "0.1.0")).unwrap().is_none());
    }

    #[test]
    fn missing_latest_release_is_not_an_error() {
        let url = serve_once("not found", "404 Not Found");
        let client = crate::download::client();
        assert!(run(latest_release_from(&client, &url, "0.1.0")).unwrap().is_none());
    }
}
