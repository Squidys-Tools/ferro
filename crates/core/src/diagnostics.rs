//! Built-in diagnostics collection, redaction, zip bundle export, and GitCafe issue URL generation.
//!
//! Nothing is sent or uploaded automatically: collection runs locally, strips secrets/PII/usernames/server IPs,
//! and produces either a redacted preview + prefilled GitCafe issue URL or a user-saved `.zip` bundle.
//!
//! Redaction threat model: this protects against accidental leaks of secrets that real software
//! (Minecraft, loaders, mods, the JVM, or ferro itself) prints into logs before the user previews
//! and chooses to submit a diagnostics bundle. Realistic secret forms must be caught and must fail
//! closed. It is not meant to defeat someone who deliberately obfuscates a secret in a log they
//! control: they already have the secret. Cheap normalisation still strips control/format tricks,
//! but deliberately disguised keys (for example mathematical alphanumeric letters or a key split by
//! control characters) are out of scope beyond that normalisation. Exact-shape diagnostic carve-outs
//! are therefore kept narrow, and ambiguous lines prefer whole-line redaction over partial guessing.

use std::borrow::Cow;
use std::collections::{HashSet, VecDeque};
use std::io::{BufRead, BufReader, Cursor, Write};
use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context, Result};
use serde::Serialize;

use crate::content::{self, ContentKind};
use crate::instance::{Instance, unix_now};
use crate::java_manage::JavaOverview;
use crate::logs;
use crate::servers::{self, ServerAddress};
use crate::{LAUNCHER_NAME, LAUNCHER_VERSION};

pub const ISSUE_NEW_URL: &str = "https://git.cafe/squidllee/ferro/issues/new";
/// Matches `t3 triage`'s URL budget so browsers and proxies never reject a prefilled issue link.
pub const MAX_ISSUE_URL_LEN: usize = 6_000;

const MAX_LOG_TAIL_BYTES: usize = 64 * 1024;
const MAX_CRASH_BYTES: usize = 64 * 1024;
const STREAM_BUF_BYTES: usize = 64 * 1024;
const MAX_EXCERPT_LINES: usize = 50;
const MAX_EXCERPT_BYTES: usize = 3_000;
const MAX_MODS_IN_BUNDLE: usize = 500;
const MAX_MODS_IN_MARKDOWN: usize = 60;
const MAX_LAUNCHER_ERRORS: usize = 32;
const MAX_ERROR_SOURCE_BYTES: usize = 128;
const MAX_ERROR_MESSAGE_BYTES: usize = 2_048;
const MAX_ISSUE_TITLE_ENCODED_LEN: usize = 512;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LauncherError {
    pub timestamp: u64,
    pub source: String,
    pub message: String,
}

fn truncate_bytes_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let ellipsis = "...";
    if max_bytes <= ellipsis.len() {
        let mut end = max_bytes;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        return s[..end].to_string();
    }
    let mut end = max_bytes - ellipsis.len();
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{ellipsis}", &s[..end])
}

/// Bounded in-memory ring buffer of recent launcher errors so diagnostics can include them without writing a log file.
#[derive(Debug, Default)]
pub struct ErrorLog {
    entries: Mutex<VecDeque<LauncherError>>,
}

impl ErrorLog {
    pub fn record(&self, source: impl Into<String>, message: impl Into<String>) {
        let message = message.into();
        let trimmed = message.trim();
        if trimmed.is_empty() {
            return;
        }
        let source = source.into();
        let mut entries = self.entries.lock().expect("error log lock");
        if entries.len() >= MAX_LAUNCHER_ERRORS {
            entries.pop_front();
        }
        entries.push_back(LauncherError {
            timestamp: unix_now(),
            source: truncate_bytes_utf8(source.trim(), MAX_ERROR_SOURCE_BYTES),
            message: truncate_bytes_utf8(trimmed, MAX_ERROR_MESSAGE_BYTES),
        });
    }

    pub fn snapshot(&self) -> Vec<LauncherError> {
        self.entries.lock().expect("error log lock").iter().cloned().collect()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SystemInfo {
    pub launcher_name: String,
    pub launcher_version: String,
    pub demo: bool,
    pub os: String,
    pub arch: String,
    pub cpu: String,
    pub cpu_cores: usize,
    pub memory_mb: Option<u32>,
    pub gpus: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct JavaRuntimeDiag {
    pub component: String,
    pub version: String,
    pub major: u32,
    pub vendor: String,
    pub arch: String,
    pub dir: String,
    pub used_by: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct JavaInstallDiag {
    pub version: String,
    pub major: u32,
    pub vendor: String,
    pub arch: String,
    pub source: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModDiag {
    pub title: String,
    pub file_name: String,
    pub kind: String,
    pub version: Option<String>,
    pub project_id: Option<String>,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstanceDiag {
    pub id: String,
    pub name: String,
    pub minecraft: String,
    pub loader: String,
    pub loader_version: Option<String>,
    pub modpack: Option<String>,
    pub memory_min_mb: u32,
    pub memory_max_mb: u32,
    pub java_path: Option<String>,
    pub extra_args: Vec<String>,
    pub window: Option<String>,
    pub server_count: usize,
    pub mod_count: usize,
    pub resourcepack_count: usize,
    pub shader_count: usize,
    pub mods: Vec<ModDiag>,
    pub mods_omitted: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct LogExcerpt {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub total_size: u64,
    pub truncated: bool,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AnalysisFinding {
    pub source: String,
    pub kind: String,
    pub title: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiagnosticsReport {
    pub generated_at: u64,
    pub system: SystemInfo,
    pub java_runtimes: Vec<JavaRuntimeDiag>,
    pub java_installs: Vec<JavaInstallDiag>,
    pub instance: Option<InstanceDiag>,
    pub analysis: Vec<AnalysisFinding>,
    pub launcher_errors: Vec<LauncherError>,
    pub crash_report: Option<LogExcerpt>,
    pub game_output: Option<LogExcerpt>,
    pub latest_log: Option<LogExcerpt>,
    #[serde(skip)]
    redactor: Redactor,
}

/// One extra file that will be written into the `.zip` bundle in addition to `report.md`.
#[derive(Debug, Clone, Serialize)]
pub struct BundlePart {
    pub path: String,
    pub label: String,
    pub bytes: usize,
    pub content: String,
}

/// Compact payload sent to the UI for live preview and editing in the Report a problem dialog.
#[derive(Debug, Clone, Serialize)]
pub struct DiagnosticsPreview {
    pub snapshot_id: String,
    pub suggested_title: String,
    pub instance: Option<String>,
    pub instance_name: Option<String>,
    pub summary_line: String,
    pub body_details: String,
    pub has_crash_report: bool,
    pub problem_count: usize,
    pub error_count: usize,
    pub initial_url_truncated: bool,
    pub bundle_extras: Vec<BundlePart>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueUrl {
    pub url: String,
    pub truncated: bool,
}

// ---------------------------------------------------------------------------------------------------------------
// Redaction

const MAX_UNESCAPE_PASSES: usize = 16;
const MAX_MULTILINE_SECRET_LINES: usize = 4_096;
const MAX_EXPECTING_VALUE_BLANK_LINES: usize = 8;

const SENSITIVE_KEY_WORDS: &[&str] = &[
    "password",
    "passwd",
    "passphrase",
    "pwd",
    "pass",
    "secret",
    "token",
    "jwt",
    "otp",
    "signature",
    "sig",
    "apikey",
    "accesskey",
    "secretkey",
    "signingkey",
    "encryptionkey",
    "accountkey",
    "authkey",
    "authtoken",
    "credential",
    "credentials",
    "auth",
    "authorization",
    "session",
    "sessionid",
    "sessiontoken",
    "cookie",
    "bearer",
    "private",
    "accesstoken",
    "refreshtoken",
    "clienttoken",
    "clientsecret",
    "proxypassword",
    "proxyuser",
    "proxypass",
    "privatekey",
    "msaclientid",
    "xuid",
    "ticket",
    "xsts",
    "userhash",
    "xbltoken",
];

/// Zero-allocation iterator splitting a key name on non-alphanumeric separators and camelCase / acronym boundaries.
struct KeyWords<'a> {
    s: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> KeyWords<'a> {
    fn new(s: &'a str) -> Self {
        Self { s, bytes: s.as_bytes(), pos: 0 }
    }
}

impl<'a> Iterator for KeyWords<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        let len = self.bytes.len();
        while self.pos < len && !self.bytes[self.pos].is_ascii_alphanumeric() {
            self.pos += 1;
        }
        if self.pos >= len {
            return None;
        }
        let start = self.pos;
        self.pos += 1;
        while self.pos < len && self.bytes[self.pos].is_ascii_alphanumeric() {
            let prev = self.bytes[self.pos - 1];
            let curr = self.bytes[self.pos];
            let next = self.bytes.get(self.pos + 1).copied();
            let camel_split = (prev.is_ascii_lowercase() || prev.is_ascii_digit()) && curr.is_ascii_uppercase();
            let acronym_split =
                prev.is_ascii_uppercase() && curr.is_ascii_uppercase() && next.is_some_and(|n| n.is_ascii_lowercase());
            if camel_split || acronym_split {
                break;
            }
            self.pos += 1;
        }
        Some(&self.s[start..self.pos])
    }
}

fn matches_sensitive_joined(parts: &[&str]) -> bool {
    let total: usize = parts.iter().map(|s| s.len()).sum();
    if total == 0 || total > 32 {
        return false;
    }
    let mut buf = [0u8; 32];
    let mut pos = 0;
    for part in parts {
        for &b in part.as_bytes() {
            buf[pos] = b.to_ascii_lowercase();
            pos += 1;
        }
    }
    let joined = &buf[..total];
    SENSITIVE_KEY_WORDS.iter().any(|w| w.as_bytes() == joined)
}

fn is_sensitive_key_segment(seg: &str) -> bool {
    if seg.is_empty() {
        return false;
    }
    let mut prev2: Option<&str> = None;
    let mut prev1: Option<&str> = None;
    for word in KeyWords::new(seg) {
        if SENSITIVE_KEY_WORDS.iter().any(|w| word.eq_ignore_ascii_case(w)) {
            return true;
        }
        if let Some(p1) = prev1
            && matches_sensitive_joined(&[p1, word])
        {
            return true;
        }
        if let (Some(p2), Some(p1)) = (prev2, prev1)
            && matches_sensitive_joined(&[p2, p1, word])
        {
            return true;
        }
        prev2 = prev1;
        prev1 = Some(word);
    }
    false
}

/// A key is sensitive when any dot-separated segment (or two/three adjacent segments joined, like
/// `access.token`) is. There are no class-name, package or file-extension exemptions: `AuthClient`,
/// `com.example.Password` and `token.json` used as keys are all sensitive. Stack frames and
/// exception headers are kept by their own exact-shape carve-outs instead.
fn is_sensitive_key(key: &str) -> bool {
    let mut prev2: Option<&str> = None;
    let mut prev1: Option<&str> = None;
    for seg in key.split('.') {
        if is_sensitive_key_segment(seg) {
            return true;
        }
        if let Some(p1) = prev1
            && matches_sensitive_joined(&[p1, seg])
        {
            return true;
        }
        if let (Some(p2), Some(p1)) = (prev2, prev1)
            && matches_sensitive_joined(&[p2, p1, seg])
        {
            return true;
        }
        prev2 = prev1;
        prev1 = Some(seg);
    }
    false
}

fn is_bare_space_sensitive_key(key: &str) -> bool {
    if key.contains('.') || key.is_empty() {
        return false;
    }
    // Single-word prose words (`auth`, `session`, `private`, `sig`) need a separator (`:`/`=`) or compound name.
    if key.eq_ignore_ascii_case("auth")
        || key.eq_ignore_ascii_case("session")
        || key.eq_ignore_ascii_case("private")
        || key.eq_ignore_ascii_case("sig")
    {
        return false;
    }
    is_sensitive_key_segment(key)
}

const COMMON_USERNAME_WORDS: &[&str] = &[
    "missing",
    "fabric",
    "forge",
    "quilt",
    "neoforge",
    "vanilla",
    "minecraft",
    "java",
    "user",
    "users",
    "admin",
    "administrator",
    "guest",
    "public",
    "default",
    "default user",
    "all users",
    "system",
    "root",
    "owner",
    "home",
    "shared",
    "windows",
    "desktop",
    "server",
    "client",
    "player",
    "steve",
    "alex",
    "game",
    "test",
    "demo",
    "local",
    "main",
    "info",
    "warn",
    "error",
    "debug",
    "logs",
    "mods",
    "ferro",
    "data",
    "temp",
    "file",
    "files",
    "none",
    "null",
    "true",
    "false",
    "name",
    "host",
    "port",
    "path",
    "config",
    "settings",
    "update",
    "version",
    "build",
    "release",
    "crash",
    "report",
    "world",
    "save",
    "saves",
    "loader",
    "launcher",
    "service",
    "services",
    "thread",
    "render",
    "latest",
    "output",
];

fn should_redact_username(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.chars().count() < 4 {
        return false;
    }
    !COMMON_USERNAME_WORDS.iter().any(|w| w.eq_ignore_ascii_case(trimmed))
}

fn profile_leaf_username(profile: &str) -> Option<String> {
    let norm = profile.trim().trim_end_matches(['\\', '/']).replace('\\', "/");
    let parts: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() >= 2 {
        let parent = parts[parts.len() - 2];
        let leaf = parts[parts.len() - 1];
        if parent.eq_ignore_ascii_case("users") || parent.eq_ignore_ascii_case("home") {
            return Some(leaf.to_string());
        }
    }
    None
}

fn percent_encode_path_keep_slashes(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + path.len() / 4);
    for &b in path.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/' | b':') {
            out.push(b as char);
        } else {
            out.push('%');
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0xF) as usize] as char);
        }
    }
    out
}

const SECRET_PREFIXES: &[&str] = &[
    "github_pat_",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "xoxr-",
    "AIza",
    "AKIA",
    "ASIA",
    "sk-",
];

fn fold_char(c: char) -> impl Iterator<Item = char> {
    let normalized = if c == '\u{03C2}' { '\u{03C3}' } else { c };
    normalized.to_lowercase()
}

fn per_char_fold(s: &str) -> String {
    s.chars().flat_map(fold_char).collect()
}

#[derive(Debug, Clone)]
struct CasePattern {
    raw: String,
    variants: Vec<String>,
    folded: String,
    ascii_only: bool,
}

impl CasePattern {
    fn new(raw: String) -> Self {
        let mut variants = Vec::new();
        let mut push_variant = |v: String| {
            if !v.is_empty() && !variants.iter().any(|existing| existing == &v) {
                variants.push(v);
            }
        };
        push_variant(raw.clone());
        push_variant(raw.to_lowercase());
        push_variant(raw.to_uppercase());
        let folded = per_char_fold(&raw);
        push_variant(folded.clone());
        push_variant(raw.chars().flat_map(char::to_uppercase).collect());
        push_variant(raw.chars().map(|c| fold_char(c).next().unwrap_or(c)).collect());
        variants.sort_by_key(|v| std::cmp::Reverse(v.len()));
        let ascii_only = variants.iter().all(|v| v.is_ascii()) && folded.is_ascii();
        Self { raw, variants, folded, ascii_only }
    }
}

#[derive(Debug, Clone)]
pub struct Redactor {
    user_profiles: Vec<CasePattern>,
    usernames: Vec<CasePattern>,
    short_stems: Vec<String>,
    server_hosts: Vec<String>,
    literal_secrets: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuoteState {
    None,
    Double,
    Single,
    TripleDouble,
    TripleSingle,
    BlockComment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MultilineState {
    Normal,
    InPemPrivateKey,
    InTripleQuote { quote: u8 },
    InContainer { open: u8, close: u8, depth: usize, quote: QuoteState },
    InYamlBlock { key_indent: usize },
    ExpectingValue,
    RedactingRestOfFile,
}

struct RedactedLineOut<'b> {
    notice: Option<String>,
    line: Option<Cow<'b, str>>,
}

/// Stateful line-by-line redactor that carries multiline secret blocks (PEM, TOML `"""`/`'''`,
/// multiline containers, YAML block scalars, dangling keys) across arbitrary file sizes in O(1) memory.
struct StreamRedactor<'a> {
    redactor: &'a Redactor,
    state: MultilineState,
    suppressed_lines: usize,
    expecting_blank_lines: usize,
    in_mod_list: bool,
    pending_key_frag: Option<String>,
}

fn windows_short_name_stem(name: &str) -> Option<String> {
    let trimmed = name.trim();
    let needs_short = trimmed.len() > 8
        || trimmed.bytes().any(|b| matches!(b, b' ' | b'.' | b'\'' | b'+'));
    if !needs_short {
        return None;
    }
    let stem: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .take(6)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    (stem.len() >= 4).then_some(stem)
}

impl Redactor {
    pub fn from_env(server_hosts: Vec<String>, mut literal_secrets: Vec<String>) -> Self {
        let mut profiles = Vec::new();
        for var in ["USERPROFILE", "HOME"] {
            if let Ok(val) = std::env::var(var) {
                let trimmed = val.trim().trim_end_matches(['\\', '/']);
                if !trimmed.is_empty() {
                    profiles.push(trimmed.to_string());
                }
            }
        }
        let mut usernames = Vec::new();
        if let Some(win_user) = crate::sys::current_username() {
            usernames.push(win_user);
        }
        for var in ["USERNAME", "USER", "COMPUTERNAME"] {
            if let Ok(val) = std::env::var(var) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    usernames.push(trimmed.to_string());
                }
            }
        }
        for var in ["FERRO_MSA_CLIENT_ID", crate::curseforge::KEY_ENV] {
            if let Ok(value) = std::env::var(var) {
                let trimmed = value.trim();
                if !trimmed.is_empty() {
                    literal_secrets.push(trimmed.to_string());
                }
            }
        }
        // The key compiled into this build never appears in a report either.
        literal_secrets.extend(crate::curseforge::compiled_key().map(str::to_string));
        Self::with_details(profiles, usernames, server_hosts, literal_secrets)
    }

    pub fn new(user_profiles: Vec<String>, server_hosts: Vec<String>) -> Self {
        Self::with_details(user_profiles, Vec::new(), server_hosts, Vec::new())
    }

    pub fn with_details(
        user_profiles: Vec<String>,
        mut raw_usernames: Vec<String>,
        server_hosts: Vec<String>,
        raw_secrets: Vec<String>,
    ) -> Self {
        let mut profiles: Vec<CasePattern> = Vec::new();
        let mut push_profile = |v: String| {
            if v.is_empty() {
                return;
            }
            let pat = CasePattern::new(v);
            if !profiles.iter().any(|e| e.folded == pat.folded && e.raw == pat.raw) {
                profiles.push(pat);
            }
        };
        for p in user_profiles {
            let trimmed = p.trim().trim_end_matches(['\\', '/']);
            if trimmed.is_empty() {
                continue;
            }
            if let Some(leaf) = profile_leaf_username(trimmed) {
                raw_usernames.push(leaf);
            }
            let win_bs = trimmed.replace('/', "\\");
            let win_fs = trimmed.replace('\\', "/");
            let json_bs = win_bs.replace('\\', r"\\");
            let uri_fs = percent_encode_path_keep_slashes(&win_fs);
            let uri_fs_colon = uri_fs.replacen(':', "%3A", 1);
            let url_bs = percent_encode(&win_bs);
            let url_fs = percent_encode(&win_fs);
            for variant in [win_bs, win_fs, json_bs, uri_fs, uri_fs_colon, url_bs.clone(), url_fs.clone()] {
                push_profile(variant);
            }
            if trimmed.contains(' ') {
                push_profile(url_bs.replace("%20", "+"));
                push_profile(url_fs.replace("%20", "+"));
            }
        }
        profiles.sort_by_key(|a| std::cmp::Reverse(a.raw.len()));

        let mut usernames: Vec<CasePattern> = Vec::new();
        let mut short_stems: Vec<String> = Vec::new();
        let mut push_user = |v: String| {
            if v.is_empty() {
                return;
            }
            let pat = CasePattern::new(v);
            if !usernames.iter().any(|e| e.folded == pat.folded && e.raw == pat.raw) {
                usernames.push(pat);
            }
        };
        for u in raw_usernames {
            let trimmed = u.trim();
            if should_redact_username(trimmed) {
                push_user(trimmed.to_string());
                if !trimmed.contains(' ') && trimmed.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-')) {
                    push_user(format!("{trimmed}PC"));
                }
                if trimmed.contains(' ') {
                    push_user(trimmed.replace(' ', "+"));
                    push_user(trimmed.replace(' ', "_"));
                }
                if let Some(stem) = windows_short_name_stem(trimmed)
                    && !short_stems.iter().any(|s| s == &stem)
                {
                    short_stems.push(stem);
                }
                let enc = percent_encode(trimmed);
                if !enc.eq_ignore_ascii_case(trimmed) {
                    push_user(enc);
                }
                let lower = trimmed.to_lowercase();
                if lower != trimmed {
                    let enc_lower = percent_encode(&lower);
                    if !enc_lower.eq_ignore_ascii_case(&lower) {
                        push_user(enc_lower);
                    }
                }
                let upper = trimmed.to_uppercase();
                if upper != trimmed && upper != lower {
                    let enc_upper = percent_encode(&upper);
                    if !enc_upper.eq_ignore_ascii_case(&upper) {
                        push_user(enc_upper);
                    }
                }
            }
        }
        usernames.sort_by_key(|a| std::cmp::Reverse(a.raw.len()));

        let mut hosts = Vec::new();
        for raw in server_hosts {
            let trimmed = raw.trim();
            if trimmed.len() >= 3 && !hosts.iter().any(|e: &String| e.eq_ignore_ascii_case(trimmed)) {
                hosts.push(trimmed.to_string());
            }
            if let Ok(parsed) = ServerAddress::parse(trimmed)
                && parsed.host.len() >= 3
                && !hosts.iter().any(|e: &String| e.eq_ignore_ascii_case(&parsed.host))
            {
                hosts.push(parsed.host);
            }
        }
        hosts.sort_by_key(|a| std::cmp::Reverse(a.len()));

        let mut literal_secrets = Vec::new();
        let mut push_secret = |v: String| {
            if v.len() >= 3 && !literal_secrets.iter().any(|e: &String| e.eq_ignore_ascii_case(&v)) {
                literal_secrets.push(v);
            }
        };
        for s in raw_secrets {
            let trimmed = s.trim();
            if trimmed.len() >= 3 {
                push_secret(trimmed.to_string());
                let enc = percent_encode(trimmed);
                if !enc.eq_ignore_ascii_case(trimmed) {
                    push_secret(enc);
                }
            }
        }
        literal_secrets.sort_by_key(|a| std::cmp::Reverse(a.len()));

        Self { user_profiles: profiles, usernames, short_stems, server_hosts: hosts, literal_secrets }
    }

    fn stream(&self) -> StreamRedactor<'_> {
        StreamRedactor {
            redactor: self,
            state: MultilineState::Normal,
            suppressed_lines: 0,
            expecting_blank_lines: 0,
            in_mod_list: false,
            pending_key_frag: None,
        }
    }

    pub fn redact(&self, input: &str) -> String {
        if input.is_empty() {
            return String::new();
        }
        let had_trailing_nl = input.ends_with('\n');
        let mut stream = self.stream();
        let mut out = String::with_capacity(input.len());
        let mut first = true;
        for line in input.lines() {
            let emitted = stream.redact_line(line);
            if let Some(notice) = emitted.notice {
                if !first {
                    out.push('\n');
                }
                out.push_str(&notice);
                first = false;
            }
            if let Some(redacted) = emitted.line {
                if !first {
                    out.push('\n');
                }
                out.push_str(&redacted);
                first = false;
            }
        }
        if let Some(notice) = stream.finish() {
            if !first {
                out.push('\n');
            }
            out.push_str(&notice);
            first = false;
        }
        if had_trailing_nl && !first {
            out.push('\n');
        }
        if out.contains("-----END ") {
            return redact_orphan_pem_end(&out);
        }
        out
    }

    fn redact_literal_secrets<'a>(&self, input: &'a str) -> Cow<'a, str> {
        if self.literal_secrets.is_empty() {
            return Cow::Borrowed(input);
        }
        let mut current = Cow::Borrowed(input);
        for secret in &self.literal_secrets {
            if let Cow::Owned(replaced) = replace_ascii_case_insensitive_cow(&current, secret, "<redacted>") {
                current = Cow::Owned(replaced);
            }
        }
        if current.contains('\\') || has_percent_hex(&current) || !current.is_ascii() {
            let norm = normalize_for_match(&current);
            for secret in &self.literal_secrets {
                if contains_ascii_case_insensitive(norm.as_bytes(), secret.as_bytes()) {
                    return Cow::Owned("<line redacted: secret>".to_string());
                }
            }
        }
        current
    }

    fn redact_user_profiles<'a>(&self, input: &'a str) -> Cow<'a, str> {
        if self.user_profiles.is_empty() {
            return Cow::Borrowed(input);
        }
        let mut current = Cow::Borrowed(input);
        for profile in &self.user_profiles {
            if let Cow::Owned(replaced) = replace_case_insensitive_path_cow(&current, profile, "%USERPROFILE%") {
                current = Cow::Owned(replaced);
            }
        }
        current
    }

    fn redact_usernames<'a>(&self, input: &'a str) -> Cow<'a, str> {
        if self.usernames.is_empty() && self.short_stems.is_empty() {
            return Cow::Borrowed(input);
        }
        let mut current = Cow::Borrowed(input);
        for user in &self.usernames {
            if let Cow::Owned(replaced) = replace_case_insensitive_word_cow(&current, user, "<redacted-user>") {
                current = Cow::Owned(replaced);
            }
        }
        if !self.short_stems.is_empty() && current.contains('~') {
            for stem in &self.short_stems {
                if let Cow::Owned(replaced) = replace_windows_short_name_cow(&current, stem, "<redacted-user>") {
                    current = Cow::Owned(replaced);
                }
            }
        }
        // Fail closed if any username still appears in the normalized view
        // (for example, `\uXXXX` escapes, percent-encoded ASCII letters, zero-width chars, or fullwidth chars).
        if current.contains('\\') || has_percent_hex(&current) || !current.is_ascii() {
            let norm = normalize_for_match(&current);
            for user in &self.usernames {
                if contains_username_word(&norm, user) {
                    return Cow::Owned("<line redacted: username>".to_string());
                }
            }
            if !self.short_stems.is_empty() && norm.contains('~') {
                for stem in &self.short_stems {
                    if contains_windows_short_name(&norm, stem) {
                        return Cow::Owned("<line redacted: username>".to_string());
                    }
                }
            }
        }
        current
    }

    fn redact_server_hosts<'a>(&self, input: &'a str) -> Cow<'a, str> {
        if self.server_hosts.is_empty() {
            return Cow::Borrowed(input);
        }
        let mut current = Cow::Borrowed(input);
        for host in &self.server_hosts {
            if let Cow::Owned(replaced) = replace_ascii_case_insensitive_bounded_cow(&current, host, "<redacted-server>") {
                current = Cow::Owned(replaced);
            }
        }
        current
    }

    fn scrub_non_key<'a>(&self, input: &'a str) -> Cow<'a, str> {
        if normalized_keyless_secret_hit(input) {
            return Cow::Owned("<line redacted: secret>".to_string());
        }
        let text = self.redact_literal_secrets(input);
        let text = apply_cow(text, |s| self.redact_user_profiles(s));
        let text = apply_cow(text, |s| redact_generic_home_paths(s, &self.usernames));
        let text = apply_cow(text, scrub_keyless_tokens);
        let text = apply_cow(text, redact_parser_location_paths);
        let text = apply_cow(text, |s| self.redact_usernames(s));
        if contains_query_secret(&text) || normalized_keyless_secret_hit(&text) {
            return Cow::Owned("<line redacted: secret>".to_string());
        }
        text
    }

    fn scrub_label(&self, label: &str) -> String {
        let safe = self.redact_literal_secrets(label);
        let safe = apply_cow(safe, |s| self.redact_user_profiles(s));
        let safe = apply_cow(safe, |s| redact_generic_home_paths(s, &self.usernames));
        let safe = apply_cow(safe, |s| self.redact_server_hosts(s));
        let safe = apply_cow(safe, redact_emails);
        let safe = apply_cow(safe, redact_ipv6);
        let safe = apply_cow(safe, redact_ipv4);
        apply_cow(safe, |s| self.redact_usernames(s)).into_owned()
    }

    /// Privacy scrubbing for an already-modelled mod-list row. The row grammar itself rejects
    /// compact secrets and IP-shaped text outside the validated version cell, so the generic
    /// IP/keyless scrubbers are deliberately not run here: `15.3.0.4` is a version in that cell,
    /// not a server address.
    fn scrub_mod_row<'a>(&self, input: &'a str) -> Cow<'a, str> {
        let text = self.redact_literal_secrets(input);
        let text = apply_cow(text, |s| self.redact_user_profiles(s));
        let text = apply_cow(text, |s| redact_generic_home_paths(s, &self.usernames));
        let text = apply_cow(text, |s| self.redact_server_hosts(s));
        apply_cow(text, |s| self.redact_usernames(s))
    }

    /// Exact stack frames have no prose fields; dotted numeric text in a validated jar tail is a
    /// version (`jei.jar:15.3.0.4`), not a server address. Keyless token material is still scrubbed.
    fn scrub_stack_frame<'a>(&self, input: &'a str) -> Cow<'a, str> {
        let text = self.redact_literal_secrets(input);
        let text = apply_cow(text, |s| self.redact_user_profiles(s));
        let text = apply_cow(text, |s| redact_generic_home_paths(s, &self.usernames));
        let text = apply_cow(text, |s| self.redact_server_hosts(s));
        let text = apply_cow(text, scrub_keyless_token_material_in_stack_frame);
        apply_cow(text, |s| self.redact_usernames(s))
    }
}

fn format_redacted_lines_notice(count: usize, reason: Option<&str>) -> String {
    let unit = if count == 1 { "line" } else { "lines" };
    match reason {
        Some(r) => format!("[{count} {unit} redacted: {r}]"),
        None => format!("[{count} {unit} redacted]"),
    }
}

fn leading_indent(line: &str) -> usize {
    let mut cols = 0usize;
    for b in line.bytes() {
        match b {
            b' ' => cols += 1,
            b'\t' => cols += 4,
            _ => break,
        }
    }
    cols
}

fn has_unclosed_pem_private_header(line: &str) -> bool {
    if !line.contains("-----BEGIN ") {
        return false;
    }
    let mut rest = line;
    while let Some(start) = rest.find("-----BEGIN ") {
        let after = &rest[start..];
        if let Some(hl) = find_pem_marker_len(after)
            && is_pem_private_header(&after[..hl])
        {
            let closed_same_line = after[hl..]
                .find("-----END ")
                .and_then(|e| find_pem_marker_len(&after[hl + e..]))
                .is_some();
            if !closed_same_line {
                return true;
            }
        }
        rest = &rest[start + 11..];
    }
    false
}

impl<'a> StreamRedactor<'a> {
    fn suppress_and_check_cap(&mut self) -> bool {
        self.suppressed_lines += 1;
        if self.suppressed_lines >= MAX_MULTILINE_SECRET_LINES {
            self.state = MultilineState::RedactingRestOfFile;
            true
        } else {
            false
        }
    }

    fn close_multiline(&mut self) -> Option<Cow<'static, str>> {
        let count = self.suppressed_lines;
        self.state = MultilineState::Normal;
        self.suppressed_lines = 0;
        (count > 0).then(|| Cow::Owned(format_redacted_lines_notice(count, None)))
    }

    fn detect_consumed_line_continuation(&self, line: &str) -> MultilineState {
        if has_unclosed_pem_private_header(line) {
            return MultilineState::InPemPrivateKey;
        }
        let trimmed = line.trim();
        let indent = leading_indent(line);
        let stripped = trimmed
            .strip_prefix(':')
            .or_else(|| trimmed.strip_prefix('='));
        if let Some(after_sep) = stripped {
            let value_part = after_sep.trim_start();
            if value_part.is_empty() {
                return MultilineState::ExpectingValue;
            }
            if let Some(next_state) = inspect_value_opener(value_part, indent) {
                return next_state;
            }
        } else if let Some(next_state) = inspect_value_opener(trimmed, indent) {
            return next_state;
        }
        // Run full sensitive-line detection so a line consumed as a dangling value still opens
        // its own container, triple quote, YAML block scalar, or dangling state.
        let norm = normalize_for_match(line);
        if let Some(hit) = detect_sensitive_line(line, &norm)
            && !matches!(hit.next_state, MultilineState::Normal)
        {
            return hit.next_state;
        }
        MultilineState::Normal
    }

    /// Redacts one line (without trailing `\r`/`\n`), updating multiline state.
    /// Returns suppressed-block notices and/or the redacted line.
    fn redact_line<'b>(&mut self, line: &'b str) -> RedactedLineOut<'b> {
        match self.state {
            MultilineState::RedactingRestOfFile => {
                self.suppressed_lines += 1;
                RedactedLineOut { notice: None, line: None }
            }
            MultilineState::InPemPrivateKey => {
                let ended = line
                    .find("-----END ")
                    .and_then(|p| find_pem_marker_len(&line[p..]))
                    .is_some();
                if ended {
                    self.suppressed_lines += 1;
                    return RedactedLineOut { notice: None, line: self.close_multiline() };
                }
                self.suppress_and_check_cap();
                RedactedLineOut { notice: None, line: None }
            }
            MultilineState::InTripleQuote { quote } => {
                if find_triple_quote_close(line.as_bytes(), 0, quote).is_some() {
                    self.suppressed_lines += 1;
                    return RedactedLineOut { notice: None, line: self.close_multiline() };
                }
                self.suppress_and_check_cap();
                RedactedLineOut { notice: None, line: None }
            }
            MultilineState::InContainer { open, close, depth, quote } => {
                match advance_container(line.as_bytes(), 0, open, close, depth, quote) {
                    ContainerStep::Closed(_) => {
                        self.suppressed_lines += 1;
                        RedactedLineOut { notice: None, line: self.close_multiline() }
                    }
                    ContainerStep::StillOpen { depth: new_depth, quote: new_quote } => {
                        if !self.suppress_and_check_cap() {
                            self.state = MultilineState::InContainer {
                                open,
                                close,
                                depth: new_depth,
                                quote: new_quote,
                            };
                        }
                        RedactedLineOut { notice: None, line: None }
                    }
                }
            }
            MultilineState::InYamlBlock { key_indent } => {
                if line.trim().is_empty() {
                    self.suppress_and_check_cap();
                    return RedactedLineOut { notice: None, line: None };
                }
                if leading_indent(line) > key_indent {
                    self.suppress_and_check_cap();
                    return RedactedLineOut { notice: None, line: None };
                }
                let notice = self.close_multiline().map(Cow::into_owned);
                let cur = self.redact_normal_line(line);
                RedactedLineOut { notice, line: Some(cur) }
            }
            MultilineState::ExpectingValue => {
                let trimmed = line.trim();
                if trimmed.is_empty() || normalize_for_match(line).trim().is_empty() {
                    self.suppress_and_check_cap();
                    self.expecting_blank_lines += 1;
                    if self.expecting_blank_lines > MAX_EXPECTING_VALUE_BLANK_LINES {
                        self.state = MultilineState::Normal;
                    }
                    return RedactedLineOut { notice: None, line: None };
                }
                self.expecting_blank_lines = 0;
                self.suppressed_lines += 1;
                let next_state = self.detect_consumed_line_continuation(line);
                if !matches!(next_state, MultilineState::Normal) {
                    if self.suppressed_lines >= MAX_MULTILINE_SECRET_LINES {
                        self.state = MultilineState::RedactingRestOfFile;
                    } else {
                        self.state = next_state;
                    }
                    return RedactedLineOut { notice: None, line: None };
                }
                RedactedLineOut { notice: None, line: self.close_multiline() }
            }
            MultilineState::Normal => RedactedLineOut { notice: None, line: Some(self.redact_normal_line(line)) },
        }
    }

    fn finish(self) -> Option<String> {
        match self.state {
            MultilineState::RedactingRestOfFile if self.suppressed_lines > 0 => {
                Some(format_redacted_lines_notice(self.suppressed_lines, Some("exceeded multiline limit")))
            }
            MultilineState::InYamlBlock { .. } if self.suppressed_lines > 0 => {
                Some(format_redacted_lines_notice(self.suppressed_lines, None))
            }
            MultilineState::InPemPrivateKey
            | MultilineState::InTripleQuote { .. }
            | MultilineState::InContainer { .. }
            | MultilineState::ExpectingValue
                if self.suppressed_lines > 0 =>
            {
                Some(format_redacted_lines_notice(self.suppressed_lines, Some("unterminated secret value")))
            }
            _ => None,
        }
    }

    fn redact_normal_line<'b>(&mut self, line: &'b str) -> Cow<'b, str> {
        let prev_frag = self.pending_key_frag.take();
        // A mod list stays open only across its header, table borders and exact rows; anything
        // else (including a blank line) closes it. Decide before any early return.
        let was_in_mod_list = std::mem::take(&mut self.in_mod_list);
        if line.trim().is_empty() {
            return Cow::Borrowed(line);
        }
        // Handle PEM private key headers first so multiline PEM blocks never enter other passes.
        if line.contains("-----BEGIN ") {
            let mut rest = line;
            while let Some(start) = rest.find("-----BEGIN ") {
                let after = &rest[start..];
                if let Some(hl) = find_pem_marker_len(after)
                    && is_pem_private_header(&after[..hl])
                {
                    let closed_same_line = after[hl..]
                        .find("-----END ")
                        .and_then(|e| find_pem_marker_len(&after[hl + e..]))
                        .is_some();
                    if !closed_same_line {
                        self.state = MultilineState::InPemPrivateKey;
                        self.suppressed_lines = 0;
                    }
                    self.in_mod_list = false;
                    return Cow::Borrowed("<redacted-private-key>");
                }
                rest = &rest[start + 11..];
            }
        }

        let r = self.redactor;

        // Handle a key split across a newline (e.g. `{"access_\ntoken": "SECRET"}`).
        if let Some(frag) = prev_frag
            && let Some(hit) = match_split_key_continuation(&frag, line)
        {
            if !matches!(hit.next_state, MultilineState::Normal) {
                self.state = hit.next_state;
                self.suppressed_lines = 0;
            }
            let safe_label = r.scrub_label(&hit.label);
            return Cow::Owned(format!("{safe_label}: <redacted>"));
        }

        // Exact-shape diagnostic structures. Mod-list rows are redacted at cell granularity;
        // stack frames and Mojang environment lines keep their narrow whole-line carve-outs.
        if has_unsafe_frame_tail(line) {
            if let Some(hit) = detect_sensitive_line(line, &normalize_for_match(line))
                && !matches!(hit.next_state, MultilineState::Normal)
            {
                self.state = hit.next_state;
                self.suppressed_lines = 0;
            }
            return Cow::Borrowed("<line redacted: secret>");
        }
        if is_mod_list_header(line) {
            self.in_mod_list = true;
            let pre = r.redact_server_hosts(line);
            let pre = apply_cow(pre, redact_connecting_to);
            let text = r.scrub_non_key(&pre);
            return match text {
                Cow::Borrowed(_) => pre,
                Cow::Owned(o) => Cow::Owned(o),
            };
        }
        let list_terminator = was_in_mod_list && is_mod_list_terminator(line);
        if was_in_mod_list && !list_terminator {
            // A protected list closes only on a blank line or a real non-indented section header.
            // Everything unrecognized in between is one redacted row and never closes the list.
            self.in_mod_list = true;
            if is_mod_list_border(line) || is_mod_table_header(line.trim()) {
                return r.scrub_mod_row(line);
            }
            let row = redacted_mod_row(line, parse_mod_row(line));
            return apply_cow(row, |s| r.scrub_mod_row(s));
        }
        if !was_in_mod_list && line.contains('|') {
            // Pipe rows are self-describing, so exact rows are safe even when a test or a trimmed
            // excerpt presents them without their crash-report header. Outside a list, require the
            // modern row's first cell to be artifact-shaped before treating pipes as structure;
            // otherwise JSON/prose containing `|` must never be reinterpreted as a mod row.
            let standalone_pipe_row = !line.trim_start().starts_with('|')
                && line.split('|').next().is_some_and(|first| {
                    let first = first.trim();
                    first.ends_with(".jar") || first.ends_with(".zip")
                });
            if (standalone_pipe_row || line.trim_start().starts_with('|'))
                && let Some(row @ (ModRowParse::Valid | ModRowParse::RedactCells(_))) = parse_pipe_mod_row(line)
            {
                let row = redacted_mod_row(line, row);
                return apply_cow(row, |s| r.scrub_mod_row(s));
            }
        }
        if is_java_stack_frame(line) {
            let pre = r.redact_server_hosts(line);
            let pre = apply_cow(pre, redact_connecting_to);
            return apply_cow(pre, |s| r.scrub_stack_frame(s));
        }
        if is_mojang_environment_line(line) {
            let pre = r.redact_server_hosts(line);
            let pre = apply_cow(pre, redact_connecting_to);
            let text = r.scrub_non_key(&pre);
            return match text {
                Cow::Borrowed(_) => pre,
                Cow::Owned(o) => Cow::Owned(o),
            };
        }

        // Keep Java/Kotlin exception headers and ordinary messages intact. Standard log prefixes are
        // stripped only for classification and are always preserved in the output. Compact secrets in
        // thread names or messages are redacted in place by the keyless token scrubber; keyed secrets
        // still fail closed because their exact value boundaries are not modelled in prose.
        let exception_body = strip_plain_log_prefix(line);
        let log_prefix_len = line.len() - exception_body.len();
        match split_exception_header(exception_body) {
            Some(ExceptionHeader::SensitiveThread) => {
                if log_prefix_len == 0 {
                    return Cow::Borrowed("Exception in thread: <redacted>");
                }
                return Cow::Owned(format!("{}Exception in thread: <redacted>", &line[..log_prefix_len]));
            }
            Some(ExceptionHeader::Plain(header, msg)) => {
                let safe_header = r.scrub_non_key(header);
                if !msg.trim().is_empty() {
                    let pre_msg = r.redact_server_hosts(msg);
                    let pre_msg = apply_cow(pre_msg, redact_connecting_to);
                    let pre_msg = apply_cow(pre_msg, scrub_keyless_tokens);
                    let norm_msg = normalize_for_match(&pre_msg);
                    if let Some(hit) = detect_sensitive_line(&pre_msg, &norm_msg) {
                        if !matches!(hit.next_state, MultilineState::Normal) {
                            self.state = hit.next_state;
                            self.suppressed_lines = 0;
                        }
                        let safe_label = r.scrub_label(&hit.label);
                        let mut out = String::with_capacity(line.len());
                        out.push_str(&line[..log_prefix_len]);
                        out.push_str(&safe_header);
                        out.push(' ');
                        out.push_str(&safe_label);
                        out.push_str(": <redacted>");
                        return Cow::Owned(out);
                    }
                    let safe_msg = r.scrub_non_key(&pre_msg);
                    let msg_cow = match safe_msg {
                        Cow::Borrowed(_) => pre_msg,
                        Cow::Owned(o) => Cow::Owned(o),
                    };
                    if matches!((&safe_header, &msg_cow), (Cow::Borrowed(_), Cow::Borrowed(_))) {
                        return Cow::Borrowed(line);
                    }
                    let mut out = String::with_capacity(line.len());
                    out.push_str(&line[..log_prefix_len]);
                    out.push_str(&safe_header);
                    out.push_str(&msg_cow);
                    return Cow::Owned(out);
                }
                return match safe_header {
                    Cow::Borrowed(_) => Cow::Borrowed(line),
                    Cow::Owned(h) => {
                        let mut out = String::with_capacity(line.len());
                        out.push_str(&line[..log_prefix_len]);
                        out.push_str(&h);
                        out.push_str(msg);
                        Cow::Owned(out)
                    }
                };
            }
            None => {}
        }

        // Redact known server hosts and `Connecting to <host>:<port>` first so hostnames
        // containing words like `secret` (e.g. `Connecting to play.secret-smp.org:25565`)
        // are scrubbed as servers instead of echoed as sensitive key labels.
        let pre = r.redact_server_hosts(line);
        let pre = apply_cow(pre, redact_connecting_to);

        // Fail-closed normalized-view detection for sensitive keys and auth schemes: replace the whole line.
        let norm = normalize_for_match(&pre);
        if let Some(hit) = detect_sensitive_line(line, &norm) {
            if !matches!(hit.next_state, MultilineState::Normal) {
                self.state = hit.next_state;
                self.suppressed_lines = 0;
            }
            let safe_label = r.scrub_label(&hit.label);
            return Cow::Owned(format!("{safe_label}: <redacted>"));
        }

        if let Some(id) = credential_row_key(line) {
            return Cow::Owned(format!("{}: <redacted>", r.scrub_label(id)));
        }

        self.pending_key_frag = extract_trailing_key_fragment(line);

        let text = r.scrub_non_key(&pre);
        match text {
            Cow::Borrowed(_) => pre,
            Cow::Owned(o) => Cow::Owned(o),
        }
    }
}

fn apply_cow<'a, F>(input: Cow<'a, str>, f: F) -> Cow<'a, str>
where
    F: FnOnce(&str) -> Cow<'_, str>,
{
    match input {
        Cow::Borrowed(s) => match f(s) {
            Cow::Borrowed(_) => Cow::Borrowed(s),
            Cow::Owned(o) => Cow::Owned(o),
        },
        Cow::Owned(s) => match f(&s) {
            Cow::Borrowed(_) => Cow::Owned(s),
            Cow::Owned(o) => Cow::Owned(o),
        },
    }
}

fn is_path_end_slice(rest: &[u8]) -> bool {
    let Some(&c) = rest.first() else { return true };
    if matches!(
        c,
        b'\\' | b'/' | b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'\'' | b',' | b';' | b')' | b']' | b'}' | b'>' | b':' | b'|' | b'&' | b'?' | b'#'
    ) {
        return true;
    }
    rest.len() >= 3
        && (rest[..3].eq_ignore_ascii_case(b"%5c")
            || rest[..3].eq_ignore_ascii_case(b"%2f")
            || rest[..3].eq_ignore_ascii_case(b"%20")
            || rest[..3].eq_ignore_ascii_case(b"%22")
            || rest[..3].eq_ignore_ascii_case(b"%27"))
}

fn is_token_boundary(b: Option<u8>) -> bool {
    match b {
        None => true,
        Some(c) => !(c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')),
    }
}

/// Recognizes escaped whitespace (`\t`, `\n`, `\r`, `\f`, `\v`, `\uXXXX` whitespace) at any
/// backslash nesting depth (`\t`, `\\t`, `\\\\t`, ...).
fn is_json_escape_left_boundary(bytes: &[u8], i: usize) -> bool {
    if i >= 2 && matches!(bytes[i - 1], b'n' | b'r' | b't' | b'f' | b'v') && bytes[i - 2] == b'\\' {
        return true;
    }
    if i >= 6
        && bytes[i - 6] == b'\\'
        && bytes[i - 5] == b'u'
        && bytes[i - 4..i].iter().all(u8::is_ascii_hexdigit)
        && let Ok(hex) = std::str::from_utf8(&bytes[i - 4..i])
        && let Ok(code) = u32::from_str_radix(hex, 16)
        && char::from_u32(code).is_some_and(char::is_whitespace)
    {
        return true;
    }
    false
}

fn is_username_left_boundary(bytes: &[u8], i: usize) -> bool {
    i == 0 || !bytes[i - 1].is_ascii_alphanumeric() || is_json_escape_left_boundary(bytes, i)
}

fn is_username_right_boundary(bytes: &[u8], end: usize) -> bool {
    end >= bytes.len() || !bytes[end].is_ascii_alphanumeric()
}

fn is_username_left_boundary_str(haystack: &str, i: usize) -> bool {
    if i == 0 || is_json_escape_left_boundary(haystack.as_bytes(), i) {
        return true;
    }
    haystack[..i].chars().next_back().is_none_or(|c| !c.is_alphanumeric())
}

fn is_username_right_boundary_str(haystack: &str, end: usize) -> bool {
    haystack[end..].chars().next().is_none_or(|c| !c.is_alphanumeric())
}

fn match_case_pattern_at(haystack: &str, start: usize, pat: &CasePattern) -> Option<usize> {
    let tail = &haystack[start..];
    for v in &pat.variants {
        if tail.starts_with(v.as_str()) {
            return Some(start + v.len());
        }
    }
    let mut target = pat.folded.chars().peekable();
    for (rel, ch) in tail.char_indices() {
        for fc in fold_char(ch) {
            if target.next() != Some(fc) {
                return None;
            }
        }
        if target.peek().is_none() {
            return Some(start + rel + ch.len_utf8());
        }
    }
    None
}

fn contains_username_word(haystack: &str, pat: &CasePattern) -> bool {
    if pat.variants.is_empty() || haystack.is_empty() {
        return false;
    }
    if haystack.is_ascii() && pat.ascii_only {
        let hb = haystack.as_bytes();
        let nb = pat.raw.as_bytes();
        if hb.len() < nb.len() {
            return false;
        }
        let first_lo = nb[0].to_ascii_lowercase();
        let first_hi = nb[0].to_ascii_uppercase();
        let limit = hb.len() - nb.len();
        for i in 0..=limit {
            let b = hb[i];
            if (b == first_lo || b == first_hi)
                && hb[i..i + nb.len()].eq_ignore_ascii_case(nb)
                && is_username_left_boundary(hb, i)
                && is_username_right_boundary(hb, i + nb.len())
            {
                return true;
            }
        }
        return false;
    }
    if haystack.is_ascii() && !pat.folded.is_ascii() && pat.variants.iter().all(|v| !v.is_ascii()) {
        return false;
    }
    for (i, _) in haystack.char_indices() {
        if is_username_left_boundary_str(haystack, i)
            && let Some(end) = match_case_pattern_at(haystack, i, pat)
            && is_username_right_boundary_str(haystack, end)
        {
            return true;
        }
    }
    false
}

fn replace_ascii_case_insensitive_cow<'a>(haystack: &'a str, needle: &str, replacement: &str) -> Cow<'a, str> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return Cow::Borrowed(haystack);
    }
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    let first_lo = nb[0].to_ascii_lowercase();
    let first_hi = nb[0].to_ascii_uppercase();
    let mut out: Option<String> = None;
    let mut copied = 0;
    let mut i = 0;
    let limit = hb.len() - nb.len();
    while i <= limit {
        let b = hb[i];
        if (b == first_lo || b == first_hi)
            && hb[i..i + nb.len()].eq_ignore_ascii_case(nb)
            && haystack.is_char_boundary(i)
            && haystack.is_char_boundary(i + nb.len())
        {
            let buf = out.get_or_insert_with(|| String::with_capacity(haystack.len()));
            buf.push_str(&haystack[copied..i]);
            buf.push_str(replacement);
            i += nb.len();
            copied = i;
        } else {
            i += 1;
        }
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&haystack[copied..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(haystack),
    }
}

fn replace_ascii_case_insensitive_path_cow<'a>(haystack: &'a str, needle: &str, replacement: &str) -> Cow<'a, str> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return Cow::Borrowed(haystack);
    }
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    let first_lo = nb[0].to_ascii_lowercase();
    let first_hi = nb[0].to_ascii_uppercase();
    let mut out: Option<String> = None;
    let mut copied = 0;
    let mut i = 0;
    let limit = hb.len() - nb.len();
    while i <= limit {
        let b = hb[i];
        if (b == first_lo || b == first_hi)
            && hb[i..i + nb.len()].eq_ignore_ascii_case(nb)
            && haystack.is_char_boundary(i)
            && haystack.is_char_boundary(i + nb.len())
            && is_path_end_slice(&hb[i + nb.len()..])
        {
            let buf = out.get_or_insert_with(|| String::with_capacity(haystack.len()));
            buf.push_str(&haystack[copied..i]);
            // Also collapse a leading extended-length path prefix (`\\?\` or JSON-escaped `\\\\?\\`).
            if buf.ends_with(r"\\\\?\\") {
                buf.truncate(buf.len() - 7);
            } else if buf.ends_with(r"\\?\") {
                buf.truncate(buf.len() - 4);
            }
            buf.push_str(replacement);
            i += nb.len();
            copied = i;
        } else {
            i += 1;
        }
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&haystack[copied..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(haystack),
    }
}

fn replace_ascii_case_insensitive_bounded_cow<'a>(haystack: &'a str, needle: &str, replacement: &str) -> Cow<'a, str> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return Cow::Borrowed(haystack);
    }
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    let first_lo = nb[0].to_ascii_lowercase();
    let first_hi = nb[0].to_ascii_uppercase();
    let mut out: Option<String> = None;
    let mut copied = 0;
    let mut i = 0;
    let limit = hb.len() - nb.len();
    while i <= limit {
        let b = hb[i];
        if (b == first_lo || b == first_hi)
            && hb[i..i + nb.len()].eq_ignore_ascii_case(nb)
            && haystack.is_char_boundary(i)
            && haystack.is_char_boundary(i + nb.len())
            && (is_token_boundary(i.checked_sub(1).map(|p| hb[p])) || is_json_escape_left_boundary(hb, i))
            && is_token_boundary(hb.get(i + nb.len()).copied())
        {
            let buf = out.get_or_insert_with(|| String::with_capacity(haystack.len()));
            buf.push_str(&haystack[copied..i]);
            buf.push_str(replacement);
            i += nb.len();
            copied = i;
        } else {
            i += 1;
        }
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&haystack[copied..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(haystack),
    }
}

fn replace_case_insensitive_path_cow<'a>(haystack: &'a str, needle: &CasePattern, replacement: &str) -> Cow<'a, str> {
    if needle.variants.is_empty() {
        return Cow::Borrowed(haystack);
    }
    if haystack.is_ascii() && needle.ascii_only {
        return replace_ascii_case_insensitive_path_cow(haystack, &needle.raw, replacement);
    }
    if haystack.is_ascii() && !needle.folded.is_ascii() && needle.variants.iter().all(|v| !v.is_ascii()) {
        return Cow::Borrowed(haystack);
    }
    let hb = haystack.as_bytes();
    let mut out: Option<String> = None;
    let mut copied = 0;
    let mut i = 0;
    while i < haystack.len() {
        let ch = haystack[i..].chars().next().unwrap();
        if let Some(end) = match_case_pattern_at(haystack, i, needle)
            && is_path_end_slice(&hb[end..])
        {
            let buf = out.get_or_insert_with(|| String::with_capacity(haystack.len()));
            buf.push_str(&haystack[copied..i]);
            if buf.ends_with(r"\\\\?\\") {
                buf.truncate(buf.len() - 7);
            } else if buf.ends_with(r"\\?\") {
                buf.truncate(buf.len() - 4);
            }
            buf.push_str(replacement);
            i = end;
            copied = end;
            continue;
        }
        i += ch.len_utf8();
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&haystack[copied..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(haystack),
    }
}

fn replace_case_insensitive_word_cow<'a>(haystack: &'a str, needle: &CasePattern, replacement: &str) -> Cow<'a, str> {
    if needle.variants.is_empty() {
        return Cow::Borrowed(haystack);
    }
    if haystack.is_ascii() && needle.ascii_only {
        return replace_ascii_case_insensitive_word_cow(haystack, &needle.raw, replacement);
    }
    if haystack.is_ascii() && !needle.folded.is_ascii() && needle.variants.iter().all(|v| !v.is_ascii()) {
        return Cow::Borrowed(haystack);
    }
    let mut out: Option<String> = None;
    let mut copied = 0;
    let mut i = 0;
    while i < haystack.len() {
        let ch = haystack[i..].chars().next().unwrap();
        if is_username_left_boundary_str(haystack, i)
            && let Some(end) = match_case_pattern_at(haystack, i, needle)
            && is_username_right_boundary_str(haystack, end)
        {
            let buf = out.get_or_insert_with(|| String::with_capacity(haystack.len()));
            buf.push_str(&haystack[copied..i]);
            buf.push_str(replacement);
            i = end;
            copied = end;
            continue;
        }
        i += ch.len_utf8();
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&haystack[copied..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(haystack),
    }
}

fn replace_ascii_case_insensitive_word_cow<'a>(haystack: &'a str, needle: &str, replacement: &str) -> Cow<'a, str> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return Cow::Borrowed(haystack);
    }
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    let first_lo = nb[0].to_ascii_lowercase();
    let first_hi = nb[0].to_ascii_uppercase();
    let mut out: Option<String> = None;
    let mut copied = 0;
    let mut i = 0;
    let limit = hb.len() - nb.len();
    while i <= limit {
        let b = hb[i];
        if (b == first_lo || b == first_hi)
            && hb[i..i + nb.len()].eq_ignore_ascii_case(nb)
            && haystack.is_char_boundary(i)
            && haystack.is_char_boundary(i + nb.len())
            && is_username_left_boundary(hb, i)
            && is_username_right_boundary(hb, i + nb.len())
        {
            let buf = out.get_or_insert_with(|| String::with_capacity(haystack.len()));
            buf.push_str(&haystack[copied..i]);
            buf.push_str(replacement);
            i += nb.len();
            copied = i;
        } else {
            i += 1;
        }
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&haystack[copied..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(haystack),
    }
}

fn replace_windows_short_name_cow<'a>(haystack: &'a str, stem: &str, replacement: &str) -> Cow<'a, str> {
    if stem.is_empty() || haystack.len() < stem.len() + 2 {
        return Cow::Borrowed(haystack);
    }
    let hb = haystack.as_bytes();
    let sb = stem.as_bytes();
    let first_lo = sb[0].to_ascii_lowercase();
    let first_hi = sb[0].to_ascii_uppercase();
    let mut out: Option<String> = None;
    let mut copied = 0;
    let mut i = 0;
    let limit = hb.len().saturating_sub(sb.len() + 2);
    while i <= limit {
        let b = hb[i];
        if (b == first_lo || b == first_hi)
            && hb[i..i + sb.len()].eq_ignore_ascii_case(sb)
            && hb[i + sb.len()] == b'~'
            && hb[i + sb.len() + 1].is_ascii_digit()
            && haystack.is_char_boundary(i)
            && is_username_left_boundary(hb, i)
        {
            let mut end = i + sb.len() + 2;
            while end < hb.len() && hb[end].is_ascii_digit() {
                end += 1;
            }
            if is_username_right_boundary(hb, end) {
                let buf = out.get_or_insert_with(|| String::with_capacity(haystack.len()));
                buf.push_str(&haystack[copied..i]);
                buf.push_str(replacement);
                i = end;
                copied = i;
                continue;
            }
        }
        i += 1;
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&haystack[copied..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(haystack),
    }
}

fn contains_windows_short_name(haystack: &str, stem: &str) -> bool {
    matches!(replace_windows_short_name_cow(haystack, stem, ""), Cow::Owned(_))
}

fn find_pem_marker_len(after: &str) -> Option<usize> {
    let first = after.find("-----")?;
    let second = after[first + 5..].find("-----")?;
    Some(first + 5 + second + 5)
}

fn is_pem_private_header(header: &str) -> bool {
    let upper = header.to_ascii_uppercase();
    upper.contains("PRIVATE KEY") || upper.contains("PGP PRIVATE")
}

fn is_pem_body_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.starts_with("Proc-Type:") || trimmed.starts_with("DEK-Info:") {
        return true;
    }
    trimmed.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_'))
}

/// Defense-in-depth for pre-truncated snippets passed to `Redactor::redact(&str)` containing an orphan
/// `-----END ... PRIVATE KEY-----` marker without a preceding `-----BEGIN`.
fn redact_orphan_pem_end(input: &str) -> String {
    let mut cleaned = String::with_capacity(input.len());
    let mut rem = input;
    while let Some(end_pos) = rem.find("-----END ") {
        let after = &rem[end_pos..];
        if let Some(elen) = find_pem_marker_len(after)
            && is_pem_private_header(&after[..elen])
        {
            cleaned.push_str(&rem[..end_pos]);
            let mut cut = cleaned.len();
            while cut > 0 {
                let line_start = cleaned[..cut].rfind('\n').map_or(0, |p| p + 1);
                let line = &cleaned[line_start..cut];
                if line.contains("<redacted-private-key>") || !is_pem_body_line(line) {
                    break;
                }
                cut = if line_start > 0 { line_start - 1 } else { 0 };
                if cut > 0 && cleaned.as_bytes()[cut - 1] == b'\r' {
                    cut -= 1;
                }
            }
            cleaned.truncate(cut);
            if !cleaned.is_empty() && !cleaned.ends_with('\n') {
                cleaned.push('\n');
            }
            cleaned.push_str("<redacted-private-key>");
            rem = &after[elen..];
            continue;
        }
        cleaned.push_str(&rem[..end_pos + 9]);
        rem = &rem[end_pos + 9..];
    }
    cleaned.push_str(rem);
    cleaned
}

fn is_generic_windows_user_skip(name: &str) -> bool {
    name.eq_ignore_ascii_case("Public")
        || name.eq_ignore_ascii_case("Default")
        || name.eq_ignore_ascii_case("All Users")
        || name.eq_ignore_ascii_case("Default User")
}

fn match_colon(bytes: &[u8]) -> Option<usize> {
    if bytes.first() == Some(&b':') {
        Some(1)
    } else if bytes.len() >= 3 && bytes[..3].eq_ignore_ascii_case(b"%3a") {
        Some(3)
    } else {
        None
    }
}

fn match_path_sep(bytes: &[u8]) -> Option<usize> {
    if bytes.starts_with(br"\\") {
        Some(2)
    } else if matches!(bytes.first(), Some(b'\\') | Some(b'/')) {
        Some(1)
    } else if bytes.len() >= 3 && (bytes[..3].eq_ignore_ascii_case(b"%5c") || bytes[..3].eq_ignore_ascii_case(b"%2f")) {
        Some(3)
    } else {
        None
    }
}

fn is_home_user_hard_stop(rest: &[u8]) -> bool {
    let Some(&c) = rest.first() else { return true };
    if matches!(c, b'\r' | b'\n' | b'\t' | b'"' | b'\'' | b',' | b';' | b')' | b']' | b'}' | b'>' | b'|' | b'&' | b'?' | b'#') {
        return true;
    }
    rest.len() >= 3 && (rest[..3].eq_ignore_ascii_case(b"%22") || rest[..3].eq_ignore_ascii_case(b"%27"))
}

/// End of an unknown user component in a home path. Once the strict `Users\<name>` prefix has
/// matched, spaces do not end the name: consume through the next path separator, quote, comma/
/// semicolon/closing bracket, or end of line. This can redact a trailing word of prose, which is
/// safer than leaking the tail of a spaced username.
fn home_user_end(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    while i < bytes.len() {
        if match_path_sep(&bytes[i..]).is_some() || is_home_user_hard_stop(&bytes[i..]) {
            return i;
        }
        i += 1;
    }
    i
}

/// Exact current-profile username match at the start of a home-path user component. Known usernames
/// win over the conservative unknown-name scan so trailing prose is not redacted with them.
fn known_home_user_end(input: &str, start: usize, usernames: &[CasePattern]) -> Option<usize> {
    usernames
        .iter()
        .filter_map(|pat| match_case_pattern_at(input, start, pat))
        .filter(|&end| is_username_right_boundary_str(input, end))
        .max()
}

fn contains_ascii_case_insensitive(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    let first_lo = needle[0].to_ascii_lowercase();
    let first_hi = needle[0].to_ascii_uppercase();
    for i in 0..=haystack.len() - needle.len() {
        let b = haystack[i];
        if (b == first_lo || b == first_hi) && haystack[i..i + needle.len()].eq_ignore_ascii_case(needle) {
            return true;
        }
    }
    false
}

/// Replaces `C:\Users\<name>`, `C:\\Users\\<name>`, `C:/Users/<name>`, `C%3A%5CUsers%5C<name>`,
/// `\\?\C:\Users\<name>`, `/Users/<name>`, `/home/<name>` and URL-encoded forms.
fn redact_generic_home_paths<'a>(input: &'a str, known_usernames: &[CasePattern]) -> Cow<'a, str> {
    let bytes = input.as_bytes();
    if !contains_ascii_case_insensitive(bytes, b"users") && !input.contains("home") {
        return Cow::Borrowed(input);
    }
    let mut out: Option<String> = None;
    let mut copied = 0;
    let mut i = 0;
    while i < bytes.len() {
        // Windows drive path: optional `\\?\` or `\\\\?\\` + `<drive>:\Users\<user>` (plain, JSON-escaped, or URL-encoded)
        let ext_len = if bytes[i..].starts_with(br"\\\\?\\") {
            7
        } else if bytes[i..].starts_with(br"\\?\") {
            4
        } else {
            0
        };
        let base = i + ext_len;
        if base < bytes.len()
            && bytes[base].is_ascii_alphabetic()
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric() || is_json_escape_left_boundary(bytes, i))
            && let Some(colon_len) = match_colon(&bytes[base + 1..])
            && let Some(sep1_len) = match_path_sep(&bytes[base + 1 + colon_len..])
        {
            let users_start = base + 1 + colon_len + sep1_len;
            if users_start + 5 <= bytes.len()
                && bytes[users_start..users_start + 5].eq_ignore_ascii_case(b"Users")
                && let Some(sep2_len) = match_path_sep(&bytes[users_start + 5..])
            {
                let user_start = users_start + 5 + sep2_len;
                let user_end = known_home_user_end(input, user_start, known_usernames)
                    .unwrap_or_else(|| home_user_end(bytes, user_start));
                let user = &input[user_start..user_end];
                if !user.is_empty() && !is_generic_windows_user_skip(user) {
                    let buf = out.get_or_insert_with(|| String::with_capacity(input.len()));
                    buf.push_str(&input[copied..i]);
                    buf.push_str("%USERPROFILE%");
                    i = user_end;
                    copied = i;
                    continue;
                }
            }
        }
        // Unix-style home path: `/Users/<user>`, `/home/<user>`, `%2FUsers%2F<user>`, `%2Fhome%2F<user>`
        let unix_sep = if bytes[i] == b'/' {
            Some(1)
        } else if bytes[i..].len() >= 3 && bytes[i..i + 3].eq_ignore_ascii_case(b"%2f") {
            Some(3)
        } else {
            None
        };
        if let Some(usep) = unix_sep
            && (i == 0 || is_token_boundary(Some(bytes[i - 1])) || is_json_escape_left_boundary(bytes, i))
        {
            let dir_start = i + usep;
            let dir_len = if bytes[dir_start..].starts_with(b"Users") {
                Some(5)
            } else if bytes[dir_start..].starts_with(b"home") {
                Some(4)
            } else {
                None
            };
            if let Some(dlen) = dir_len
                && let Some(sep2_len) = match_path_sep(&bytes[dir_start + dlen..])
            {
                let user_start = dir_start + dlen + sep2_len;
                let mut user_end = known_home_user_end(input, user_start, known_usernames)
                    .unwrap_or_else(|| home_user_end(bytes, user_start));
                while user_end > user_start && bytes[user_end - 1] == b':' {
                    user_end -= 1;
                }
                let user = &input[user_start..user_end];
                if !user.is_empty() && !user.eq_ignore_ascii_case("Shared") {
                    let buf = out.get_or_insert_with(|| String::with_capacity(input.len()));
                    buf.push_str(&input[copied..i]);
                    buf.push_str("%USERPROFILE%");
                    i = user_end;
                    copied = i;
                    continue;
                }
            }
        }
        i += 1;
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&input[copied..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(input),
    }
}

fn looks_like_connect_host(host: &str) -> bool {
    if host.is_empty() || host.contains("<redacted") {
        return false;
    }
    let inner = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    if inner.is_empty() {
        return false;
    }
    if inner.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let ip_part = inner.split('%').next().unwrap_or(inner);
    if ip_part.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }
    if inner.contains('.')
        && !inner.starts_with('.')
        && !inner.ends_with('.')
        && !inner.contains("..")
        && inner.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    {
        return inner.split('.').all(|label| !label.is_empty() && label.bytes().any(|b| b.is_ascii_alphanumeric()));
    }
    false
}

fn parse_valid_port(port: &str) -> bool {
    !port.is_empty()
        && port.len() <= 5
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|p| p >= 1)
}

/// Redacts `<host>` in Minecraft's `Connecting to <host>, <port>` (and `Connecting to <host>:<port>`) log lines
/// only when `<host>` looks like a real host (contains `.`, is an IP, or is `localhost`) and `<port>` is 1..=65535.
fn redact_connecting_to(input: &str) -> Cow<'_, str> {
    let bytes = input.as_bytes();
    if !contains_ascii_case_insensitive(bytes, b"connecting to ") {
        return Cow::Borrowed(input);
    }
    let mut out: Option<String> = None;
    let mut copied = 0;
    let mut i = 0;
    while i + 14 <= bytes.len() {
        if bytes[i..i + 14].eq_ignore_ascii_case(b"connecting to ")
            && (i == 0 || is_token_boundary(Some(bytes[i - 1])) || is_json_escape_left_boundary(bytes, i))
        {
            let mut hstart = i + 14;
            while hstart < bytes.len() && matches!(bytes[hstart], b' ' | b'\t') {
                hstart += 1;
            }
            let mut hend = hstart;
            while hend < bytes.len()
                && !matches!(bytes[hend], b' ' | b'\t' | b'\r' | b'\n' | b',' | b'"' | b'\'' | b')' | b'>')
            {
                if bytes[hend] == b'\\'
                    && hend + 1 < bytes.len()
                    && matches!(bytes[hend + 1], b'n' | b'r' | b't' | b'"' | b'\'')
                {
                    break;
                }
                hend += 1;
            }
            if hend > hstart {
                // Form 1: `Connecting to <host>, <port>`
                if hend < bytes.len() && bytes[hend] == b',' {
                    let mut p = hend + 1;
                    while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
                        p += 1;
                    }
                    let pstart = p;
                    while p < bytes.len() && bytes[p].is_ascii_digit() {
                        p += 1;
                    }
                    let port_boundary_ok = p == bytes.len() || !bytes[p].is_ascii_alphanumeric();
                    if port_boundary_ok
                        && parse_valid_port(&input[pstart..p])
                        && looks_like_connect_host(&input[hstart..hend])
                    {
                        let buf = out.get_or_insert_with(|| String::with_capacity(input.len()));
                        buf.push_str(&input[copied..hstart]);
                        buf.push_str("<redacted-server>");
                        i = hend;
                        copied = i;
                        continue;
                    }
                }
                // Form 2: `Connecting to <host>:<port>`
                let token = &input[hstart..hend];
                if let Some(colon) = token.rfind(':') {
                    let host_part = &token[..colon];
                    let port_part = &token[colon + 1..];
                    let valid_bracket = !host_part.contains(':') || (host_part.starts_with('[') && host_part.ends_with(']'));
                    if valid_bracket && parse_valid_port(port_part) && looks_like_connect_host(host_part) {
                        let buf = out.get_or_insert_with(|| String::with_capacity(input.len()));
                        buf.push_str(&input[copied..hstart]);
                        buf.push_str("<redacted-server>");
                        i = hstart + colon;
                        copied = i;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&input[copied..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(input),
    }
}

fn decode_escapes_once(input: &str) -> Option<String> {
    if !input.contains('\\') {
        return None;
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut changed = false;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'\\' => {
                    out.push('\\');
                    i += 2;
                    changed = true;
                    continue;
                }
                b'"' => {
                    out.push('"');
                    i += 2;
                    changed = true;
                    continue;
                }
                b'\'' => {
                    out.push('\'');
                    i += 2;
                    changed = true;
                    continue;
                }
                b'/' => {
                    out.push('/');
                    i += 2;
                    changed = true;
                    continue;
                }
                b't' => {
                    out.push('\t');
                    i += 2;
                    changed = true;
                    continue;
                }
                b'n' => {
                    out.push('\n');
                    i += 2;
                    changed = true;
                    continue;
                }
                b'r' => {
                    out.push('\r');
                    i += 2;
                    changed = true;
                    continue;
                }
                b'f' => {
                    out.push('\u{000C}');
                    i += 2;
                    changed = true;
                    continue;
                }
                b'v' => {
                    out.push('\u{000B}');
                    i += 2;
                    changed = true;
                    continue;
                }
                b'u' if i + 6 <= bytes.len()
                    && bytes[i + 2..i + 6].iter().all(u8::is_ascii_hexdigit)
                    && let Ok(hex) = std::str::from_utf8(&bytes[i + 2..i + 6])
                    && let Ok(code) = u32::from_str_radix(hex, 16)
                    && let Some(ch) = char::from_u32(code) =>
                {
                    out.push(ch);
                    i += 6;
                    changed = true;
                    continue;
                }
                _ => {
                    out.push('\\');
                    i += 1;
                    continue;
                }
            }
        }
        if bytes[i] < 0x80 {
            out.push(bytes[i] as char);
            i += 1;
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    changed.then_some(out)
}

fn has_percent_hex(input: &str) -> bool {
    let bytes = input.as_bytes();
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i] == b'%' && bytes[i + 1].is_ascii_hexdigit() && bytes[i + 2].is_ascii_hexdigit() {
            return true;
        }
        i += 1;
    }
    false
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_percent_once(input: &str) -> Option<String> {
    if !has_percent_hex(input) {
        return None;
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut decoded_run: Vec<u8> = Vec::new();
    let mut changed = false;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && hex_val(bytes[i + 1]).is_some()
            && hex_val(bytes[i + 2]).is_some()
        {
            decoded_run.clear();
            let run_start = i;
            while i + 2 < bytes.len()
                && bytes[i] == b'%'
                && let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
            {
                decoded_run.push((h << 4) | l);
                i += 3;
            }
            if let Ok(s) = std::str::from_utf8(&decoded_run) {
                out.push_str(s);
                changed = true;
            } else {
                out.push_str(&input[run_start..i]);
            }
            continue;
        }
        if bytes[i] < 0x80 {
            out.push(bytes[i] as char);
            i += 1;
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    changed.then_some(out)
}

fn is_ignorable_format_char(ch: char) -> bool {
    matches!(
        ch,
        // Unicode Cf and default-ignorable characters, including bidi controls,
        // variation selectors, tags, and U+2061..U+2064 invisible operators.
        '\u{00AD}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{13438}'
            | '\u{1B173}'..='\u{1B17A}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
            | '\u{E0100}'..='\u{E01EF}'
    )
}

fn consume_csi(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    for ch in chars.by_ref() {
        if ('\u{40}'..='\u{7E}').contains(&ch) {
            break;
        }
    }
}

fn consume_osc(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    let mut escaped = false;
    for ch in chars.by_ref() {
        if ch == '\u{0007}' || ch == '\u{009C}' {
            break;
        }
        if escaped {
            if ch == '\\' {
                break;
            }
            escaped = false;
            continue;
        }
        if ch == '\u{001B}' {
            escaped = true;
        }
    }
}

/// Removes ANSI CSI/OSC sequences and control characters that can be used to split or disguise a
/// token. Tab, LF and CR survive because they carry whitespace structure used by the multiline
/// detector; every other C0/C1 control (including ESC and DEL) is stripped.
fn strip_ansi_and_controls(input: &str) -> Cow<'_, str> {
    let needs_strip = input.chars().any(|ch| {
        ch == '\u{001B}'
            || (ch.is_control() && !matches!(ch, '\t' | '\n' | '\r'))
            || is_ignorable_format_char(ch)
    });
    if !needs_strip {
        return Cow::Borrowed(input);
    }
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\u{001B}' => match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    consume_csi(&mut chars);
                }
                Some(']') => {
                    chars.next();
                    consume_osc(&mut chars);
                }
                _ => {}
            },
            '\u{009B}' => consume_csi(&mut chars),
            '\u{009D}' => consume_osc(&mut chars),
            _ if ch.is_control() && !matches!(ch, '\t' | '\n' | '\r') => {}
            _ if is_ignorable_format_char(ch) => {}
            _ => out.push(ch),
        }
    }
    if out == input { Cow::Borrowed(input) } else { Cow::Owned(out) }
}

fn fold_fullwidth_ascii(ch: char) -> char {
    if ('\u{FF01}'..='\u{FF5E}').contains(&ch) {
        char::from_u32((ch as u32) - 0xFEE0).unwrap_or(ch)
    } else {
        ch
    }
}

/// Cheap homoglyph folding for the most common Greek lookalikes. Mathematical alphanumeric
/// symbols are deliberately out of scope per the threat model: folding all of Unicode's styled
/// alphabets costs complexity while only defending against deliberate, not accidental, disguise.
fn fold_lookup_confusable(ch: char) -> char {
    match ch {
        '\u{0391}' | '\u{03B1}' => 'a',
        '\u{0395}' | '\u{03B5}' => 'e',
        '\u{0397}' => 'h',
        '\u{03B7}' => 'n',
        '\u{0399}' | '\u{03B9}' => 'i',
        '\u{039A}' | '\u{03BA}' => 'k',
        '\u{039F}' | '\u{03BF}' => 'o',
        '\u{03A1}' | '\u{03C1}' => 'p',
        '\u{03A4}' | '\u{03C4}' => 't',
        '\u{03A7}' | '\u{03C7}' => 'x',
        _ => ch,
    }
}

fn fold_whitespace(input: &str) -> Cow<'_, str> {
    let needs_fold = input.bytes().enumerate().any(|(idx, b)| {
        matches!(b, b'\t' | b'\r' | 0x0B | 0x0C)
            || (b == b' ' && input.as_bytes().get(idx + 1) == Some(&b' '))
            || b >= 0x80
    });
    if !needs_fold {
        return Cow::Borrowed(input);
    }
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut last_was_space = false;
    while let Some(raw_ch) = chars.next() {
        if is_ignorable_format_char(raw_ch) {
            continue;
        }
        let ch = fold_lookup_confusable(fold_fullwidth_ascii(raw_ch));
        if matches!(ch, '\n' | '\r' | '\u{0085}' | '\u{2028}' | '\u{2029}') {
            if ch == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
            if last_was_space {
                out.pop();
                last_was_space = false;
            }
            out.push('\n');
        } else if ch.is_whitespace() {
            if !last_was_space && !out.ends_with('\n') {
                out.push(' ');
                last_was_space = true;
            }
        } else {
            out.push(ch);
            last_was_space = false;
        }
    }
    if out == input { Cow::Borrowed(input) } else { Cow::Owned(out) }
}

/// Repeatedly decodes backslash escapes (`\\`, `\"`, `\'`, `\/`, `\t`, `\n`, `\r`, `\f`, `\v`, `\uXXXX`)
/// and percent-encoding (`%XX`) up to `MAX_UNESCAPE_PASSES` times until fixed point, strips ANSI
/// control sequences plus C0/C1, format, default-ignorable, bidi-control and variation-selector
/// characters, folds fullwidth ASCII (`：`, `＝`, letters/digits) and a small set of Greek lookalikes,
/// and folds horizontal whitespace to `' '` while keeping line breaks as `'\n'`.
fn normalize_for_match(line: &str) -> Cow<'_, str> {
    let mut cur = Cow::Borrowed(line);
    for _ in 0..MAX_UNESCAPE_PASSES {
        let mut changed = false;
        if let Some(next) = decode_escapes_once(&cur) {
            cur = Cow::Owned(next);
            changed = true;
        }
        if let Some(next) = decode_percent_once(&cur) {
            cur = Cow::Owned(next);
            changed = true;
        }
        if let Cow::Owned(next) = strip_ansi_and_controls(&cur) {
            cur = Cow::Owned(next);
            changed = true;
        }
        if !changed {
            break;
        }
    }
    apply_cow(cur, fold_whitespace)
}

fn fold_cyrillic_homoglyphs(input: &str) -> Cow<'_, str> {
    if input.is_ascii() || !input.chars().any(|c| ('\u{0400}'..='\u{04FF}').contains(&c)) {
        return Cow::Borrowed(input);
    }
    let mut out = String::with_capacity(input.len());
    let mut changed = false;
    for ch in input.chars() {
        let mapped = match ch {
            '\u{0430}' => 'a',
            '\u{0435}' => 'e',
            '\u{043E}' => 'o',
            '\u{0440}' => 'p',
            '\u{0441}' => 'c',
            '\u{0443}' => 'y',
            '\u{0445}' => 'x',
            '\u{0456}' => 'i',
            '\u{0458}' => 'j',
            '\u{0455}' => 's',
            '\u{0410}' => 'A',
            '\u{0412}' => 'B',
            '\u{0415}' => 'E',
            '\u{041A}' => 'K',
            '\u{041C}' => 'M',
            '\u{041D}' => 'H',
            '\u{041E}' => 'O',
            '\u{0420}' => 'P',
            '\u{0421}' => 'C',
            '\u{0422}' => 'T',
            '\u{0425}' => 'X',
            _ => ch,
        };
        if mapped != ch {
            changed = true;
        }
        out.push(mapped);
    }
    if changed { Cow::Owned(out) } else { Cow::Borrowed(input) }
}

fn find_triple_quote_close(bytes: &[u8], start: usize, quote: u8) -> Option<usize> {
    let escaped = quote == b'"';
    let mut i = start;
    while i < bytes.len() {
        if escaped && bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if i + 2 < bytes.len() && bytes[i] == quote && bytes[i + 1] == quote && bytes[i + 2] == quote {
            let mut end = i + 3;
            // TOML permits up to two extra quotes immediately before the closing triple-quote.
            let mut extra = 0;
            while extra < 2 && end < bytes.len() && bytes[end] == quote {
                end += 1;
                extra += 1;
            }
            return Some(end);
        }
        i += 1;
    }
    None
}

enum ContainerStep {
    Closed(usize),
    StillOpen { depth: usize, quote: QuoteState },
}

/// Strictly linear-time container bracket scanner. Tracks bracket depth while ignoring brackets
/// inside `"..."`, `'...'` (TOML literal), `"""..."""`, `'''...'''`, TOML `#`, and JSONC `//` / `/* */` comments.
fn advance_container(
    bytes: &[u8],
    start: usize,
    open: u8,
    close: u8,
    mut depth: usize,
    mut quote: QuoteState,
) -> ContainerStep {
    let mut i = start;
    while i < bytes.len() {
        match quote {
            QuoteState::BlockComment => {
                if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    quote = QuoteState::None;
                    i += 2;
                    continue;
                }
                i += 1;
            }
            QuoteState::TripleDouble => {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if i + 2 < bytes.len() && bytes[i] == b'"' && bytes[i + 1] == b'"' && bytes[i + 2] == b'"' {
                    i += 3;
                    let mut extra = 0;
                    while extra < 2 && i < bytes.len() && bytes[i] == b'"' {
                        i += 1;
                        extra += 1;
                    }
                    quote = QuoteState::None;
                    continue;
                }
                i += 1;
            }
            QuoteState::TripleSingle => {
                if i + 2 < bytes.len() && bytes[i] == b'\'' && bytes[i + 1] == b'\'' && bytes[i + 2] == b'\'' {
                    i += 3;
                    let mut extra = 0;
                    while extra < 2 && i < bytes.len() && bytes[i] == b'\'' {
                        i += 1;
                        extra += 1;
                    }
                    quote = QuoteState::None;
                    continue;
                }
                i += 1;
            }
            QuoteState::Double => {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    quote = QuoteState::None;
                }
                i += 1;
            }
            QuoteState::Single => {
                // TOML literal string: backslashes are literal characters, so each byte is O(1).
                if bytes[i] == b'\'' {
                    quote = QuoteState::None;
                }
                i += 1;
            }
            QuoteState::None => {
                let b = bytes[i];
                if b == b'#' {
                    break;
                }
                if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
                    break;
                }
                if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    quote = QuoteState::BlockComment;
                    i += 2;
                    continue;
                }
                if b == b'"' {
                    if i + 2 < bytes.len() && bytes[i + 1] == b'"' && bytes[i + 2] == b'"' {
                        quote = QuoteState::TripleDouble;
                        i += 3;
                    } else {
                        quote = QuoteState::Double;
                        i += 1;
                    }
                    continue;
                }
                if b == b'\'' {
                    if i + 2 < bytes.len() && bytes[i + 1] == b'\'' && bytes[i + 2] == b'\'' {
                        quote = QuoteState::TripleSingle;
                        i += 3;
                    } else {
                        quote = QuoteState::Single;
                        i += 1;
                    }
                    continue;
                }
                if b == open {
                    depth += 1;
                } else if b == close {
                    depth -= 1;
                    if depth == 0 {
                        return ContainerStep::Closed(i + 1);
                    }
                }
                i += 1;
            }
        }
    }
    let next_quote = match quote {
        QuoteState::TripleDouble | QuoteState::TripleSingle | QuoteState::BlockComment => quote,
        QuoteState::None | QuoteState::Double | QuoteState::Single => QuoteState::None,
    };
    ContainerStep::StillOpen { depth, quote: next_quote }
}

fn is_yaml_block_scalar_header(rest: &str) -> bool {
    let bytes = rest.as_bytes();
    if !matches!(bytes.first(), Some(b'|' | b'>')) {
        return false;
    }
    let mut i = 1;
    let mut saw_chomp = false;
    let mut saw_indent = false;
    while i < bytes.len() {
        let b = bytes[i];
        if !saw_chomp && matches!(b, b'-' | b'+') {
            saw_chomp = true;
            i += 1;
        } else if !saw_indent && (b'1'..=b'9').contains(&b) {
            saw_indent = true;
            i += 1;
        } else {
            break;
        }
    }
    let mut saw_ws = false;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        saw_ws = true;
        i += 1;
    }
    if i == bytes.len() {
        return true;
    }
    saw_ws && bytes[i] == b'#' && !rest[i..].contains('\n')
}

/// Inspects a trimmed value start to see if it opens an unclosed triple-quoted string, container
/// (`{`/`[`), or YAML block scalar (`|`/`>`) on this line, returning the `MultilineState` to enter
/// and the consumed byte offset on the line when closed on the same line.
fn scan_value_opener(rest: &str, line_indent: usize) -> (Option<MultilineState>, usize) {
    let bytes = rest.as_bytes();
    if bytes.is_empty() {
        return (Some(MultilineState::ExpectingValue), 0);
    }
    if is_yaml_block_scalar_header(rest) {
        return (Some(MultilineState::InYamlBlock { key_indent: line_indent }), bytes.len());
    }
    if bytes.starts_with(b"\"\"\"") || bytes.starts_with(b"'''") {
        let q = bytes[0];
        return match find_triple_quote_close(bytes, 3, q) {
            Some(end) => (None, end),
            None => (Some(MultilineState::InTripleQuote { quote: q }), bytes.len()),
        };
    }
    if bytes[0] == b'{' || bytes[0] == b'[' {
        let open = bytes[0];
        let close = if open == b'{' { b'}' } else { b']' };
        return match advance_container(bytes, 1, open, close, 1, QuoteState::None) {
            ContainerStep::Closed(end) => (None, end),
            ContainerStep::StillOpen { depth, quote } => {
                (Some(MultilineState::InContainer { open, close, depth, quote }), bytes.len())
            }
        };
    }
    (None, 0)
}

fn inspect_value_opener(trimmed: &str, line_indent: usize) -> Option<MultilineState> {
    scan_value_opener(trimmed, line_indent).0
}

struct SensitiveLineMatch {
    label: String,
    next_state: MultilineState,
}

fn is_already_redacted_tag(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    if !bytes.starts_with(b"<redacted") {
        return None;
    }
    let rel_end = bytes[9..bytes.len().min(32)].iter().position(|&b| b == b'>')?;
    let end = 9 + rel_end;
    if bytes[9..end].iter().all(|b| b.is_ascii_lowercase() || *b == b'-') {
        Some(end + 1)
    } else {
        None
    }
}

fn is_redacted_value_terminator(b: Option<u8>) -> bool {
    matches!(b, None | Some(b'\n' | b',' | b'}' | b']' | b')' | b'"' | b'\''))
}

/// Returns `Some(consumed)` when `rest` starts with an already-redacted placeholder (`<redacted>`,
/// `"<redacted>"`, `'<redacted>'`, etc.) cleanly terminated by end-of-line, newline, or delimiter.
fn match_already_redacted(rest: &str) -> Option<usize> {
    let bytes = rest.as_bytes();
    if let Some(len) = is_already_redacted_tag(rest)
        && is_redacted_value_terminator(bytes.get(len).copied())
    {
        return Some(len);
    }
    if matches!(bytes.first(), Some(b'"' | b'\'')) {
        let q = bytes[0];
        if let Some(len) = is_already_redacted_tag(&rest[1..])
            && bytes.get(1 + len) == Some(&q)
            && is_redacted_value_terminator(bytes.get(2 + len).copied())
        {
            return Some(2 + len);
        }
    }
    None
}

fn is_harmless_terminator(b: Option<u8>) -> bool {
    matches!(b, None | Some(b' ' | b'\n' | b',' | b'}' | b']' | b')' | b';' | b'&'))
}

/// Returns `Some(consumed)` when `rest` starts with a clearly empty/boolean/null literal value
/// (never a triple-quote or non-empty container).
fn match_harmless_literal(rest: &str) -> Option<usize> {
    let bytes = rest.as_bytes();
    let is_empty_pair = (bytes.starts_with(b"\"\"") && !bytes.starts_with(b"\"\"\""))
        || (bytes.starts_with(b"''") && !bytes.starts_with(b"'''"))
        || bytes.starts_with(b"{}")
        || bytes.starts_with(b"[]");
    if is_empty_pair && is_harmless_terminator(bytes.get(2).copied()) {
        return Some(2);
    }
    for kw in ["null", "none", "true", "false"] {
        if bytes.len() >= kw.len()
            && bytes[..kw.len()].eq_ignore_ascii_case(kw.as_bytes())
            && is_harmless_terminator(bytes.get(kw.len()).copied())
        {
            return Some(kw.len());
        }
    }
    None
}

fn is_basic_cred_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_' | b'.' | b':')
}

fn looks_like_basic_credential(rest: &str) -> bool {
    let bytes = rest.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let (start, quote) = if matches!(bytes[0], b'"' | b'\'') { (1, Some(bytes[0])) } else { (0, None) };
    let mut end = start;
    while end < bytes.len() {
        let b = bytes[end];
        if Some(b) == quote || matches!(b, b' ' | b'\n' | b',' | b'}' | b']' | b')' | b';' | b'"' | b'\'') {
            break;
        }
        end += 1;
    }
    let tok = &rest[start..end];
    if tok.is_empty() || match_already_redacted(tok).is_some() || match_harmless_literal(tok).is_some() {
        return false;
    }
    if !tok.bytes().all(is_basic_cred_char) {
        return false;
    }
    tok.len() >= 12
        || (tok.len() >= 3 && tok.bytes().any(|b| b.is_ascii_digit() || matches!(b, b'=' | b'+' | b'/' | b'_' | b':')))
        || (tok.len() >= 6 && tok.bytes().all(|b| b.is_ascii_uppercase() || b == b'_'))
}

fn is_closing_punct(b: u8) -> bool {
    matches!(b, b'"' | b'\'' | b'}' | b']' | b')' | b',' | b';')
}

fn is_escaped_opening_quote(bytes: &[u8], i: usize) -> bool {
    if i == 0 || !matches!(bytes[i - 1], b'"' | b'\'') {
        return false;
    }
    let mut slashes = 0;
    let mut p = i - 1;
    while p > 0 && bytes[p - 1] == b'\\' {
        slashes += 1;
        p -= 1;
    }
    slashes % 2 == 1
}

fn is_valid_lone_quoted_key_prefix(prefix_before_quote: &str) -> bool {
    let trimmed = prefix_before_quote.trim_end();
    trimmed.is_empty() || matches!(trimmed.as_bytes().last(), Some(b'{' | b',' | b';'))
}

fn is_ascii_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Consumes one or more leading bytes matching `pred`, returning `(matched, rest)`.
fn eat_while(s: &str, pred: impl Fn(u8) -> bool) -> Option<(&str, &str)> {
    let n = s.bytes().take_while(|&b| pred(b)).count();
    (n > 0).then(|| s.split_at(n))
}

/// Parses the fixed prefix of a Java stack frame and returns whatever follows the closing
/// parenthesis. The caller decides whether that tail is a trusted jar reference.
fn java_stack_frame_tail(line: &str) -> Option<&str> {
    let t = line.trim_start().trim_end();
    let rest = t.strip_prefix("at ")?;
    let target_byte = |b: u8| is_ascii_word_byte(b) || matches!(b, b'.' | b'$' | b'/' | b'<' | b'>' | b'-');
    let (_, rest) = eat_while(rest, target_byte)?;
    let rest = rest.strip_prefix('(')?;
    let rparen = rest.find(')')?;
    if !is_exact_frame_source(&rest[..rparen]) {
        return None;
    }
    Some(&rest[rparen + 1..])
}

fn frame_tail_inner(tail: &str) -> Option<(&str, &str)> {
    let tail = tail.strip_prefix(' ')?;
    let tail = tail.strip_prefix('~').unwrap_or(tail);
    let rest = tail.strip_prefix('[')?;
    let close = rest.find(']')?;
    Some((&rest[..close], &rest[close + 1..]))
}

fn is_jar_name(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".jar") else {
        return false;
    };
    !stem.is_empty()
        && stem.len() <= 120
        && stem.bytes().all(|b| is_ascii_word_byte(b) || matches!(b, b'.' | b'+' | b'-'))
}

/// A jar reference, optionally with the multi-release/classpath index suffix seen in enhanced
/// Forge/NeoForge stack traces: `name.jar%23123!/` or the decoded `name.jar#123!/`.
fn is_jar_reference(name: &str) -> bool {
    if is_jar_name(name) {
        return true;
    }
    let (jar, index) = if let Some((jar, index)) = name.split_once("%23") {
        (jar, index)
    } else if let Some((jar, index)) = name.split_once('#') {
        (jar, index)
    } else {
        return false;
    };
    is_jar_name(jar)
        && index.strip_suffix("!/").is_some_and(|digits| {
            !digits.is_empty() && digits.len() <= 6 && digits.bytes().all(|b| b.is_ascii_digit())
        })
}

/// Version part after a jar colon: unknown (`?`) or the same narrow semantic-version grammar used
/// for mod-list rows. Arbitrary text here is not metadata.
fn is_frame_tail_version(version: &str) -> bool {
    version == "?" || is_valid_mod_version(version)
}

/// Enhanced-stacktrace annotations such as `{re:classloading,pl:mixin:A}`. Each entry is namespaced
/// `re:`/`pl:` metadata; any secret-shaped segment makes the tail unsafe.
fn is_safe_frame_annotation(rest: &str) -> bool {
    let rest = rest.strip_prefix(' ').unwrap_or(rest);
    if rest.is_empty() {
        return true;
    }
    let Some(inner) = rest.strip_prefix('{').and_then(|x| x.strip_suffix('}')) else {
        return false;
    };
    !inner.is_empty()
        && inner.len() <= 240
        && inner.split(',').all(|entry| {
            let Some((ns, value)) = entry.split_once(':') else {
                return false;
            };
            matches!(ns, "re" | "pl")
                && !value.is_empty()
                && value.bytes().all(|b| is_ascii_word_byte(b) || matches!(b, b'.' | b'+' | b'-' | b':' | b'/' | b'$'))
                && !value.split([':', '/', '.']).any(looks_like_secret_token)
        })
}

/// The optional tail is absent or one bracketed Forge/Fabric/NeoForge reference: `?:?`, a jar,
/// `jar:?`, `jar:version`, with optional `%23<index>!/`/`#<index>!/` jar suffix, followed only by
/// a narrow enhanced-stacktrace annotation. Any other non-empty content is unsafe.
fn is_safe_frame_tail(tail: &str) -> bool {
    if tail.is_empty() {
        return true;
    }
    let Some((inner, rest)) = frame_tail_inner(tail) else {
        return false;
    };
    let reference_ok = inner == "?:?"
        || match inner.split_once(':') {
            None => is_jar_reference(inner),
            Some((jar, version)) => is_jar_reference(jar) && is_frame_tail_version(version),
        };
    reference_ok && is_safe_frame_annotation(rest)
}

/// Byte range of the version inside an exactly modelled frame tail. The range lets the keyless
/// scrubber distinguish a validated `git.<40 hex>` build hash from a free-text compact token.
fn frame_tail_version_span(line: &str) -> Option<(usize, usize)> {
    let tail = java_stack_frame_tail(line)?;
    if !is_safe_frame_tail(tail) {
        return None;
    }
    let tail_start = line.trim_end().len().checked_sub(tail.len())?;
    let bytes = tail.as_bytes();
    let mut rel = 0;
    if bytes.get(rel) == Some(&b' ') {
        rel += 1;
    }
    if bytes.get(rel) == Some(&b'~') {
        rel += 1;
    }
    if bytes.get(rel) != Some(&b'[') {
        return None;
    }
    rel += 1;
    let close = tail[rel..].find(']')?;
    let inner = &tail[rel..rel + close];
    let (jar, version) = inner.split_once(':')?;
    if !is_jar_reference(jar) || !is_frame_tail_version(version) {
        return None;
    }
    let start = tail_start + rel + jar.len() + 1;
    Some((start, start + version.len()))
}

/// A frame whose tail cannot be modeled exactly may contain keyless content. Whitespace-rich and
/// compact forms are both unsafe: unknown non-empty tail content is never trusted.
fn has_unsafe_frame_tail(line: &str) -> bool {
    let Some(tail) = java_stack_frame_tail(line) else {
        return false;
    };
    !tail.is_empty() && !is_safe_frame_tail(tail)
}

/// Exact Java stack frame shape (the whole line): a Java target and source, `... N more`, or the
/// narrow enhanced Forge/Fabric/NeoForge tail grammar implemented by `is_safe_frame_tail` (`?:?`,
/// jar plus unknown/semantic version, optional classpath index suffix and `re:`/`pl:` annotations).
/// Anything else goes through normal redaction; unknown non-empty tails redact the whole line.
fn is_java_stack_frame(line: &str) -> bool {
    let t = line.trim_start().trim_end();
    if let Some(rest) = t.strip_prefix("... ") {
        return eat_while(rest, |b| b.is_ascii_digit()).is_some_and(|(_, tail)| tail == " more");
    }
    java_stack_frame_tail(line).is_some_and(is_safe_frame_tail)
}

fn is_exact_frame_source(source: &str) -> bool {
    if matches!(source, "Native Method" | "Unknown Source") {
        return true;
    }
    let (file, line_no) = match source.split_once(':') {
        Some((f, n)) => (f, Some(n)),
        None => (source, None),
    };
    if let Some(n) = line_no
        && (n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    if file == "SourceFile" {
        return line_no.is_some();
    }
    if file.is_empty() || !file.bytes().all(|b| is_ascii_word_byte(b) || matches!(b, b'$' | b'.' | b'-')) {
        return false;
    }
    let Some((stem, ext)) = file.rsplit_once('.') else {
        return false;
    };
    if stem.is_empty() {
        return false;
    }
    match line_no {
        Some(_) => matches!(ext, "java" | "kt" | "scala" | "groovy" | "clj"),
        None => matches!(ext, "java" | "kt"),
    }
}

/// Headers that open a crash-report / startup mod list. Rows are modelled while a list is open.
fn is_mod_list_header(line: &str) -> bool {
    let t = line.trim();
    matches!(t, "Fabric Mods:" | "Quilt Mods:" | "Mod List:" | "-- Mod List --" | "Loaded mods:") || is_mod_table_header(t)
}

/// `| State | ID | Version | ... |` (NeoForge/Forge crash report mod table header).
fn is_mod_table_header(t: &str) -> bool {
    let Some(cells) = split_table_cells(t) else {
        return false;
    };
    cells.len() >= 3
        && cells[0] == "State"
        && cells[1] == "ID"
        && cells[2] == "Version"
        && cells.iter().all(|c| !c.is_empty() && c.bytes().all(|b| b.is_ascii_alphabetic() || b == b' '))
}

fn split_table_cells(t: &str) -> Option<Vec<&str>> {
    let inner = t.strip_prefix('|')?.strip_suffix('|')?;
    Some(inner.split('|').map(str::trim).collect())
}

/// `|---|:--|` style table borders inside a mod list.
fn is_mod_list_border(line: &str) -> bool {
    let t = line.trim();
    t.starts_with('|') && t.bytes().all(|b| matches!(b, b'|' | b'+' | b'-' | b'=' | b':' | b' '))
}

/// The end of a mod list. Rows are conventionally indented, so a non-indented crash-report
/// section header is structure rather than an unrecognised row. The all-caps shape also covers
/// test sentinels and uppercase section banners.
fn is_mod_list_terminator(line: &str) -> bool {
    let t = line.trim();
    if t.is_empty() {
        return true;
    }
    if leading_indent(line) != 0 {
        return false;
    }
    if t.len() > 4 && t.starts_with("--") && t.ends_with("--") {
        return true;
    }
    if let Some(head) = t.strip_suffix(':') {
        return !head.is_empty()
            && head.len() <= 80
            && head.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'-' | b'_'))
            && head.bytes().any(|b| b.is_ascii_alphabetic());
    }
    (3..=80).contains(&t.len())
        && t.bytes().any(|b| b.is_ascii_uppercase())
        && !t.bytes().any(|b| b.is_ascii_lowercase())
        && t.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'_' | b'-'))
}

/// Words that make up credential key names. A mod id or table cell made only of these words and
/// the sensitive key words (`token`, `access_token`, `auth`) is a key, not a mod.
const KEY_VOCABULARY_WORDS: &[&str] = &[
    "access",
    "refresh",
    "client",
    "api",
    "key",
    "msa",
    "proxy",
    "signing",
    "encryption",
    "account",
    "oauth",
    "xbl",
    "xsts",
];

fn is_key_vocabulary_only(s: &str) -> bool {
    let mut any = false;
    for word in KeyWords::new(s) {
        any = true;
        if !SENSITIVE_KEY_WORDS.iter().chain(KEY_VOCABULARY_WORDS).any(|k| word.eq_ignore_ascii_case(k)) {
            return false;
        }
    }
    any
}

fn contains_sensitive_word(s: &str) -> bool {
    KeyWords::new(s).any(|w| SENSITIVE_KEY_WORDS.iter().any(|k| w.eq_ignore_ascii_case(k)))
}

fn is_hex_secret_run(s: &str) -> bool {
    s.len() >= 32 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Whether `s` is one compact base64/base64url value long enough to be credential material.
/// Mixed case and digits are required so ordinary lowercase identifiers and version words do not qualify.
fn is_base64_secret_run(s: &str) -> bool {
    let core = s.trim_end_matches('=');
    if core.len() < 40 || s.len() - core.len() > 2 {
        return false;
    }
    let valid_shape = core.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'-' | b'_'))
        && s[core.len()..].bytes().all(|b| b == b'=');
    valid_shape
        && core.bytes().any(|b| b.is_ascii_uppercase())
        && core.bytes().any(|b| b.is_ascii_lowercase())
        && core.bytes().any(|b| b.is_ascii_digit())
}

fn is_compact_secret_run(s: &str) -> bool {
    // `scan_compact_token_end` keeps trailing base64 padding in the candidate. Hex evidence is in
    // the core either way; treating the padding as part of the alphabet would miss lowercase hex.
    is_hex_secret_run(s.trim_end_matches('=')) || is_base64_secret_run(s)
}

fn is_compact_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'-' | b'_' | b'=')
}

fn is_compact_token_core_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'-' | b'_')
}

/// End of one compact-token candidate. `=` is normally a separator (`refresh=<hex>`), but one or
/// two trailing padding characters are part of a base64 value when the token ends there.
fn scan_compact_token_end(bytes: &[u8], start: usize) -> usize {
    let mut end = start;
    while end < bytes.len() && is_compact_token_core_char(bytes[end]) {
        end += 1;
    }
    if end == start {
        return start + 1;
    }
    let mut padding = 0usize;
    while padding < 2 && bytes.get(end + padding) == Some(&b'=') {
        padding += 1;
    }
    let after_padding = end + padding;
    if padding > 0 && (after_padding == bytes.len() || !is_compact_token_core_char(bytes[after_padding])) {
        end += padding;
    }
    end
}

/// Compact-token evidence inside free text, split on characters outside the base64/base64url alphabet.
fn contains_compact_secret_token(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !is_compact_token_char(bytes[i]) {
            i += 1;
            continue;
        }
        let start = i;
        let end = scan_compact_token_end(bytes, start);
        if end > start && is_compact_secret_run(&text[start..end]) {
            return true;
        }
        i = end;
    }
    false
}

/// Exact dotted IPv4 shape. Version cells are exempted by their column grammar; anywhere else in
/// a mod row this is redacted rather than trusted as a version.
fn is_ipv4_shape(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() == 4
        && parts.iter().all(|p| {
            !p.is_empty() && p.len() <= 3 && p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u8>().is_ok()
        })
}

fn contains_ipv4_token(text: &str) -> bool {
    text.split_whitespace().any(|tok| {
        let tok = tok.trim_matches(|c: char| matches!(c, ',' | ';' | '(' | ')' | '[' | ']' | '"' | '\''));
        is_ipv4_shape(tok)
    })
}

/// A sensitive-key assignment inside a mod-list free-text cell (`access_token=hunter2`). Unlike
/// line-level prose detection, bare `<key> <value>` text is not evidence here: real mod names such
/// as "Secret Rooms" and "Cookie Clicker" are display text, not assignments.
fn mod_cell_sensitive_assignment_hit(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !can_start_kv_key(bytes, i) {
            i += 1;
            continue;
        }
        let mut kend = i;
        while kend < bytes.len() && is_key_char(bytes[kend]) {
            kend += 1;
        }
        let key = &text[i..kend];
        if !is_sensitive_key(key) {
            i = kend.max(i + 1);
            continue;
        }
        let mut p = kend;
        if i > 0 && matches!(bytes[i - 1], b'"' | b'\'') && bytes.get(p) == Some(&bytes[i - 1]) {
            p += 1;
        }
        while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
            p += 1;
        }
        if !matches!(bytes.get(p), Some(b'=' | b':')) {
            i = kend.max(i + 1);
            continue;
        }
        p += 1;
        if bytes.get(p) == Some(&b'>') {
            p += 1;
        }
        while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
            p += 1;
        }
        let rest = &text[p..];
        if rest.is_empty() || (match_already_redacted(rest).is_none() && match_harmless_literal(rest).is_none()) {
            return true;
        }
        i = kend.max(i + 1);
    }
    false
}

/// Structure-aware secret evidence in a mod-list free-text cell. A hit invalidates the whole cell:
/// cells do not get partial token-level rewrites, because their delimiters and widths are part of
/// the row grammar. Version cells deliberately do not use this pass so dotted numeric versions are
/// never classified as IP addresses.
fn mod_cell_secret_pass_hit(cell: &str) -> bool {
    let norm = normalize_for_match(cell);
    mod_cell_sensitive_assignment_hit(cell)
        || (norm.as_ref() != cell && mod_cell_sensitive_assignment_hit(&norm))
        || normalized_keyless_secret_hit(cell)
        || matches!(scrub_keyless_token_material(cell), Cow::Owned(_))
        // IP literals inside free text (`http://192.168.1.50/mod.jar`, `[2001:db8::1]`) are not
        // whitespace-delimited tokens, so the cell grammar's IPv4 check alone misses them.
        || matches!(redact_ipv4(cell), Cow::Owned(_))
        || matches!(redact_ipv6(cell), Cow::Owned(_))
        || (norm.as_ref() != cell
            && (matches!(redact_ipv4(&norm), Cow::Owned(_)) || matches!(redact_ipv6(&norm), Cow::Owned(_))))
}

const MOD_VERSION_QUALIFIERS: &[&str] = &[
    "snapshot", "neoforge", "fabric", "alpha", "beta", "build", "forge", "quilt", "pre", "mc", "rc",
];

fn is_version_atom(atom: &str, first: bool, last: bool) -> bool {
    if !atom.is_empty() && atom.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    if atom.is_empty() {
        return false;
    }
    // Create-style trailing letters: `0.5.1.f` and `0.5.1f`. The letter is only a component at
    // the end of the version, never a license to carry alphabetic material in the middle.
    if last {
        if atom.len() == 1 && atom.bytes().all(|b| b.is_ascii_alphabetic()) {
            return true;
        }
        if atom.len() > 1 {
            let (digits, letter) = atom.split_at(atom.len() - 1);
            if !digits.is_empty()
                && digits.bytes().all(|b| b.is_ascii_digit())
                && letter.bytes().all(|b| b.is_ascii_alphabetic())
            {
                return true;
            }
        }
    }
    // Other bounded qualifier atoms after the numeric core (`2.8.170-ex112`, `1.0-final`,
    // `2.1-experimental`): a letter first, at most 16 ASCII alphanumerics, and never a compact
    // secret run. The first atom never takes this path, so alpha-leading versions stay limited to
    // the known qualifiers below.
    if !first
        && atom.len() <= 16
        && atom.as_bytes()[0].is_ascii_alphabetic()
        && atom.bytes().all(|b| b.is_ascii_alphanumeric())
        && !is_compact_secret_run(atom)
    {
        return true;
    }
    for qualifier in MOD_VERSION_QUALIFIERS {
        if atom.eq_ignore_ascii_case(qualifier) {
            return !first;
        }
        if atom.len() > qualifier.len()
            && atom[..qualifier.len()].eq_ignore_ascii_case(qualifier)
            && atom[qualifier.len()..].bytes().all(|b| b.is_ascii_digit())
        {
            return true;
        }
    }
    false
}

/// SemVer-style build metadata after `+`: dot-separated alphanumeric/hyphen atoms, including
/// 7-12 character commit hashes. Token-shaped compact atoms stay invalid; a long hex commit hash
/// is accepted only when explicitly prefixed by `git.`, so a bare token-sized blob is not a version.
fn is_valid_mod_build_metadata(metadata: &str) -> bool {
    if metadata.is_empty() {
        return false;
    }
    let atoms: Vec<&str> = metadata.split('.').collect();
    atoms.iter().enumerate().all(|(i, atom)| {
        if atom.is_empty() {
            return false;
        }
        let semver_atom = atom.bytes().any(|b| b.is_ascii_alphanumeric())
            && atom.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !is_compact_secret_run(atom);
        let git_hash = i > 0
            && atoms[i - 1].eq_ignore_ascii_case("git")
            && (7..=40).contains(&atom.len())
            && atom.bytes().all(|b| b.is_ascii_hexdigit());
        semver_atom || git_hash
    })
}

/// The mod-list version grammar: numeric dotted versions (`8.0.99.99`), loader/minecraft suffixes
/// (`0.92.2+1.20.1`, `1.20.1-47.2.0`), qualifier/build chains (`4.0.0-beta.3+build.12`), trailing
/// letter components (`0.5.1.f`, `0.5.1f`), and alpha-leading forms only when they start with a
/// known qualifier followed by digits (`mc1.20.1-0.5.8`). Compact alphanumeric secrets are therefore
/// not versions, even when they happen to start with a digit.
fn is_valid_mod_version(version: &str) -> bool {
    if version.is_empty()
        || version.len() > 64
        || !version.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-'))
        || !version.bytes().any(|b| matches!(b, b'.' | b'+' | b'-'))
        || version.bytes().filter(|&b| b == b'+').count() > 1
    {
        return false;
    }
    let (core, build) = match version.split_once('+') {
        Some((core, build)) => (core, Some(build)),
        None => (version, None),
    };
    if core.is_empty() || build.is_some_and(str::is_empty) {
        return false;
    }
    let atoms: Vec<&str> = core.split(['.', '-']).collect();
    if atoms.iter().any(|a| a.is_empty()) {
        return false;
    }
    if core.as_bytes()[0].is_ascii_digit() {
        if !atoms[0].bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
    } else {
        // Alpha-leading values are only the known qualifier-plus-number forms. This keeps
        // `mc1.20.1-0.5.8` while rejecting compact secrets such as `a94f…`.
        if !MOD_VERSION_QUALIFIERS.iter().any(|q| {
            atoms[0].len() > q.len()
                && atoms[0][..q.len()].eq_ignore_ascii_case(q)
                && atoms[0][q.len()..].bytes().all(|b| b.is_ascii_digit())
        }) || !core.contains('.') {
            return false;
        }
    }
    atoms.iter().enumerate().all(|(i, atom)| is_version_atom(atom, i == 0, i + 1 == atoms.len()))
        && build.is_none_or(is_valid_mod_build_metadata)
}

fn is_valid_mod_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        && id.bytes().any(|b| b.is_ascii_alphabetic())
        && !is_key_vocabulary_only(id)
        && !is_compact_secret_run(id)
        && !is_ipv4_shape(id)
}

/// Free text in a mod display-name cell. It may contain ordinary punctuation and spaces, but not
/// structure characters, compact credentials, or an IP-shaped token (versions live in their own column).
fn is_valid_mod_display(cell: &str) -> bool {
    !cell.is_empty()
        && cell.len() <= 120
        && cell.chars().all(|c| !c.is_control() && c != '|')
        && !contains_compact_secret_token(cell)
        && !contains_ipv4_token(cell)
        && !mod_cell_secret_pass_hit(cell)
}

fn is_valid_mod_file(cell: &str) -> bool {
    (cell.ends_with(".jar") || cell.ends_with(".zip"))
        && cell.len() <= 140
        && cell.bytes().all(|b| (b.is_ascii_graphic() || b == b' ') && !matches!(b, b'|' | b'/' | b'\\'))
        && !contains_compact_secret_token(cell)
        && !contains_ipv4_token(cell)
        && !mod_cell_secret_pass_hit(cell)
}

/// Signature/manifest values are only valid in the dedicated final column of a modelled row.
fn is_valid_mod_signature(cell: &str) -> bool {
    matches!(cell, "None" | "NONE" | "NOSIGNATURE" | "Manifest: NOSIGNATURE")
        || (cell.len() == 40 && cell.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn is_valid_mod_state(cell: &str) -> bool {
    !cell.is_empty()
        && cell.len() <= 16
        && cell.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || matches!(b, b' ' | b'_'))
}

#[derive(Debug, Clone, Copy)]
struct ModCell<'a> {
    start: usize,
    end: usize,
    text: &'a str,
}

fn trim_cell<'a>(line: &'a str, start: usize, end: usize) -> ModCell<'a> {
    let bytes = line.as_bytes();
    let mut s = start;
    let mut e = end;
    while s < e && matches!(bytes[s], b' ' | b'\t') {
        s += 1;
    }
    while e > s && matches!(bytes[e - 1], b' ' | b'\t') {
        e -= 1;
    }
    ModCell { start: s, end: e, text: &line[s..e] }
}

fn row_bounds(line: &str) -> Option<(usize, usize)> {
    let bytes = line.as_bytes();
    let mut start = 0;
    while start < bytes.len() && matches!(bytes[start], b' ' | b'\t') {
        start += 1;
    }
    let mut end = bytes.len();
    while end > start && matches!(bytes[end - 1], b' ' | b'\t') {
        end -= 1;
    }
    (start < end).then_some((start, end))
}

fn split_pipe_row_cells(line: &str, table: bool) -> Option<Vec<ModCell<'_>>> {
    let (row_start, row_end) = row_bounds(line)?;
    let bytes = line.as_bytes();
    let (inner_start, inner_end) = if table {
        if bytes[row_start] != b'|' || bytes[row_end - 1] != b'|' || row_end - row_start < 2 {
            return None;
        }
        (row_start + 1, row_end - 1)
    } else {
        if bytes[row_start] == b'|' || bytes[row_end - 1] == b'|' {
            return None;
        }
        (row_start, row_end)
    };
    let mut spans = Vec::new();
    let mut cell_start = inner_start;
    for (i, &byte) in bytes.iter().enumerate().take(inner_end).skip(inner_start) {
        if byte == b'|' {
            spans.push(trim_cell(line, cell_start, i));
            cell_start = i + 1;
        }
    }
    spans.push(trim_cell(line, cell_start, inner_end));
    Some(spans)
}

#[derive(Debug)]
enum ModRowParse {
    Valid,
    RedactCells(Vec<(usize, usize)>),
    Unrecognized,
}

impl ModRowParse {
    fn recognized(&self) -> bool {
        !matches!(self, Self::Unrecognized)
    }
}

fn finish_mod_row(cells: &[ModCell<'_>], valid: impl Fn(usize, &str) -> bool) -> ModRowParse {
    let edits: Vec<(usize, usize)> = cells
        .iter()
        .enumerate()
        .filter(|(i, cell)| cell.text != "<redacted>" && !valid(*i, cell.text))
        .map(|(_, cell)| (cell.start, cell.end))
        .collect();
    if edits.is_empty() { ModRowParse::Valid } else { ModRowParse::RedactCells(edits) }
}

/// Parses a self-describing pipe row. Forge 1.12 tables use leading/trailing pipes and the
/// `state | id | version | source | signature` column order. Modern NeoForge crash reports use
/// `file |display |id |version |manifest`; modern Forge adds a side column before the manifest.
fn parse_pipe_mod_row(line: &str) -> Option<ModRowParse> {
    let (row_start, row_end) = row_bounds(line)?;
    let bytes = line.as_bytes();
    let pipe_count = bytes[row_start..row_end].iter().filter(|&&b| b == b'|').count();
    if pipe_count < 2 {
        return None;
    }
    if bytes[row_start] == b'|' {
        let Some(cells) = split_pipe_row_cells(line, true) else {
            return Some(ModRowParse::Unrecognized);
        };
        if !matches!(cells.len(), 4 | 5) {
            return Some(ModRowParse::Unrecognized);
        }
        let len = cells.len();
        return Some(finish_mod_row(&cells, |i, cell| match i {
            0 => is_valid_mod_state(cell),
            1 => is_valid_mod_id(cell),
            2 => is_valid_mod_version(cell),
            _ if i == len - 1 && len >= 5 => is_valid_mod_signature(cell),
            3 => is_valid_mod_file(cell),
            _ => is_valid_mod_display(cell),
        }));
    }
    if !matches!(pipe_count, 4 | 5) {
        return Some(ModRowParse::Unrecognized);
    }
    let Some(cells) = split_pipe_row_cells(line, false) else {
        return Some(ModRowParse::Unrecognized);
    };
    if !matches!(cells.len(), 5 | 6) {
        return Some(ModRowParse::Unrecognized);
    }
    let forge_side_column = cells.len() == 6;
    Some(finish_mod_row(&cells, |i, cell| match i {
        0 => is_valid_mod_file(cell),
        1 => is_valid_mod_display(cell),
        2 => is_valid_mod_id(cell),
        3 => is_valid_mod_version(cell),
        4 if forge_side_column => is_valid_mod_state(cell),
        _ if i == cells.len() - 1 => is_valid_mod_signature(cell),
        _ => false,
    }))
}

/// Parses the Fabric/Quilt row grammar: `<id>: <display> <version>`, `<id> <display> <version>`,
/// or the bullet shorthand `- <id> <version>`. Cell spans are retained so only the failing cell is redacted.
fn parse_fabric_mod_row(line: &str) -> ModRowParse {
    let Some((row_start, row_end)) = row_bounds(line) else {
        return ModRowParse::Unrecognized;
    };
    let bytes = line.as_bytes();
    let mut content_start = row_start;
    let bullet_row = bytes[row_start..row_end].starts_with(b"- ");
    if bullet_row {
        content_start += 2;
    }
    let mut id_end = content_start;
    while id_end < row_end
        && (bytes[id_end].is_ascii_alphanumeric() || matches!(bytes[id_end], b'_' | b'.' | b'-'))
    {
        id_end += 1;
    }
    if id_end == content_start || id_end >= row_end {
        return ModRowParse::Unrecognized;
    }
    let colon_row = bytes[id_end] == b':';
    if !colon_row && !matches!(bytes[id_end], b' ' | b'\t') {
        return ModRowParse::Unrecognized;
    }
    let mut rest_start = id_end + usize::from(colon_row);
    while rest_start < row_end && matches!(bytes[rest_start], b' ' | b'\t') {
        rest_start += 1;
    }
    if rest_start >= row_end {
        return ModRowParse::Unrecognized;
    }
    let rest = &line[rest_start..row_end];
    let Some(rel_last_space) = rest.rfind([' ', '\t']) else {
        if bullet_row {
            let version_cell = trim_cell(line, rest_start, row_end);
            let mut edits = Vec::new();
            if !is_valid_mod_id(&line[content_start..id_end]) {
                edits.push((content_start, id_end));
            }
            if !is_valid_mod_version(version_cell.text) {
                edits.push((version_cell.start, version_cell.end));
            }
            return if edits.is_empty() { ModRowParse::Valid } else { ModRowParse::RedactCells(edits) };
        }
        return ModRowParse::Unrecognized;
    };
    let version_start = rest_start + rel_last_space + 1;
    if version_start >= row_end {
        return ModRowParse::Unrecognized;
    }
    let display_end = {
        let mut e = rest_start + rel_last_space;
        while e > rest_start && matches!(bytes[e - 1], b' ' | b'\t') {
            e -= 1;
        }
        e
    };
    if display_end <= rest_start && !bullet_row {
        return ModRowParse::Unrecognized;
    }
    let version_cell = trim_cell(line, version_start, row_end);
    let mut edits = Vec::new();
    if !is_valid_mod_id(&line[content_start..id_end]) {
        edits.push((content_start, id_end));
    }
    if display_end > rest_start {
        let display_cell = trim_cell(line, rest_start, display_end);
        if !is_valid_mod_display(display_cell.text) {
            edits.push((display_cell.start, display_cell.end));
        }
    } else if !bullet_row {
        return ModRowParse::Unrecognized;
    }
    if !is_valid_mod_version(version_cell.text) {
        edits.push((version_cell.start, version_cell.end));
    }
    if edits.is_empty() { ModRowParse::Valid } else { ModRowParse::RedactCells(edits) }
}

fn parse_mod_row(line: &str) -> ModRowParse {
    if line.contains('|')
        && let Some(row) = parse_pipe_mod_row(line)
    {
        return row;
    }
    parse_fabric_mod_row(line)
}

fn redact_cells(line: &str, cells: &[(usize, usize)]) -> String {
    let mut out = String::with_capacity(line.len());
    let mut copied = 0;
    for &(start, end) in cells {
        if start < copied {
            continue;
        }
        out.push_str(&line[copied..start]);
        out.push_str("<redacted>");
        copied = end;
    }
    out.push_str(&line[copied..]);
    out
}

fn redacted_mod_row(line: &str, row: ModRowParse) -> Cow<'_, str> {
    match row {
        ModRowParse::Valid => Cow::Borrowed(line),
        ModRowParse::RedactCells(cells) => Cow::Owned(redact_cells(line, &cells)),
        ModRowParse::Unrecognized => Cow::Borrowed("<line redacted: secret>"),
    }
}

/// A line shaped like a mod-list row (`- auth X 1.0`, `token: X 1.0`) whose id is only credential
/// words is a key and value, not a mod: it is redacted wherever it appears.
fn credential_row_key(line: &str) -> Option<&str> {
    let t = line.trim();
    let t = t.strip_prefix("- ").unwrap_or(t);
    let id_len = t
        .bytes()
        .take_while(|&b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        .count();
    let (id, rest) = t.split_at(id_len);
    let rest = rest.strip_prefix(':').unwrap_or(rest);
    let version = rest.rsplit(' ').next()?;
    (id_len > 0 && rest.starts_with(' ') && is_valid_mod_version(version) && is_key_vocabulary_only(id)).then_some(id)
}

/// A plain qualified Java class name: lowercase package segments, then a PascalCase simple name.
fn is_plain_java_class_name(name: &str) -> bool {
    let Some((pkg, simple)) = name.rsplit_once('.') else {
        return false;
    };
    let pkg_ok = pkg.split('.').all(|seg| {
        seg.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
            && seg.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    });
    let simple_ok = simple.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
        && simple.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$'));
    pkg_ok && simple_ok
}

/// `java.lang.IllegalStateException`: a plain qualified class name whose simple name is a throwable.
/// Used as a token before `:` it is an exception header, never a credential key.
fn is_plain_throwable_class_name(name: &str) -> bool {
    if !is_plain_java_class_name(name) {
        return false;
    }
    let simple = name.rsplit_once('.').map_or(name, |(_, s)| s);
    simple.ends_with("Exception") || simple.ends_with("Error") || simple.ends_with("Throwable") || simple.ends_with("Failure")
}

/// Whether a throwable-looking key is in the only positions where it is an exception class header
/// rather than a key: at the start of its line or directly after `Caused by: `, and followed by `:`
/// or the end of that line. When the line is a JSON string value, the exact `"key": "` framing is
/// stripped before applying those positions; no other prose qualifies.
fn is_throwable_header_position(s: &str, cursor: &LineCursor<'_>, key_start: usize, key_end: usize) -> bool {
    let followed_by_header_end = s.as_bytes().get(key_end) == Some(&b':') || key_end == cursor.trim_end;
    if !followed_by_header_end {
        return false;
    }
    let prefix_start = if cursor.json_value_start > cursor.start && key_start >= cursor.json_value_start {
        cursor.json_value_start
    } else {
        cursor.start
    };
    let prefix = &s[prefix_start..key_start];
    prefix.is_empty() || prefix == "Caused by: "
}

/// Label for a redacted line: the sensitive part of a dotted key only (`password` for
/// `password.X.Y`), so the rest of the key is never echoed.
fn sensitive_key_label(key: &str) -> String {
    if !key.contains('.') {
        return key.to_string();
    }
    let segs: Vec<&str> = key.split('.').collect();
    for (idx, seg) in segs.iter().enumerate() {
        if is_sensitive_key_segment(seg) {
            return (*seg).to_string();
        }
        if idx >= 1 && matches_sensitive_joined(&[segs[idx - 1], seg]) {
            return segs[idx - 1..=idx].join(".");
        }
        if idx >= 2 && matches_sensitive_joined(&[segs[idx - 2], segs[idx - 1], seg]) {
            return segs[idx - 2..=idx].join(".");
        }
    }
    key.to_string()
}

enum ExceptionHeader<'a> {
    /// Header including the trailing `:`, then the message.
    Plain(&'a str, &'a str),
    /// The thread name carries keyed secret material; the whole line must be redacted.
    SensitiveThread,
}

fn split_exception_header(line: &str) -> Option<ExceptionHeader<'_>> {
    let bytes = line.as_bytes();
    let mut pos = 0;
    while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
        pos += 1;
    }
    let mut thread_name = None;
    if bytes[pos..].starts_with(b"Caused by: ") {
        pos += 11;
    } else if bytes[pos..].starts_with(b"Suppressed: ") {
        pos += 12;
    } else if bytes[pos..].starts_with(b"Exception in thread \"") {
        let name_start = pos + 21;
        let end_q = line[name_start..].find("\" ")?;
        thread_name = Some(&line[name_start..name_start + end_q]);
        pos = name_start + end_q + 2;
    }
    let class_start = pos;
    while pos < bytes.len() && (bytes[pos].is_ascii_alphanumeric() || matches!(bytes[pos], b'.' | b'_' | b'$')) {
        pos += 1;
    }
    if pos == class_start || bytes.get(pos) != Some(&b':') {
        return None;
    }
    let class_name = &line[class_start..pos];
    if !is_plain_java_class_name(class_name) {
        return None;
    }
    if !is_plain_throwable_class_name(class_name) {
        return None;
    }
    if let Some(name) = thread_name {
        let norm = normalize_for_match(name);
        if contains_sensitive_word(&norm) || detect_sensitive_line(name, &norm).is_some() {
            return Some(ExceptionHeader::SensitiveThread);
        }
    }
    let message = &line[pos + 1..];
    Some(ExceptionHeader::Plain(&line[..pos + 1], message))
}

fn extract_trailing_key_fragment(line: &str) -> Option<String> {
    let bytes = line.as_bytes();
    if bytes.len() < 2 {
        return None;
    }
    let mut i = bytes.len();
    while i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || matches!(bytes[i - 1], b'_' | b'-')) {
        i -= 1;
    }
    let frag_len = bytes.len() - i;
    if frag_len == 0 || frag_len > 32 || i == 0 || !matches!(bytes[i - 1], b'"' | b'\'') {
        return None;
    }
    if !is_valid_lone_quoted_key_prefix(&line[..i - 1]) {
        return None;
    }
    Some(line[i..].to_string())
}

fn match_split_key_continuation(frag: &str, line: &str) -> Option<SensitiveLineMatch> {
    let bytes = line.as_bytes();
    let mut kend = 0;
    while kend < bytes.len() && kend < 32 && (bytes[kend].is_ascii_alphanumeric() || matches!(bytes[kend], b'_' | b'-')) {
        kend += 1;
    }
    if !matches!(bytes.get(kend), Some(b'"' | b'\'')) {
        return None;
    }
    let mut p = kend + 1;
    while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    if !matches!(bytes.get(p), Some(b':' | b'=')) {
        return None;
    }
    let mut full_key = String::with_capacity(frag.len() + kend);
    full_key.push_str(frag);
    full_key.push_str(&line[..kend]);
    if !is_sensitive_key(&full_key) {
        return None;
    }
    let full_key = sensitive_key_label(&full_key);
    p += 1;
    while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    let rest = &line[p..];
    if match_already_redacted(rest).is_some() || match_harmless_literal(rest).is_some() {
        return None;
    }
    let next_state = scan_value_opener(rest, leading_indent(line)).0.unwrap_or(MultilineState::Normal);
    Some(SensitiveLineMatch { label: full_key, next_state })
}

/// `[12:00:01] [Render thread/INFO]: ` style log prefix: bracket groups of plain characters with no
/// key words, then `: `. Returns the rest of the line.
fn strip_plain_log_prefix(line: &str) -> &str {
    let mut rest = line;
    let mut groups = 0;
    while groups < 4
        && let Some(after) = rest.strip_prefix('[')
        && let Some(close) = after.find(']')
    {
        let inner = &after[..close];
        if inner.is_empty()
            || !inner
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b':' | b'/' | b'.' | b'_' | b'#' | b'-'))
            || contains_sensitive_word(inner)
        {
            return line;
        }
        rest = after[close + 1..].trim_start_matches(' ');
        groups += 1;
    }
    if groups == 0 {
        return line;
    }
    match rest.strip_prefix(':') {
        Some(r) => r.trim_start_matches(' '),
        None => line,
    }
}

fn is_mojang_host_key(key: &str) -> bool {
    matches!(key, "sessionHost" | "servicesHost" | "authHost" | "accountsHost" | "profilesHost")
}

/// Longest `Environment[...]` body we accept: five host pairs plus `name`, with room to spare.
const MAX_MOJANG_ENVIRONMENT_BODY: usize = 512;

/// For a host key at `key_start` that opens an `Environment[...]` group on the current line (for
/// example a log line embedded in a JSON string), returns the offset just past the group's `]`
/// when the whole group is exactly Mojang's environment. Only that group is skipped; the rest of
/// the line is still scanned.
///
/// Only the first key of a group is considered (an accepted group is skipped whole, so later keys
/// never reach here), and the closing `]` is searched within a fixed window, so every call is
/// O(1) in the line length and a line full of host keys stays linear.
fn match_mojang_environment_group(s: &str, cursor: &LineCursor<'_>, key_start: usize, key: &str) -> Option<usize> {
    if !is_mojang_host_key(key) || !cursor.prefix(s, key_start).ends_with("Environment[") {
        return None;
    }
    let inner_start = key_start;
    let mut window_end = (inner_start + MAX_MOJANG_ENVIRONMENT_BODY + 1).min(cursor.end);
    while !s.is_char_boundary(window_end) {
        window_end -= 1;
    }
    let close = inner_start + s[inner_start..window_end].find(']')?;
    is_mojang_environment_pairs(&s[inner_start..close]).then_some(close + 1)
}

/// One of Mojang's public authlib hosts, exactly (no path, query, fragment, userinfo or port).
fn is_exact_mojang_host_url(url: &str) -> bool {
    matches!(
        url,
        "https://sessionserver.mojang.com"
            | "https://api.mojang.com"
            | "https://authserver.mojang.com"
            | "https://api.minecraftservices.com"
    )
}

/// Mojang authlib's `Environment[sessionHost=https://sessionserver.mojang.com, ..., name=PROD]`
/// line, optionally after a plain log prefix and `Environment: `. Every pair must be one of
/// sessionHost/servicesHost/authHost/accountsHost/profilesHost (exact Mojang host URL) or `name`
/// (uppercase environment name).
fn is_mojang_environment_line(line: &str) -> bool {
    let t = strip_plain_log_prefix(line.trim());
    let t = t.strip_prefix("Environment: ").unwrap_or(t);
    if let Some(inner) = t.strip_prefix("Environment[").and_then(|x| x.strip_suffix(']')) {
        return is_mojang_environment_pairs(inner);
    }
    is_legacy_mojang_environment_line(t)
}

/// Legacy authlib prints the same environment as comma-separated quoted assignments:
/// `authHost='https://authserver.mojang.com', ..., name='PROD'`.
fn is_legacy_mojang_environment_line(t: &str) -> bool {
    t.contains("='")
        && t.split(", ").all(|pair| {
            let Some((k, quoted)) = pair.split_once('=') else {
                return false;
            };
            let Some(v) = quoted.strip_prefix("'").and_then(|x| x.strip_suffix("'")) else {
                return false;
            };
            match k {
                _ if is_mojang_host_key(k) => is_exact_mojang_host_url(v),
                "name" => matches!(v, "PROD" | "STAGING"),
                _ => false,
            }
        })
}

/// The inside of `Environment[...]`: only exact Mojang host pairs and the exact authlib environment names `PROD`/`STAGING`.
fn is_mojang_environment_pairs(inner: &str) -> bool {
    !inner.is_empty()
        && inner.split(", ").all(|pair| {
            let Some((k, v)) = pair.split_once('=') else {
                return false;
            };
            match k {
                _ if is_mojang_host_key(k) => is_exact_mojang_host_url(v),
                // Mojang authlib's YggdrasilEnvironment enum has exactly these names.
                "name" => matches!(v, "PROD" | "STAGING"),
                _ => false,
            }
        })
}

fn looks_like_secret_token(tok: &str) -> bool {
    let trimmed = tok.trim_matches(['"', '\'', '(', ')', ',', ';', '.']);
    if trimmed.is_empty() {
        return false;
    }
    let alnum_run = trimmed
        .split(|c: char| !c.is_ascii_alphanumeric())
        .map(str::len)
        .max()
        .unwrap_or(0);
    let has_digit = trimmed.bytes().any(|b| b.is_ascii_digit());
    let has_upper = trimmed.bytes().any(|b| b.is_ascii_uppercase());
    let has_lower = trimmed.bytes().any(|b| b.is_ascii_lowercase());
    let has_secret_sym = trimmed.bytes().any(|b| matches!(b, b'_' | b'+' | b'/' | b'='));
    if alnum_run >= 8 && (has_digit || has_secret_sym || (has_upper && has_lower) || trimmed.bytes().all(|b| b.is_ascii_hexdigit())) {
        return true;
    }
    if trimmed.len() >= 16 && (has_digit || has_secret_sym || has_upper) {
        return true;
    }
    if trimmed.len() >= 6 && has_digit && (has_upper || has_lower) {
        return true;
    }
    if has_secret_sym && (has_digit || has_upper) && trimmed.len() >= 5 {
        return true;
    }
    false
}

fn is_prose_ambiguous_key(key: &str) -> bool {
    key.eq_ignore_ascii_case("token")
        || key.eq_ignore_ascii_case("auth")
        || key.eq_ignore_ascii_case("authentication")
        || key.eq_ignore_ascii_case("session")
}

/// One to three punctuation characters (`}`, `)`, `;`), never an opener (`{`, `[`).
fn is_short_punctuation(v: &str) -> bool {
    (1..=3).contains(&v.len())
        && v.bytes().all(|b| b.is_ascii_punctuation() && !matches!(b, b'{' | b'[' | b'|' | b'>'))
}

/// `'}'` or `"}"`: one quoted punctuation character.
fn is_quoted_single_punctuation(v: &str) -> bool {
    let b = v.as_bytes();
    b.len() == 3 && matches!(b[0], b'"' | b'\'') && b[2] == b[0] && b[1].is_ascii_punctuation()
}

const HTTP_REASON_PHRASES: &[&str] = &[
    "OK",
    "Bad Request",
    "Unauthorized",
    "Forbidden",
    "Not Found",
    "Too Many Requests",
    "Internal Server Error",
    "Bad Gateway",
    "Service Unavailable",
    "Gateway Timeout",
];

/// `401` or `401 Unauthorized` (a standard reason phrase), and nothing else.
fn is_http_status_value(v: &str) -> bool {
    let (code, reason) = v.split_once(' ').unwrap_or((v, ""));
    code.len() == 3
        && code.bytes().all(|b| b.is_ascii_digit())
        && code.parse::<u16>().is_ok_and(|c| (100..=599).contains(&c))
        && (reason.is_empty() || HTTP_REASON_PHRASES.iter().any(|r| reason.eq_ignore_ascii_case(r)))
}

/// Parser token kinds reported by JS/JSON parsers (`Unexpected token: identifier`).
const PARSER_TOKEN_KINDS: &[&str] = &["identifier", "name", "number", "string", "keyword", "punctuator", "eof", "EOF"];

/// Whether any path segment names a sensitive key. Paths are ASCII-only in the exact parser
/// location shapes we keep, so splitting them on punctuation is a linear byte scan.
fn parser_path_has_sensitive_key(path: &str) -> bool {
    let bytes = path.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'-')) {
            i += 1;
        }
        if i > start && is_sensitive_key(&path[start..i]) {
            return true;
        }
        i += 1;
    }
    false
}

/// A compact JSON-path-style parser location (`$.players[0].name`). Quoted keys may use single or
/// double quotes, but whitespace is outside the narrow shape we keep.
fn is_parser_data_path(path: &str) -> bool {
    path.len() <= 160
        && path.starts_with('$')
        && path.is_ascii()
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'[' | b']' | b'$' | b'\'' | b'"'))
}

/// Optional parser location after `Unexpected token: <x>`: ` at line N column N`, optionally with
/// ` path <JSON path>` (Gson), or ` (path/to/script.js#N)` (KubeJS). Returns true when `s` is empty
/// or exactly one of those and the path does not itself name a sensitive key.
fn is_parser_location_suffix(s: &str) -> bool {
    if s.is_empty() {
        return true;
    }
    if let Some(r) = s.strip_prefix(" at line ")
        && let Some((line_no, col_and_path)) = r.split_once(" column ")
    {
        let digits = |x: &str| !x.is_empty() && x.len() <= 9 && x.bytes().all(|b| b.is_ascii_digit());
        let (col, path) = match col_and_path.split_once(" path ") {
            Some((c, p)) => (c, Some(p)),
            None => (col_and_path, None),
        };
        if !digits(line_no) || !digits(col) {
            return false;
        }
        return match path {
            None => true,
            Some(p) => p == "<redacted-path>" || (is_parser_data_path(p) && !parser_path_has_sensitive_key(p)),
        };
    }
    if let Some(inner) = s.strip_prefix(" (").and_then(|r| r.strip_suffix(')'))
        && let Some((path, line_no)) = inner.rsplit_once('#')
        && path == "<redacted-path>"
        && !line_no.is_empty()
        && line_no.bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    if let Some(inner) = s.strip_prefix(" (").and_then(|r| r.strip_suffix(')'))
        && let Some((path, line_no)) = inner.rsplit_once('#')
        && !line_no.is_empty()
        && line_no.bytes().all(|b| b.is_ascii_digit())
        && path.len() <= 120
        && path.is_ascii()
        && (path.ends_with(".js") || path.ends_with(".json") || path.ends_with(".ts"))
        && path.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'/' | b'.' | b'-'))
    {
        return path == "<redacted-path>" || !parser_path_has_sensitive_key(path);
    }
    false
}

/// Exact values for `session`/`auth` that are status text, not credentials.
const SESSION_STATUS_VALUES: &[&str] = &["online mode", "offline mode", "falling back to offline mode"];

/// Keeps a value after `token:`/`auth:`/`authentication:`/`session:` only when the whole rest of the
/// line is one exact non-secret shape:
/// - one to three punctuation characters (`}`) or one quoted punctuation character (`'}'`);
/// - an HTTP status code, optionally followed by its standard reason phrase;
/// - after `Unexpected token:`, a punctuation token, quoted character or parser token kind,
///   optionally followed by a parser location;
/// - for `session`/`auth`, one of a few fixed status phrases (`online mode`).
///
/// `line_prefix` is the text on this line before the key; `value` is the trimmed rest of the line
/// after `: `. Both are bounded by the current line, so this is O(line) once per key at worst and
/// returns early for anything longer than the longest accepted shape.
fn match_non_secret_colon_value(line_prefix: &str, key: &str, value: &str) -> Option<usize> {
    if !is_prose_ambiguous_key(key) || value.is_empty() || value.len() > 160 {
        return None;
    }
    if is_short_punctuation(value) || is_quoted_single_punctuation(value) || is_http_status_value(value) {
        return Some(value.len());
    }
    if key.eq_ignore_ascii_case("token") {
        let before = line_prefix.trim_end().as_bytes();
        let unexpected = b"unexpected";
        let after_unexpected =
            before.len() >= unexpected.len() && before[before.len() - unexpected.len()..].eq_ignore_ascii_case(unexpected);
        if after_unexpected {
            let first_end = value.find(' ').unwrap_or(value.len());
            let (first, suffix) = value.split_at(first_end);
            let first_ok = is_short_punctuation(first)
                || is_quoted_single_punctuation(first)
                || PARSER_TOKEN_KINDS.contains(&first);
            if first_ok && is_parser_location_suffix(suffix) {
                return Some(value.len());
            }
        }
    }
    if (key.eq_ignore_ascii_case("session") || key.eq_ignore_ascii_case("auth"))
        && SESSION_STATUS_VALUES.contains(&value)
    {
        return Some(value.len());
    }
    None
}

/// Rewrites parser-location path material while keeping the fixed parser shape and numeric
/// locations. Gson paths become `path <redacted-path>`; script paths become `(<redacted-path>#N)`.
/// This runs even for harmless-looking paths because paths can contain user or credential names.
fn redact_parser_location_paths(input: &str) -> Cow<'_, str> {
    let Some(token_pos) = input.find("Unexpected token:") else {
        return Cow::Borrowed(input);
    };
    let bytes = input.as_bytes();
    let mut p = token_pos + "Unexpected token:".len();
    while p < bytes.len() && bytes[p] == b' ' {
        p += 1;
    }
    while p < bytes.len() && !bytes[p].is_ascii_whitespace() {
        p += 1;
    }
    let rest = &input[p..];
    if let Some(r) = rest.strip_prefix(" at line ")
        && let Some((line_no, col_and_path)) = r.split_once(" column ")
    {
        let digits_len = |x: &str| x.bytes().take_while(|b| b.is_ascii_digit()).count();
        let line_digits = digits_len(line_no);
        let col_digits = digits_len(col_and_path);
        if line_digits > 0 && line_digits == line_no.len() && col_digits > 0 {
            let col_end = p + " at line ".len() + line_no.len() + " column ".len() + col_digits;
            let after_col = &input[col_end..];
            if let Some(path) = after_col.strip_prefix(" path ")
                && !path.is_empty()
            {
                return Cow::Owned(format!("{} path <redacted-path>", &input[..col_end]));
            }
        }
    }
    if let Some(inner) = rest.strip_prefix(" (").and_then(|x| x.strip_suffix(')'))
        && let Some((path, line_no)) = inner.rsplit_once('#')
        && !path.is_empty()
        && !line_no.is_empty()
        && line_no.bytes().all(|b| b.is_ascii_digit())
    {
        return Cow::Owned(format!("{} (<redacted-path>#{line_no})", &input[..p]));
    }
    Cow::Borrowed(input)
}

fn match_xml_sensitive_element(s: &str, i: usize) -> Option<(String, usize, bool)> {
    let bytes = s.as_bytes();
    if bytes.get(i) != Some(&b'<') || is_already_redacted_tag(&s[i..]).is_some() {
        return None;
    }
    // Reject Java generics like `List<Session>` where `<` immediately follows an identifier char.
    if i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_') {
        return None;
    }
    let name_start = i + 1;
    if name_start >= bytes.len() || !bytes[name_start].is_ascii_alphabetic() {
        return None;
    }
    let mut name_end = name_start;
    while name_end < bytes.len()
        && (bytes[name_end].is_ascii_alphanumeric() || matches!(bytes[name_end], b'_' | b'-' | b':' | b'.'))
    {
        name_end += 1;
    }
    let tag_name = &s[name_start..name_end];
    let local_name = tag_name.rsplit(':').next().unwrap_or(tag_name);
    if !is_sensitive_key(local_name) {
        return None;
    }
    let mut p = name_end;
    let mut in_quote: Option<u8> = None;
    while p < bytes.len() {
        let b = bytes[p];
        if let Some(q) = in_quote {
            if b == q {
                in_quote = None;
            }
        } else if matches!(b, b'"' | b'\'') {
            in_quote = Some(b);
        } else if b == b'>' {
            break;
        } else if b == b'<' {
            return None;
        }
        p += 1;
    }
    if p >= bytes.len() || bytes[p] != b'>' {
        return None;
    }
    if p > name_end && bytes[p - 1] == b'/' {
        return None;
    }
    let after_gt = p + 1;
    let rest = s[after_gt..].trim_start_matches([' ', '\t']);
    if rest.starts_with("</") {
        return None;
    }
    if rest.is_empty() {
        return Some((local_name.to_string(), bytes.len(), true));
    }
    if let Some(close_rel) = rest.find("</") {
        let val = rest[..close_rel].trim();
        if val.is_empty()
            || match_already_redacted(val).is_some()
            || match_harmless_literal(val).is_some()
        {
            return None;
        }
        return Some((local_name.to_string(), after_gt + close_rel + 2, false));
    }
    None
}

const BARE_SPACE_NON_SECRET_WORDS: &[&str] = &[
    "expired",
    "invalid",
    "missing",
    "failed",
    "required",
    "mismatch",
    "denied",
    "refused",
    "error",
    "ok",
    "valid",
    "empty",
    "disabled",
    "enabled",
    "changed",
    "loaded",
    "saved",
    "cleared",
    "removed",
    "deleted",
    "found",
    "not",
    "is",
    "was",
    "has",
    "for",
    "to",
    "of",
    "in",
    "on",
    "at",
    "by",
    "with",
    "from",
    "renderer",
    "crashed",
    "manager",
    "handler",
    "service",
    "provider",
    "refresh",
    "verification",
    "authentication",
];

/// Tracks the `\n`-delimited line around a monotonically advancing byte offset in a (possibly
/// escape-decoded, multi-line) normalized view. Each line's bounds are computed once, so per-key
/// carve-outs only look at their own line and detection stays linear in the input.
struct LineCursor<'a> {
    bytes: &'a [u8],
    start: usize,
    end: usize,
    trim_end: usize,
    json_value_start: usize,
}

/// Byte offset just after exact non-sensitive JSON framing `"key": "` at line start.
/// Computed once per logical line so per-key throwable checks never rescan a growing prefix.
fn json_string_value_start(bytes: &[u8], start: usize, end: usize) -> usize {
    let mut p = start;
    while p < end && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    if bytes.get(p) != Some(&b'"') {
        return start;
    }
    let key_start = p + 1;
    let mut key_end = key_start;
    while key_end < end && is_key_char(bytes[key_end]) {
        key_end += 1;
    }
    if key_end == key_start || key_end + 4 > end || &bytes[key_end..key_end + 4] != b"\": \"" {
        return start;
    }
    let Ok(key) = std::str::from_utf8(&bytes[key_start..key_end]) else {
        return start;
    };
    if is_sensitive_key(key) {
        return start;
    }
    key_end + 4
}

impl<'a> LineCursor<'a> {
    fn new(s: &'a str) -> Self {
        let mut cursor = Self { bytes: s.as_bytes(), start: 0, end: 0, trim_end: 0, json_value_start: 0 };
        cursor.load(0);
        cursor
    }

    fn load(&mut self, start: usize) {
        self.start = start;
        self.end = self.bytes[start..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(self.bytes.len(), |p| start + p);
        let mut t = self.end;
        while t > start && self.bytes[t - 1].is_ascii_whitespace() {
            t -= 1;
        }
        self.trim_end = t;
        self.json_value_start = json_string_value_start(self.bytes, start, self.trim_end);
    }

    /// Moves forward to the line containing `i` (never backwards).
    fn seek(&mut self, i: usize) {
        while i > self.end && self.end < self.bytes.len() {
            self.load(self.end + 1);
        }
    }

    /// Text on the current line before `i`.
    fn prefix<'s>(&self, s: &'s str, i: usize) -> &'s str {
        &s[self.start.min(i)..i]
    }

    /// Trimmed rest of the current line from `p`.
    fn rest<'s>(&self, s: &'s str, p: usize) -> &'s str {
        if p >= self.trim_end { "" } else { &s[p..self.trim_end] }
    }
}

/// Strips JSON string framing from one decoded line of a JSON document: a leading `"key": "` and a
/// trailing `"` or `",`. A sensitive key is never stripped, so its value is never carved out.
fn unframe_json_string_line(line: &str) -> &str {
    let mut t = line.trim();
    if let Some(after) = t.strip_prefix('"')
        && let Some(pos) = after.find("\": \"")
        && after[..pos].bytes().all(is_key_char)
        && !is_sensitive_key(&after[..pos])
    {
        t = &after[pos + 4..];
    }
    t.strip_suffix("\",").or_else(|| t.strip_suffix('"')).unwrap_or(t)
}

enum DecodedLineAction {
    Scan,
    Skip(usize),
    UnsafeStackFrame,
}

/// Applies the stream's exact whole-line carve-outs (stack frames, Mojang `Environment[...]`, mod
/// lists) to each line of a decoded multi-line view, such as a log embedded in a JSON string, so
/// re-redacting a bundled `summary.json` keeps what the per-line pass kept.
struct DecodedLineCarveOuts {
    checked_line: Option<usize>,
    in_mod_list: bool,
}

impl DecodedLineCarveOuts {
    fn new() -> Self {
        Self { checked_line: None, in_mod_list: false }
    }

    /// Checks the line around `i` once: exact carve-outs are skipped, and compact malformed stack
    /// frame tails are reported as sensitive opaque values.
    fn check_line(&mut self, s: &str, cursor: &LineCursor<'_>, i: usize) -> DecodedLineAction {
        if cursor.start > i || self.checked_line == Some(cursor.start) {
            return DecodedLineAction::Scan;
        }
        self.checked_line = Some(cursor.start);
        let view = unframe_json_string_line(&s[cursor.start..cursor.end]);
        let opens_list = is_mod_list_header(view);
        let in_list_row = self.in_mod_list && (is_mod_list_border(view) || parse_mod_row(view).recognized());
        self.in_mod_list = opens_list || in_list_row;
        let keep = opens_list || in_list_row || is_java_stack_frame(view) || is_mojang_environment_line(view);
        if !s[cursor.start..i].trim().is_empty() {
            return DecodedLineAction::Scan;
        }
        if keep {
            return DecodedLineAction::Skip(cursor.end);
        }
        if has_unsafe_frame_tail(view) {
            return DecodedLineAction::UnsafeStackFrame;
        }
        DecodedLineAction::Scan
    }
}

fn is_bare_space_line_head(line_prefix: &str) -> bool {
    let prefix = line_prefix.trim();
    if prefix.is_empty() {
        return true;
    }
    if let Some(colon_pos) = prefix.rfind("]:") {
        return prefix[colon_pos + 2..].trim().is_empty();
    }
    false
}

/// `line_prefix` is the text before the key on its line; `line_rest` the trimmed rest of the line
/// after the separating spaces.
fn match_bare_space_secret(line_prefix: &str, key: &str, line_rest: &str) -> bool {
    if !is_bare_space_sensitive_key(key) {
        return false;
    }
    if line_rest.is_empty()
        || match_already_redacted(line_rest).is_some()
        || match_harmless_literal(line_rest).is_some()
    {
        return false;
    }
    if is_closing_punct(line_rest.as_bytes()[0]) && !matches!(line_rest.as_bytes()[0], b'"' | b'\'') {
        return false;
    }
    // Quoted value after a bare key (`password "hunter2"`): fail closed unless harmless/empty.
    if matches!(line_rest.as_bytes()[0], b'"' | b'\'') {
        let q = line_rest.as_bytes()[0];
        if line_rest[1..].find(q as char).is_some_and(|end| end > 0) {
            return true;
        }
    }
    let first_end = line_rest.find(' ').unwrap_or(line_rest.len());
    let first = &line_rest[..first_end];
    let has_more_words = first_end < line_rest.len();
    if BARE_SPACE_NON_SECRET_WORDS.iter().any(|w| first.eq_ignore_ascii_case(w)) {
        return false;
    }
    if !has_more_words && is_bare_space_line_head(line_prefix) {
        // Standalone `<key> <single_value>` config/log line (e.g. `password SENTINEL_SPACESEP_955`).
        return first.bytes().any(|b| b.is_ascii_alphanumeric());
    }
    // Mid-line bare `<key> <val>` (e.g. `.netrc`: `login bob password hunter2`): require secret-shaped token.
    looks_like_secret_token(first)
}

/// Looks for a multiline opener (`{`, `[`, `"""`, `'''`) anywhere in `seg` (the rest of one line
/// after a sensitive key's value starts) and is not closed on the line, so a value like
/// `token: 200 """` or `session: ok ok [` still suppresses the lines that follow. Openers are
/// considered even inside quotes and attached to words: mistaking prose for a multiline value only
/// over-redacts, while missing one leaks. Linear in `seg`.
fn scan_tail_opener(seg: &str, line_indent: usize) -> Option<MultilineState> {
    let bytes = seg.as_bytes();
    let mut j = 0;
    while j < bytes.len() {
        if bytes[j] == b'{' || bytes[j] == b'[' || bytes[j..].starts_with(b"\"\"\"") || bytes[j..].starts_with(b"'''") {
            let (state, consumed) = scan_value_opener(&seg[j..], line_indent);
            if state.is_some() {
                return state;
            }
            j += consumed.max(1);
            continue;
        }
        j += 1;
    }
    None
}

/// Scans `s` linearly for sensitive keys and checks whether any sensitive key opens an unclosed
/// multiline value (dangling `:`/`=`, triple-quoted string, `{`/`[` container, or YAML block scalar).
/// Returns `(found_unescaped_sensitive_key, opened_state)`.
fn scan_multiline_open_in_str(s: &str, skip_escaped_keys: bool, line_indent: usize) -> (bool, MultilineState) {
    let bytes = s.as_bytes();
    let mut found_any = false;
    let mut opened = MultilineState::Normal;
    let mut cursor = LineCursor::new(s);
    // Rest-of-line opener scans already done up to here (each line is scanned at most once).
    let mut tail_scanned_to = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'D'
            && i >= 1
            && bytes[i - 1] == b'-'
            && (i == 1 || !bytes[i - 2].is_ascii_alphanumeric())
            && i + 1 < bytes.len()
            && bytes[i + 1].is_ascii_alphabetic()
        {
            i += 1;
            continue;
        }
        // XML `<password>` at EOL
        if bytes[i] == b'<'
            && let Some((_, next_i, is_dangling)) = match_xml_sensitive_element(s, i)
        {
            found_any = true;
            if is_dangling {
                opened = MultilineState::ExpectingValue;
                break;
            }
            i = next_i;
            continue;
        }
        // CLI `--<sensitive_key>` or `-<sensitive_key>`
        let dash_len = if bytes[i..].starts_with(b"--") {
            2
        } else if bytes[i] == b'-'
            && !(bytes.get(i + 1) == Some(&b'D') && bytes.get(i + 2).is_some_and(u8::is_ascii_alphabetic))
        {
            1
        } else {
            0
        };
        if dash_len > 0
            && (i == 0 || !is_key_char(bytes[i - 1]))
            && !(skip_escaped_keys && is_escaped_opening_quote(bytes, i))
            && i + dash_len < bytes.len()
            && bytes[i + dash_len].is_ascii_alphabetic()
        {
            let mut kend = i + dash_len;
            while kend < bytes.len() && is_key_char(bytes[kend]) {
                kend += 1;
            }
            let key = &s[i + dash_len..kend];
            if is_sensitive_key(key) {
                let mut p = kend;
                if i > 0 && matches!(bytes[i - 1], b'"' | b'\'') && bytes.get(p) == Some(&bytes[i - 1]) {
                    p += 1;
                }
                while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
                    p += 1;
                }
                if matches!(bytes.get(p), Some(b'=' | b':' | b',')) {
                    p += 1;
                }
                while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
                    p += 1;
                }
                found_any = true;
                let rest = &s[p..];
                if rest.is_empty() {
                    opened = MultilineState::ExpectingValue;
                    break;
                }
                let (state_opt, consumed) = scan_value_opener(rest, line_indent);
                if let Some(st) = state_opt {
                    opened = st;
                    break;
                }
                i = (p + consumed).max(kend);
                continue;
            }
            i = kend;
            continue;
        }
        // Standard `<sensitive_key>` + `:` or `=`
        if can_start_kv_key(bytes, i) && !(skip_escaped_keys && is_escaped_opening_quote(bytes, i)) {
            let mut kend = i;
            while kend < bytes.len() && is_key_char(bytes[kend]) {
                kend += 1;
            }
            let key = &s[i..kend];
            let url_code = key.eq_ignore_ascii_case("code")
                && i > 0
                && matches!(bytes[i - 1], b'?' | b'&' | b'#');
            cursor.seek(i);
            let throwable_header = is_plain_throwable_class_name(key) && is_throwable_header_position(s, &cursor, i, kend);
            if (is_sensitive_key(key) && !throwable_header) || url_code {
                let mut p = kend;
                let was_quoted = i > 0 && matches!(bytes[i - 1], b'"' | b'\'') && bytes.get(p) == Some(&bytes[i - 1]);
                if was_quoted {
                    p += 1;
                }
                while p < bytes.len() && (matches!(bytes[p], b' ' | b'\t') || (was_quoted && bytes[p] == b'\n')) {
                    p += 1;
                }
                if matches!(bytes.get(p), Some(b'=' | b':')) {
                    let sep = bytes[p];
                    if url_code && sep != b'=' {
                        i = kend;
                        continue;
                    }
                    p += 1;
                    if sep == b'=' && bytes.get(p) == Some(&b'>') {
                        p += 1;
                    }
                    while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
                        p += 1;
                    }
                    let rest = &s[p..];
                    cursor.seek(p);
                    if sep == b'='
                        && let Some(end) = match_mojang_environment_group(s, &cursor, i, key)
                    {
                        i = end;
                        continue;
                    }
                    let line_prefix = cursor.prefix(s, i);
                    if let Some(skip) = match_already_redacted(rest)
                        .or_else(|| match_harmless_literal(rest))
                        .or_else(|| {
                            (sep == b':')
                                .then(|| match_non_secret_colon_value(line_prefix, key, cursor.rest(s, p)))
                                .flatten()
                        })
                    {
                        i = p + skip;
                        continue;
                    }
                    found_any = true;
                    if rest.is_empty() {
                        opened = MultilineState::ExpectingValue;
                        break;
                    }
                    let (state_opt, consumed) = scan_value_opener(rest, line_indent);
                    if let Some(st) = state_opt {
                        opened = st;
                        break;
                    }
                    if p >= tail_scanned_to {
                        if let Some(st) = scan_tail_opener(&s[p..], line_indent) {
                            opened = st;
                            break;
                        }
                        tail_scanned_to = cursor.end;
                    }
                    i = (p + consumed).max(kend);
                    continue;
                }
                let is_lone_key = !url_code
                    && p == bytes.len()
                    && ((was_quoted && is_valid_lone_quoted_key_prefix(&s[..i - 1]))
                        || (!was_quoted && s[..i].trim().is_empty()));
                if is_lone_key {
                    found_any = true;
                    opened = MultilineState::ExpectingValue;
                    break;
                }
            }
            i = kend;
            continue;
        }
        i += 1;
    }
    (found_any, opened)
}

fn determine_multiline_state(orig: &str, norm: &str) -> MultilineState {
    let indent = leading_indent(orig);
    let (found_in_orig, orig_state) = scan_multiline_open_in_str(orig, true, indent);
    if found_in_orig {
        // Escape decoding and zero-width stripping can reveal that a seemingly non-empty original
        // value is actually dangling. Use the normalized scan as a fail-closed second opinion when
        // the original scan did not open a value itself.
        if matches!(orig_state, MultilineState::Normal) {
            if orig == norm {
                MultilineState::Normal
            } else {
                scan_multiline_open_in_str(norm, false, indent).1
            }
        } else {
            orig_state
        }
    } else {
        scan_multiline_open_in_str(norm, false, indent).1
    }
}

/// Detects any sensitive key or auth scheme (`Bearer`, `Basic`, `XBL3.0`) on the normalized line view.
/// When a match is found, the caller replaces the entire original line with `<label>: <redacted>`
/// and enters `next_state` if a multiline value was opened.
fn detect_sensitive_line(orig: &str, norm_in: &str) -> Option<SensitiveLineMatch> {
    let norm_cow = fold_cyrillic_homoglyphs(norm_in);
    let norm = norm_cow.as_ref();
    let bytes = norm.as_bytes();
    let mut cursor = LineCursor::new(norm);
    let mut carve = DecodedLineCarveOuts::new();
    let mut i = 0;
    while i < bytes.len() {
        cursor.seek(i);
        match carve.check_line(norm, &cursor, i) {
            DecodedLineAction::Skip(end) => {
                i = end + 1;
                continue;
            }
            DecodedLineAction::UnsafeStackFrame => {
                return Some(SensitiveLineMatch { label: "stack_frame".to_string(), next_state: MultilineState::Normal });
            }
            DecodedLineAction::Scan => {}
        }
        // Microsoft OAuth tokens are one keyless token even though their dotted payload can
        // contain words such as `secret` or `refreshToken`; do not reinterpret those bytes as keys.
        if bytes[i] == b'M'
            && (i == 0 || is_token_boundary(Some(bytes[i - 1])) || is_json_escape_left_boundary(bytes, i))
            && let Some(end) = microsoft_oauth_token_end(bytes, i)
        {
            i = end;
            continue;
        }
        // 0. XML `<sensitive_key>value</sensitive_key>`
        if bytes[i] == b'<'
            && let Some((label, _next_i, is_dangling)) = match_xml_sensitive_element(norm, i)
        {
            let next_state = if is_dangling {
                MultilineState::ExpectingValue
            } else {
                determine_multiline_state(orig, norm)
            };
            return Some(SensitiveLineMatch { label, next_state });
        }

        // 1. Auth schemes: `XBL3.0`, `Bearer`, `Basic`
        if i == 0 || !is_ident_char(bytes[i - 1]) {
            if bytes[i..].len() >= 6 && bytes[i..i + 6].eq_ignore_ascii_case(b"xbl3.0") {
                let mut p = i + 6;
                let has_sep = matches!(bytes.get(p), Some(b' ' | b'\n' | b':' | b'='));
                if has_sep {
                    if matches!(bytes.get(p), Some(b':' | b'=')) {
                        p += 1;
                    }
                    while p < bytes.len() && bytes[p] == b' ' {
                        p += 1;
                    }
                    if let Some(skip) = match_already_redacted(&norm[p..]) {
                        i = p + skip;
                        continue;
                    }
                    while p < bytes.len() && matches!(bytes[p], b' ' | b'\n' | b':' | b'=') {
                        p += 1;
                    }
                    if p < bytes.len() && !is_closing_punct(bytes[p]) {
                        return Some(SensitiveLineMatch {
                            label: "XBL3.0".to_string(),
                            next_state: determine_multiline_state(orig, norm),
                        });
                    }
                }
            }
            if bytes[i..].len() >= 6 && bytes[i..i + 6].eq_ignore_ascii_case(b"bearer") {
                let mut p = i + 6;
                let has_sep = matches!(bytes.get(p), Some(b' ' | b'\n' | b':' | b'='));
                if has_sep {
                    let had_kv = matches!(bytes.get(p), Some(b':' | b'='));
                    if had_kv {
                        p += 1;
                    }
                    while p < bytes.len() && bytes[p] == b' ' {
                        p += 1;
                    }
                    if let Some(skip) = match_already_redacted(&norm[p..]) {
                        i = p + skip;
                        continue;
                    }
                    if let Some(skip) = match_harmless_literal(&norm[p..]) {
                        i = p + skip;
                        continue;
                    }
                    while p < bytes.len() && matches!(bytes[p], b' ' | b'\n' | b':' | b'=') {
                        p += 1;
                    }
                    if p < bytes.len() && !is_closing_punct(bytes[p]) {
                        return Some(SensitiveLineMatch {
                            label: "Bearer".to_string(),
                            next_state: determine_multiline_state(orig, norm),
                        });
                    }
                }
            }
            if bytes[i..].len() >= 5 && bytes[i..i + 5].eq_ignore_ascii_case(b"basic") {
                let mut p = i + 5;
                if matches!(bytes.get(p), Some(b':' | b'=')) {
                    p += 1;
                    while p < bytes.len() && bytes[p] == b' ' {
                        p += 1;
                    }
                    if let Some(skip) = match_already_redacted(&norm[p..]) {
                        i = p + skip;
                        continue;
                    }
                    if let Some(skip) = match_harmless_literal(&norm[p..]) {
                        i = p + skip;
                        continue;
                    }
                    while p < bytes.len() && matches!(bytes[p], b' ' | b'\n') {
                        p += 1;
                    }
                    if p < bytes.len() && !is_closing_punct(bytes[p]) {
                        return Some(SensitiveLineMatch {
                            label: "Basic".to_string(),
                            next_state: determine_multiline_state(orig, norm),
                        });
                    }
                } else if matches!(bytes.get(p), Some(b' ' | b'\n')) {
                    while p < bytes.len() && matches!(bytes[p], b' ' | b'\n') {
                        p += 1;
                    }
                    if let Some(skip) = match_already_redacted(&norm[p..]) {
                        i = p + skip;
                        continue;
                    }
                    if looks_like_basic_credential(&norm[p..]) {
                        return Some(SensitiveLineMatch {
                            label: "Basic".to_string(),
                            next_state: determine_multiline_state(orig, norm),
                        });
                    }
                }
            }
        }

        // 2. CLI `--<sensitive_key>` and `-<sensitive_key>` flags (`--accessToken TOKEN`, `["-password", "X"]`, `--password=...`)
        let dash_len = if bytes[i..].starts_with(b"--") {
            2
        } else if bytes[i] == b'-'
            && !(bytes.get(i + 1) == Some(&b'D') && bytes.get(i + 2).is_some_and(u8::is_ascii_alphabetic))
        {
            1
        } else {
            0
        };
        if dash_len > 0
            && (i == 0 || !is_key_char(bytes[i - 1]))
            && i + dash_len < bytes.len()
            && bytes[i + dash_len].is_ascii_alphabetic()
        {
            let mut kend = i + dash_len;
            while kend < bytes.len() && is_key_char(bytes[kend]) {
                kend += 1;
            }
            let key = &norm[i + dash_len..kend];
            if is_sensitive_key(key) {
                let mut p = kend;
                let was_quoted = i > 0 && matches!(bytes[i - 1], b'"' | b'\'') && bytes.get(p) == Some(&bytes[i - 1]);
                if was_quoted {
                    p += 1;
                }
                let before_sep = p;
                while p < bytes.len() && matches!(bytes[p], b' ' | b'\n') {
                    p += 1;
                }
                let had_delim = matches!(bytes.get(p), Some(b'=' | b':' | b','));
                if had_delim {
                    p += 1;
                    while p < bytes.len() && matches!(bytes[p], b' ' | b'\n') {
                        p += 1;
                    }
                }
                let rest = &norm[p..];
                if let Some(skip) = match_already_redacted(rest).or_else(|| match_harmless_literal(rest)) {
                    i = p + skip;
                    continue;
                }
                let is_next_flag = rest.starts_with("--");
                let starts_closing = rest.as_bytes().first().is_some_and(|b| matches!(b, b']' | b'}' | b')' | b';'));
                let has_value = !rest.is_empty() && !is_next_flag && !starts_closing && (had_delim || p > before_sep);
                let is_dangling = rest.is_empty() && (had_delim || was_quoted || p == norm.len());
                if has_value || is_dangling {
                    return Some(SensitiveLineMatch {
                        label: sensitive_key_label(key),
                        next_state: determine_multiline_state(orig, norm),
                    });
                }
            }
            i = kend;
            continue;
        }

        // 3. JVM `-D<prop>=...` prefix
        if bytes[i] == b'D'
            && i >= 1
            && bytes[i - 1] == b'-'
            && (i == 1 || !bytes[i - 2].is_ascii_alphanumeric())
            && i + 1 < bytes.len()
            && bytes[i + 1].is_ascii_alphabetic()
        {
            i += 1;
            continue;
        }

        // 4. Sensitive key followed by `:` / `=` / `=>`, bare space-separated value, or valid lone key
        if can_start_kv_key(bytes, i) {
            let mut kend = i;
            while kend < bytes.len() && is_key_char(bytes[kend]) {
                kend += 1;
            }
            let key = &norm[i..kend];
            let url_code = key.eq_ignore_ascii_case("code")
                && i > 0
                && matches!(bytes[i - 1], b'?' | b'&' | b'#');
            let throwable_header = is_plain_throwable_class_name(key) && is_throwable_header_position(norm, &cursor, i, kend);
            if (is_sensitive_key(key) && !throwable_header) || url_code {
                let mut p = kend;
                let was_quoted = i > 0 && matches!(bytes[i - 1], b'"' | b'\'') && bytes.get(p) == Some(&bytes[i - 1]);
                if was_quoted {
                    p += 1;
                }
                let after_key = p;
                while p < bytes.len() && (bytes[p] == b' ' || (was_quoted && bytes[p] == b'\n')) {
                    p += 1;
                }
                if matches!(bytes.get(p), Some(b'=' | b':')) {
                    let sep = bytes[p];
                    if url_code && sep != b'=' {
                        i = kend;
                        continue;
                    }
                    p += 1;
                    if sep == b'=' && bytes.get(p) == Some(&b'>') {
                        p += 1;
                    }
                    while p < bytes.len() && bytes[p] == b' ' {
                        p += 1;
                    }
                    let rest = &norm[p..];
                    cursor.seek(p);
                    if sep == b'='
                        && let Some(end) = match_mojang_environment_group(norm, &cursor, i, key)
                    {
                        i = end;
                        continue;
                    }
                    let line_prefix = cursor.prefix(norm, i);
                    if let Some(skip) = match_already_redacted(rest)
                        .or_else(|| match_harmless_literal(rest))
                        .or_else(|| {
                            (sep == b':')
                                .then(|| match_non_secret_colon_value(line_prefix, key, cursor.rest(norm, p)))
                                .flatten()
                        })
                    {
                        i = p + skip;
                        continue;
                    }
                    return Some(SensitiveLineMatch {
                        label: sensitive_key_label(key),
                        next_state: determine_multiline_state(orig, norm),
                    });
                }
                if !url_code && !was_quoted && p > after_key && p < bytes.len() {
                    cursor.seek(p);
                    if match_bare_space_secret(cursor.prefix(norm, i), key, cursor.rest(norm, p)) {
                        return Some(SensitiveLineMatch {
                            label: sensitive_key_label(key),
                            next_state: determine_multiline_state(orig, norm),
                        });
                    }
                }
                let is_lone_key = !url_code
                    && p == bytes.len()
                    && ((was_quoted && is_valid_lone_quoted_key_prefix(&norm[..i - 1]))
                        || (!was_quoted && norm[..i].trim().is_empty()));
                if is_lone_key {
                    return Some(SensitiveLineMatch {
                        label: sensitive_key_label(key),
                        next_state: MultilineState::ExpectingValue,
                    });
                }
            }
            i = kend;
            continue;
        }

        i += 1;
    }
    None
}

fn is_b64url(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

fn replace_spans<'a>(input: &'a str, spans: &[(usize, usize)], replacement: &str) -> Cow<'a, str> {
    if spans.is_empty() {
        return Cow::Borrowed(input);
    }
    let mut out = String::with_capacity(input.len());
    let mut copied = 0;
    for &(start, end) in spans {
        if start < copied {
            continue;
        }
        out.push_str(&input[copied..start]);
        out.push_str(replacement);
        copied = end;
    }
    out.push_str(&input[copied..]);
    Cow::Owned(out)
}

/// JWT/JWE compact serializations. The header of real compact tokens practically always decodes
/// to a JSON object and therefore starts with `eyJ`; consume either the complete 3-part JWT or
/// the complete 5-part JWE, never just a prefix.
fn redact_jwts(input: &str) -> Cow<'_, str> {
    if !input.contains("eyJ") {
        return Cow::Borrowed(input);
    }
    let bytes = input.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i + 3 <= bytes.len() {
        if bytes[i..].starts_with(b"eyJ") && (i == 0 || !is_b64url(bytes[i - 1]) || is_json_escape_left_boundary(bytes, i)) {
            let mut p = i;
            let mut segments = 0usize;
            let mut first_len = 0usize;
            while segments < 6 {
                let start = p;
                while p < bytes.len() && is_b64url(bytes[p]) {
                    p += 1;
                }
                if segments == 0 {
                    first_len = p - start;
                    if first_len < 8 {
                        break;
                    }
                }
                segments += 1;
                if p < bytes.len() && bytes[p] == b'.' && segments < 6 {
                    p += 1;
                    continue;
                }
                break;
            }
            let complete = matches!(segments, 3 | 5)
                && first_len >= 8
                && p - i >= 24
                && (p == bytes.len() || (!is_b64url(bytes[p]) && bytes[p] != b'.'));
            if complete {
                spans.push((i, p));
                i = p;
                continue;
            }
        }
        i += 1;
    }
    replace_spans(input, &spans, "<redacted-token>")
}

/// Microsoft account tickets are compact `EwA…` values (XBL/XSTS ticket material), distinct from
/// OAuth refresh tokens and JWTs.
fn redact_microsoft_tickets(input: &str) -> Cow<'_, str> {
    if !input.contains("EwA") {
        return Cow::Borrowed(input);
    }
    let bytes = input.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i + 20 <= bytes.len() {
        let left = i == 0 || is_token_boundary(Some(bytes[i - 1])) || is_json_escape_left_boundary(bytes, i);
        if left && bytes[i..].starts_with(b"EwA") {
            let mut end = i + 3;
            while end < bytes.len() && is_compact_token_char(bytes[end]) {
                end += 1;
            }
            if end - i >= 20 {
                spans.push((i, end));
                i = end;
                continue;
            }
        }
        i += 1;
    }
    replace_spans(input, &spans, "<redacted-token>")
}

/// Compact keyless credential tokens: hexadecimal runs of at least 32 characters and base64/
/// base64url runs of at least 40 characters with mixed case and digits. Runs are replaced exactly
/// where they occur; ordinary identifiers, jar names, JVM descriptors and dotted code paths do not
/// satisfy either shape. `protected` is a structurally validated byte range (a frame-tail version)
/// whose contents are metadata rather than free-text keyless material.
fn redact_compact_tokens_inner(input: &str, protected: Option<(usize, usize)>) -> Cow<'_, str> {
    let bytes = input.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if !is_compact_token_char(bytes[i]) {
            i += 1;
            continue;
        }
        let start = i;
        let end = scan_compact_token_end(bytes, start);
        let in_protected = protected.is_some_and(|(s, e)| start < e && end > s);
        if end > start && !in_protected && is_compact_secret_run(&input[start..end]) {
            spans.push((start, end));
        }
        i = end;
    }
    replace_spans(input, &spans, "<redacted-token>")
}

fn redact_compact_tokens(input: &str) -> Cow<'_, str> {
    redact_compact_tokens_inner(input, None)
}

fn ascii_ci_at(bytes: &[u8], i: usize, lit: &[u8]) -> bool {
    bytes.len() >= i + lit.len() && bytes[i..i + lit.len()].eq_ignore_ascii_case(lit)
}

fn auth_value_has_secret_texture(token: &str) -> bool {
    token.len() >= 8
        && (token.bytes().any(|b| b.is_ascii_digit())
            || (token.bytes().any(|b| b.is_ascii_uppercase()) && token.bytes().any(|b| b.is_ascii_lowercase()))
            || token.bytes().any(|b| matches!(b, b'_' | b'-' | b'+' | b'/' | b'=' | b'.')))
}

/// Bearer and Basic authorization values, redacted at the value rather than the diagnostic line.
fn redact_auth_scheme_values(input: &str) -> Cow<'_, str> {
    if !contains_ascii_case_insensitive(input.as_bytes(), b"bearer") && !contains_ascii_case_insensitive(input.as_bytes(), b"basic") {
        return Cow::Borrowed(input);
    }
    let bytes = input.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let scheme_len = if ascii_ci_at(bytes, i, b"bearer") {
            6
        } else if ascii_ci_at(bytes, i, b"basic") {
            5
        } else {
            0
        };
        if scheme_len > 0 && (i == 0 || !is_ident_char(bytes[i - 1])) {
            let mut p = i + scheme_len;
            let mut had_kv = false;
            if matches!(bytes.get(p), Some(b':' | b'=')) {
                had_kv = true;
                p += 1;
            }
            let after_scheme = p;
            while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
                p += 1;
            }
            if (had_kv || p > after_scheme) && p < bytes.len() {
                let start = p;
                while p < bytes.len() && is_secret_char(bytes[p]) {
                    p += 1;
                }
                let mut end = p;
                while end > start && bytes[end - 1] == b'.' {
                    end -= 1;
                }
                if auth_value_has_secret_texture(&input[start..end]) {
                    spans.push((start, end));
                    i = p;
                    continue;
                }
            }
        }
        i += 1;
    }
    replace_spans(input, &spans, "<redacted-token>")
}

/// Redact sensitive URL query values in place (`?token=…`, `&code=…`, `#access_token=…`).
fn redact_query_secrets(input: &str) -> Cow<'_, str> {
    if !input.contains('=') || !(input.contains('?') || input.contains('&') || input.contains('#')) {
        return Cow::Borrowed(input);
    }
    let bytes = input.as_bytes();
    let mut spans = Vec::new();
    let mut i = 1;
    while i < bytes.len() {
        if matches!(bytes[i - 1], b'?' | b'&' | b'#') && bytes[i].is_ascii_alphabetic() {
            let mut end = i;
            while end < bytes.len() && is_key_char(bytes[end]) {
                end += 1;
            }
            let key = &input[i..end];
            let mut p = end;
            while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
                p += 1;
            }
            if bytes.get(p) == Some(&b'=') {
                p += 1;
                while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
                    p += 1;
                }
                let value_end = bytes[p..]
                    .iter()
                    .position(|b| matches!(b, b'&' | b'#' | b' ' | b'\t' | b'\n' | b'"' | b'\'' | b')' | b']' | b'}' | b','))
                    .map_or(bytes.len(), |rel| p + rel);
                if p < value_end
                    && (is_sensitive_key(key) || key.eq_ignore_ascii_case("code"))
                    && match_already_redacted(&input[p..value_end]).is_none()
                    && match_harmless_literal(&input[p..value_end]).is_none()
                {
                    spans.push((p, value_end));
                }
                i = value_end.max(end + 1);
                continue;
            }
            i = end.max(i + 1);
            continue;
        }
        i += 1;
    }
    replace_spans(input, &spans, "<redacted-token>")
}

fn is_secret_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'+' | b'/' | b'=')
}

/// End of a Microsoft OAuth token at `i`: `M.C<digits>_<region>.<secret>` (or legacy `M.R…`).
/// The explicit dotted shape keeps ordinary text containing `M.C` from qualifying while covering
/// the refresh-token form Microsoft prints into authentication logs.
fn microsoft_oauth_token_end(bytes: &[u8], i: usize) -> Option<usize> {
    if bytes.len() < i + 20 || bytes[i] != b'M' || bytes[i + 1] != b'.' || !matches!(bytes[i + 2], b'C' | b'R') {
        return None;
    }
    let mut p = i + 3;
    let digits_start = p;
    while p < bytes.len() && bytes[p].is_ascii_digit() {
        p += 1;
    }
    if p == digits_start || bytes.get(p) != Some(&b'_') {
        return None;
    }
    p += 1;
    let region_start = p;
    while p < bytes.len() && bytes[p].is_ascii_alphanumeric() {
        p += 1;
    }
    if p == region_start || p - region_start > 12 || bytes.get(p) != Some(&b'.') {
        return None;
    }
    p += 1;
    let value_start = p;
    while p < bytes.len() && is_secret_char(bytes[p]) {
        p += 1;
    }
    let mut end = p;
    while end > value_start && bytes[end - 1] == b'.' {
        end -= 1;
    }
    (end - value_start >= 8 && end - i >= 20).then_some(end)
}

fn redact_prefixed_secrets(input: &str) -> Cow<'_, str> {
    let bytes = input.as_bytes();
    let has_any = SECRET_PREFIXES.iter().any(|p| input.contains(p)) || input.contains("M.C") || input.contains("M.R");
    if !has_any {
        return Cow::Borrowed(input);
    }
    let mut out: Option<String> = None;
    let mut copied = 0;
    let mut i = 0;
    while i < bytes.len() {
        let prev = i.checked_sub(1).map(|p| bytes[p]);
        if is_token_boundary(prev) || is_json_escape_left_boundary(bytes, i) {
            let mut matched = false;
            for prefix in SECRET_PREFIXES {
                if bytes[i..].starts_with(prefix.as_bytes()) {
                    let mut end = i + prefix.len();
                    while end < bytes.len() && is_secret_char(bytes[end]) {
                        end += 1;
                    }
                    if end - (i + prefix.len()) >= 12 {
                        let buf = out.get_or_insert_with(|| String::with_capacity(input.len()));
                        buf.push_str(&input[copied..i]);
                        buf.push_str("<redacted-secret>");
                        i = end;
                        copied = i;
                        matched = true;
                        break;
                    }
                }
            }
            if matched {
                continue;
            }
            // Microsoft OAuth refresh tokens: `M.C<digits>_<region>.<secret>` or legacy `M.R…`.
            if let Some(end) = microsoft_oauth_token_end(bytes, i) {
                let buf = out.get_or_insert_with(|| String::with_capacity(input.len()));
                buf.push_str(&input[copied..i]);
                buf.push_str("<redacted-secret>");
                i = end;
                copied = i;
                continue;
            }
        }
        i += 1;
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&input[copied..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(input),
    }
}

fn is_key_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
}

fn can_start_kv_key(bytes: &[u8], i: usize) -> bool {
    if !bytes[i].is_ascii_alphabetic() {
        return false;
    }
    if i == 0 {
        return true;
    }
    let prev = bytes[i - 1];
    if !is_key_char(prev) {
        return true;
    }
    // Allow JVM `-D<prop>=...` properties (e.g. `-Dhttp.proxyPassword=...`, `-Dpassword=...`).
    if prev == b'D' && i >= 2 && bytes[i - 2] == b'-' && (i == 2 || !bytes[i - 3].is_ascii_alphanumeric()) {
        return true;
    }
    // Allow CLI flags like `--password=...` where `-` is preceded by a non-alphanumeric boundary.
    if prev == b'-' && (i == 1 || !bytes[i - 2].is_ascii_alphanumeric()) {
        return true;
    }
    false
}

fn is_email_local(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-')
}

fn is_email_domain(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')
}

fn redact_emails(input: &str) -> Cow<'_, str> {
    if !input.contains('@') {
        return Cow::Borrowed(input);
    }
    let bytes = input.as_bytes();
    let mut out: Option<String> = None;
    let mut copied = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'@' && i > copied {
            let mut lstart = i;
            while lstart > copied && is_email_local(bytes[lstart - 1]) {
                if is_json_escape_left_boundary(bytes, lstart) {
                    break;
                }
                lstart -= 1;
            }
            let local = &input[lstart..i];
            let mut dend = i + 1;
            while dend < bytes.len() && is_email_domain(bytes[dend]) {
                dend += 1;
            }
            while dend > i + 1 && bytes[dend - 1] == b'.' {
                dend -= 1;
            }
            let domain = &input[i + 1..dend];
            let valid_local = !local.is_empty() && !local.starts_with('.') && !local.ends_with('.');
            let valid_domain = domain.contains('.')
                && !domain.starts_with('.')
                && !domain.starts_with('-')
                && !domain.contains("..")
                && domain
                    .rsplit('.')
                    .next()
                    .is_some_and(|tld| (2..=24).contains(&tld.len()) && tld.bytes().all(|b| b.is_ascii_alphabetic()));
            if valid_local && valid_domain {
                let buf = out.get_or_insert_with(|| String::with_capacity(input.len()));
                buf.push_str(&input[copied..lstart]);
                buf.push_str("<redacted-email>");
                i = dend;
                copied = i;
                continue;
            }
        }
        i += 1;
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&input[copied..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(input),
    }
}

fn parse_redactable_ipv6(candidate: &str) -> bool {
    let colons = candidate.bytes().filter(|&b| b == b':').count();
    if colons < 2 {
        return false;
    }
    let groups = candidate.split(':').filter(|g| !g.is_empty()).count();
    if groups > 8 {
        return false;
    }
    let Ok(addr) = candidate.parse::<std::net::Ipv6Addr>() else {
        return false;
    };
    !addr.is_loopback() && !addr.is_unspecified()
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn redact_ipv6(input: &str) -> Cow<'_, str> {
    let bytes = input.as_bytes();
    // Fast exit: every IPv6 literal contains at least two colons.
    let mut colon_count = 0usize;
    for &b in bytes {
        if b == b':' {
            colon_count += 1;
            if colon_count == 2 {
                break;
            }
        }
    }
    if colon_count < 2 {
        return Cow::Borrowed(input);
    }

    let mut out: Option<String> = None;
    let mut copied = 0;
    let mut i = 0;
    while i < bytes.len() {
        // Bracketed IPv6 literal: `[2001:db8::1]`, `[2001:db8::1]:25565`, `[fe80::1%eth0]`
        if bytes[i] == b'[' {
            let mut j = i + 1;
            while j < bytes.len() && (bytes[j].is_ascii_hexdigit() || matches!(bytes[j], b':' | b'.')) {
                j += 1;
            }
            let addr_end = j;
            if j < bytes.len() && bytes[j] == b'%' {
                j += 1;
                while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'_' | b'-' | b'.')) {
                    j += 1;
                }
            }
            if j < bytes.len() && bytes[j] == b']' && parse_redactable_ipv6(&input[i + 1..addr_end]) {
                let mut end = j + 1;
                if end < bytes.len() && bytes[end] == b':' {
                    let pstart = end + 1;
                    let mut pend = pstart;
                    while pend < bytes.len() && bytes[pend].is_ascii_digit() {
                        pend += 1;
                    }
                    if parse_valid_port(&input[pstart..pend]) {
                        end = pend;
                    }
                }
                let buf = out.get_or_insert_with(|| String::with_capacity(input.len()));
                buf.push_str(&input[copied..i]);
                buf.push_str("[<redacted-ip>]");
                i = end;
                copied = i;
                continue;
            }
            i += 1;
            continue;
        }

        // Unbracketed IPv6: find maximal runs of `[0-9A-Fa-f:.%]` and never retry partway through a run.
        let starts_double_colon = bytes[i..].starts_with(b"::");
        let starts_hex = bytes[i].is_ascii_hexdigit();
        if starts_hex || starts_double_colon {
            // If we're mid-word inside a non-hex identifier (e.g. `node:2001:db8::1` or `sha1:da:39:...`),
            // skip the trailing hex chars of that identifier without consuming a following single `:`.
            if starts_hex && i > 0 && is_ident_char(bytes[i - 1]) && !is_json_escape_left_boundary(bytes, i) {
                while i < bytes.len() && bytes[i].is_ascii_hexdigit() {
                    i += 1;
                }
                continue;
            }

            let left_ok = i == 0
                || is_json_escape_left_boundary(bytes, i)
                || (!(is_ident_char(bytes[i - 1]) || matches!(bytes[i - 1], b'-' | b'.'))
                    && !(i >= 2 && bytes[i - 2] == b':' && bytes[i - 1] == b':'));

            let mut j = i;
            while j < bytes.len() && (bytes[j].is_ascii_hexdigit() || matches!(bytes[j], b':' | b'.')) {
                j += 1;
            }
            let addr_raw_end = j;
            let mut has_zone = false;
            let mut zone_end = addr_raw_end;
            let mut raw_end = addr_raw_end;
            if j < bytes.len() && bytes[j] == b'%' {
                let zstart = j + 1;
                let mut zend = zstart;
                while zend < bytes.len() && (bytes[zend].is_ascii_alphanumeric() || matches!(bytes[zend], b'_' | b'-' | b'.')) {
                    zend += 1;
                }
                raw_end = zend;
                let mut ztrim = zend;
                while ztrim > zstart && bytes[ztrim - 1] == b'.' {
                    ztrim -= 1;
                }
                if ztrim > zstart {
                    has_zone = true;
                    zone_end = ztrim;
                }
            }

            // Trim trailing sentence punctuation (`.` or single `:`, preserving `::`) when there is no `%zone`.
            let mut addr_end = addr_raw_end;
            if !has_zone {
                while addr_end > i {
                    let last = bytes[addr_end - 1];
                    if last == b'.' || (last == b':' && (addr_end < i + 2 || bytes[addr_end - 2] != b':')) {
                        addr_end -= 1;
                    } else {
                        break;
                    }
                }
            }

            let candidate_end = if has_zone { zone_end } else { addr_end };
            let right_ok = if candidate_end == bytes.len() {
                true
            } else if candidate_end < raw_end {
                let next = bytes[candidate_end];
                if next == b'.' {
                    candidate_end + 1 == bytes.len() || !bytes[candidate_end + 1].is_ascii_alphanumeric()
                } else if next == b':' {
                    candidate_end + 1 == bytes.len()
                        || (bytes[candidate_end + 1] != b':' && !bytes[candidate_end + 1].is_ascii_alphanumeric())
                } else {
                    false
                }
            } else {
                let next = bytes[candidate_end];
                !(is_ident_char(next) || matches!(next, b'-' | b'.' | b':' | b'('))
            };

            if left_ok && right_ok && addr_end > i + 2 && parse_redactable_ipv6(&input[i..addr_end]) {
                let buf = out.get_or_insert_with(|| String::with_capacity(input.len()));
                buf.push_str(&input[copied..i]);
                buf.push_str("<redacted-ip>");
                i = candidate_end;
                copied = i;
                continue;
            }

            // Advance past the entire maximal run so we never retry partway through a colon-delimited hash.
            i = raw_end.max(i + 1);
            continue;
        }
        i += 1;
    }

    match out {
        Some(mut buf) => {
            buf.push_str(&input[copied..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(input),
    }
}

fn looks_like_version_prefix(before: &str) -> bool {
    let trimmed = before.trim_end();
    if trimmed.ends_with("version")
        || trimmed.ends_with("Version")
        || trimmed.ends_with("ver")
        || trimmed.ends_with("Windows")
        || trimmed.ends_with("build")
        || trimmed.ends_with("Build")
        || trimmed.ends_with("Minecraft")
        || trimmed.ends_with("Java")
    {
        return true;
    }
    if let Some(last) = before.as_bytes().last().copied()
        && matches!(last, b'v' | b'V' | b'-' | b'_' | b'.')
    {
        return true;
    }
    false
}

fn redact_ipv4(input: &str) -> Cow<'_, str> {
    if !input.contains('.') {
        return Cow::Borrowed(input);
    }
    let bytes = input.as_bytes();
    let mut out: Option<String> = None;
    let mut copied = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit()
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric() || is_json_escape_left_boundary(bytes, i))
        {
            let mut p = i;
            let mut octets = [0u16; 4];
            let mut ok = true;
            for (idx, slot) in octets.iter_mut().enumerate() {
                let start = p;
                while p < bytes.len() && bytes[p].is_ascii_digit() && p - start < 4 {
                    p += 1;
                }
                let digits = &input[start..p];
                if digits.is_empty() || digits.len() > 3 || (digits.len() > 1 && digits.starts_with('0')) {
                    ok = false;
                    break;
                }
                let val: u16 = digits.parse().unwrap_or(999);
                if val > 255 {
                    ok = false;
                    break;
                }
                *slot = val;
                if idx < 3 {
                    if p >= bytes.len() || bytes[p] != b'.' {
                        ok = false;
                        break;
                    }
                    p += 1;
                }
            }
            if ok && (p == bytes.len() || !(bytes[p].is_ascii_alphanumeric() || bytes[p] == b'.')) {
                let mut end = p;
                let mut has_port = false;
                if end < bytes.len() && bytes[end] == b':' {
                    let ps = end + 1;
                    let mut pe = ps;
                    while pe < bytes.len() && bytes[pe].is_ascii_digit() {
                        pe += 1;
                    }
                    if parse_valid_port(&input[ps..pe]) {
                        end = pe;
                        has_port = true;
                    }
                }
                let is_loopback_or_zero = octets == [127, 0, 0, 1] || octets == [0, 0, 0, 0];
                let version_ctx = !has_port && looks_like_version_prefix(&input[..i]);
                if !is_loopback_or_zero && !version_ctx {
                    let buf = out.get_or_insert_with(|| String::with_capacity(input.len()));
                    buf.push_str(&input[copied..i]);
                    buf.push_str("<redacted-ip>");
                    i = end;
                    copied = i;
                    continue;
                }
            }
        }
        i += 1;
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&input[copied..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(input),
    }
}

fn url_scheme_end_at(bytes: &[u8], i: usize) -> Option<usize> {
    if !bytes.get(i)?.is_ascii_alphabetic() {
        return None;
    }
    let mut end = i + 1;
    while end < bytes.len()
        && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'+' | b'-' | b'.'))
        && end - i <= 16
    {
        end += 1;
    }
    (end - i >= 2 && bytes[end..].starts_with(b"://")).then_some(end + 3)
}

/// Returns the `(userinfo_start, after_at)` span when a URL at `i` carries `user:pass@` credentials.
fn url_credentials_span_at(bytes: &[u8], i: usize) -> Option<(usize, usize)> {
    let authority = url_scheme_end_at(bytes, i)?;
    let mut end = authority;
    let mut at = None;
    while end < bytes.len() {
        let b = bytes[end];
        if b == b'@' {
            at = Some(end);
            break;
        }
        if b.is_ascii_whitespace()
            || b.is_ascii_control()
            || matches!(b, b'/' | b'?' | b'#' | b'<' | b'>' | b'"' | b'\'' | b'(' | b')' | b'[' | b']' | b'{' | b'}' | b';' | b'|' | b'\\')
        {
            return None;
        }
        end += 1;
    }
    let at = at?;
    let userinfo = &bytes[authority..at];
    (!userinfo.is_empty() && userinfo.len() <= 256 && userinfo.contains(&b':')).then_some((authority, at + 1))
}

/// Redacts `scheme://user:pass@host` credentials while preserving the URL shape around them.
fn redact_url_credentials(input: &str) -> Cow<'_, str> {
    if !input.contains("://") {
        return Cow::Borrowed(input);
    }
    let bytes = input.as_bytes();
    let mut out: Option<String> = None;
    let mut copied = 0;
    let mut i = 0;
    while i + 5 < bytes.len() {
        let boundary = i == 0 || !matches!(bytes[i - 1], b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'+' | b'-' | b'.');
        if boundary
            && bytes[i].is_ascii_alphabetic()
            && let Some((start, end)) = url_credentials_span_at(bytes, i)
        {
            let buf = out.get_or_insert_with(|| String::with_capacity(input.len()));
            buf.push_str(&input[copied..start]);
            buf.push_str("<redacted-url-credentials>@");
            i = end;
            copied = end;
            continue;
        }
        i += 1;
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&input[copied..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(input),
    }
}

/// Keyless secret forms that can be replaced exactly when present in their original bytes.
fn scrub_keyless_token_material_impl(input: &str, protect_frame_version: bool) -> Cow<'_, str> {
    let text = redact_url_credentials(input);
    let text = apply_cow(text, redact_query_secrets);
    let text = apply_cow(text, redact_jwts);
    let text = apply_cow(text, redact_microsoft_tickets);
    let text = apply_cow(text, redact_prefixed_secrets);
    let text = apply_cow(text, redact_auth_scheme_values);
    let text = if protect_frame_version {
        apply_cow(text, |s| redact_compact_tokens_inner(s, frame_tail_version_span(s)))
    } else {
        apply_cow(text, redact_compact_tokens)
    };
    apply_cow(text, redact_emails)
}

fn scrub_keyless_token_material(input: &str) -> Cow<'_, str> {
    scrub_keyless_token_material_impl(input, false)
}

fn scrub_keyless_token_material_in_stack_frame(input: &str) -> Cow<'_, str> {
    scrub_keyless_token_material_impl(input, true)
}

fn scrub_keyless_tokens(input: &str) -> Cow<'_, str> {
    let text = scrub_keyless_token_material(input);
    let text = apply_cow(text, redact_ipv6);
    apply_cow(text, redact_ipv4)
}

fn keyless_scrub_hit(input: &str) -> bool {
    matches!(scrub_keyless_tokens(input), Cow::Owned(_))
}

/// Sensitive query keys in a URL (`?token=`, `&code=`, `#access_token=`). This is deliberately
/// narrower than general key detection: it is used to classify keyless text such as exception
/// messages, where ordinary `key=value` prose is not itself a secret.
fn contains_query_secret(input: &str) -> bool {
    let bytes = input.as_bytes();
    let mut i = 1;
    while i < bytes.len() {
        if matches!(bytes[i - 1], b'?' | b'&' | b'#') && bytes[i].is_ascii_alphabetic() {
            let mut end = i;
            while end < bytes.len() && is_key_char(bytes[end]) {
                end += 1;
            }
            let key = &input[i..end];
            let mut p = end;
            while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
                p += 1;
            }
            if bytes.get(p) == Some(&b'=') {
                p += 1;
                while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
                    p += 1;
                }
                let value_end = bytes[p..]
                    .iter()
                    .position(|b| matches!(b, b'&' | b'#' | b' ' | b'\t' | b'\n' | b'"' | b'\'' | b')' | b']' | b'}' | b','))
                    .map_or(bytes.len(), |rel| p + rel);
                if p < value_end
                    && (is_sensitive_key(key) || key.eq_ignore_ascii_case("code"))
                    && match_already_redacted(&input[p..value_end]).is_none()
                    && match_harmless_literal(&input[p..value_end]).is_none()
                {
                    return true;
                }
            }
            i = end.max(i + 1);
            continue;
        }
        i += 1;
    }
    false
}

fn normalization_can_change_keyless_text(input: &str) -> bool {
    input.contains('\\')
        || has_percent_hex(input)
        || input.chars().any(|ch| {
            !ch.is_ascii() || ch == '\u{001B}' || (ch.is_control() && ch != '\t')
        })
}

/// Percent-encoding, escape decoding and control stripping can reveal a keyless secret whose bytes
/// cannot be mapped back onto the original line. Detection of that normalized hit is fail-closed:
/// the caller must redact the whole original line rather than trying to splice replacements.
fn normalized_keyless_secret_hit(input: &str) -> bool {
    if !normalization_can_change_keyless_text(input) {
        return false;
    }
    let norm = normalize_for_match(input);
    if norm == input {
        return false;
    }
    keyless_scrub_hit(&norm) || contains_query_secret(&norm)
}

// ---------------------------------------------------------------------------------------------------------------
// Collection

#[cfg(windows)]
fn os_version_string() -> String {
    let (major, minor, build) = crate::sys::os_version();
    let label = if major == 10 && build >= 22000 {
        "Windows 11"
    } else if major == 10 {
        "Windows 10"
    } else {
        "Windows"
    };
    if major == 0 {
        label.to_string()
    } else {
        format!("{label} ({major}.{minor}.{build})")
    }
}

/// macOS versions have no marketing-name split worth reproducing in diagnostics (and the 26.x renumbering
/// makes the old "10.x" era mapping moot), so the plain `kern.osproductversion` triple is the string.
#[cfg(target_os = "macos")]
fn os_version_string() -> String {
    let (major, minor, patch) = crate::sys::os_version();
    if major == 0 {
        "macOS".to_string()
    } else {
        format!("macOS {major}.{minor}.{patch}")
    }
}

fn tail_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut cut = s.len() - max_bytes;
    while cut < s.len() && !s.is_char_boundary(cut) {
        cut += 1;
    }
    &s[cut..]
}

/// Bounded ring buffer holding at most `max_bytes` of the most recent redacted lines.
struct TailRing {
    max_bytes: usize,
    lines: VecDeque<String>,
    total_bytes: usize,
    truncated: bool,
}

impl TailRing {
    fn new(max_bytes: usize) -> Self {
        Self { max_bytes, lines: VecDeque::new(), total_bytes: 0, truncated: false }
    }

    fn push(&mut self, line: Cow<'_, str>) {
        if self.max_bytes == 0 {
            if !line.is_empty() {
                self.truncated = true;
            }
            return;
        }
        if line.len() > self.max_bytes {
            self.lines.clear();
            self.total_bytes = 0;
            self.truncated = true;
            let tail = tail_utf8_bytes(&line, self.max_bytes).to_string();
            self.total_bytes = tail.len();
            self.lines.push_back(tail);
            return;
        }
        let s = line.into_owned();
        let added = if self.lines.is_empty() { s.len() } else { s.len() + 1 };
        self.lines.push_back(s);
        self.total_bytes += added;
        while self.total_bytes > self.max_bytes && self.lines.len() > 1 {
            if let Some(old) = self.lines.pop_front() {
                self.total_bytes -= old.len() + 1;
                self.truncated = true;
            }
        }
    }

    fn finish(self) -> (String, bool) {
        let mut out = String::with_capacity(self.total_bytes);
        for (idx, line) in self.lines.into_iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            out.push_str(&line);
        }
        (out, self.truncated)
    }
}

/// Streams a log file from byte 0 in bounded memory: feeds each line through `StreamRedactor`,
/// runs `logs::Analyzer` on the redacted lines, and keeps only the last `max_bytes` of redacted output.
fn read_and_analyze_log(
    path: &Path,
    max_bytes: usize,
    redactor: &Redactor,
) -> Result<(String, u64, bool, Vec<logs::Problem>)> {
    let file = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let total = file.metadata()?.len();
    let mut reader = BufReader::with_capacity(STREAM_BUF_BYTES, file);
    let mut analyzer = logs::Analyzer::default();
    let mut stream = redactor.stream();
    let mut ring = TailRing::new(max_bytes);
    let mut raw_buf = Vec::with_capacity(1024);

    loop {
        raw_buf.clear();
        let n = reader.read_until(b'\n', &mut raw_buf)?;
        if n == 0 {
            break;
        }
        let raw_line = String::from_utf8_lossy(&raw_buf);
        let line = raw_line.trim_end_matches(['\r', '\n']);
        let emitted = stream.redact_line(line);
        if let Some(notice) = emitted.notice {
            ring.push(Cow::Owned(notice));
        }
        if let Some(redacted) = emitted.line {
            analyzer.push_line(&redacted);
            ring.push(redacted);
        }
    }
    if let Some(notice) = stream.finish() {
        ring.push(Cow::Owned(notice));
    }

    let (content, truncated) = ring.finish();
    let problems = analyzer.finish();
    Ok((content, total, truncated, problems))
}

#[cfg(test)]
fn read_redacted_tail(path: &Path, max_bytes: usize, redactor: &Redactor) -> Result<(String, u64, bool)> {
    let (content, total, truncated, _) = read_and_analyze_log(path, max_bytes, redactor)?;
    Ok((content, total, truncated))
}

fn redact_instance_id(raw_id: &str, redactor: &Redactor) -> String {
    let redacted = redactor.redact(raw_id);
    if redacted == raw_id {
        return raw_id.to_string();
    }
    let replaced = redacted
        .replace("<line redacted: username>", "redacted")
        .replace("<line redacted: secret>", "redacted")
        .replace("<redacted-user>", "redacted")
        .replace("<redacted-server>", "redacted")
        .replace("<redacted-email>", "redacted")
        .replace("<redacted-ip>", "redacted")
        .replace("<redacted-token>", "redacted")
        .replace("<redacted-secret>", "redacted")
        .replace("<redacted-private-key>", "redacted")
        .replace("<redacted>", "redacted")
        .replace("%USERPROFILE%", "redacted");
    let cleaned: String = replaced
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') { c } else { '-' })
        .collect();
    let trimmed = cleaned.trim_matches(['-', '_']);
    if trimmed.is_empty() || trimmed == "redacted" {
        "redacted-instance".to_string()
    } else {
        trimmed.to_string()
    }
}

fn contains_redaction_marker(s: &str) -> bool {
    s.contains("<redacted") || s.contains("<line redacted:") || s.contains("%USERPROFILE%")
}

fn redact_log_filename(raw_name: &str, kind: &str, redactor: &Redactor) -> String {
    let fallback = match kind {
        "crash" => "crash-report.txt",
        "game" => "Game output",
        "latest" => "latest.log",
        _ => "log.txt",
    };
    let redacted = redactor.redact(raw_name);
    if redacted != raw_name || contains_redaction_marker(&redacted) {
        fallback.to_string()
    } else {
        raw_name.to_string()
    }
}

fn redact_log_id(raw_id: &str, safe_name: &str, kind: &str, redactor: &Redactor) -> String {
    let redacted = redactor.redact(raw_id);
    if redacted != raw_id || contains_redaction_marker(&redacted) {
        match kind {
            "crash" => format!("minecraft/crash-reports/{safe_name}"),
            "game" => "logs/game-output.log".to_string(),
            "latest" => "minecraft/logs/latest.log".to_string(),
            _ => format!("minecraft/logs/{safe_name}"),
        }
    } else {
        raw_id.to_string()
    }
}

fn redact_extra_args(args: &[String], redactor: &Redactor) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut redact_next = false;
    for arg in args {
        if redact_next {
            redact_next = false;
            if !arg.starts_with("--") {
                out.push("<redacted>".to_string());
                continue;
            }
        }
        let redacted = redactor.redact(arg);
        if arg.starts_with('-') && !arg.contains('=') && !arg.contains(':') {
            let name = arg.trim_start_matches('-');
            if is_sensitive_key(name) {
                redact_next = true;
            }
        }
        out.push(redacted);
    }
    out
}

/// Collects a redacted diagnostics report. Never reads `accounts.dat` or auth state.
pub fn collect(
    demo: bool,
    java: &JavaOverview,
    instance: Option<&Instance>,
    recent_errors: &[LauncherError],
    extra_errors: &[String],
    literal_secrets: &[String],
) -> DiagnosticsReport {
    let server_entries = instance.and_then(|i| servers::list(i).ok()).unwrap_or_default();
    let server_hosts: Vec<String> = server_entries.iter().map(|s| s.address.clone()).collect();
    let redactor = Redactor::from_env(server_hosts, literal_secrets.to_vec());
    collect_with_redactor(demo, java, instance, server_entries.len(), recent_errors, extra_errors, &redactor)
}

fn collect_with_redactor(
    demo: bool,
    java: &JavaOverview,
    instance: Option<&Instance>,
    server_count: usize,
    recent_errors: &[LauncherError],
    extra_errors: &[String],
    redactor: &Redactor,
) -> DiagnosticsReport {
    let cpu = crate::sys::cpu_name().unwrap_or_else(|| "Unknown".to_string());
    let cpu_cores = std::thread::available_parallelism().map_or(0, |n| n.get());
    let system = SystemInfo {
        launcher_name: LAUNCHER_NAME.to_string(),
        launcher_version: LAUNCHER_VERSION.to_string(),
        demo,
        os: redactor.redact(&os_version_string()),
        arch: std::env::consts::ARCH.to_string(),
        cpu: redactor.redact(&cpu),
        cpu_cores,
        memory_mb: crate::sys::physical_memory_mb(),
        gpus: crate::sys::gpu_names().into_iter().map(|g| redactor.redact(&g)).collect(),
    };

    let java_runtimes = java
        .runtimes
        .iter()
        .map(|rt| JavaRuntimeDiag {
            component: redactor.redact(&rt.component),
            version: redactor.redact(&rt.version),
            major: rt.major,
            vendor: redactor.redact(&rt.vendor),
            arch: redactor.redact(&rt.arch),
            dir: redactor.redact(&rt.dir.to_string_lossy()),
            used_by: rt.used_by.iter().map(|u| redactor.redact(u)).collect(),
        })
        .collect();

    let java_installs = java
        .installs
        .iter()
        .map(|inst| JavaInstallDiag {
            version: redactor.redact(&inst.version),
            major: inst.major,
            vendor: redactor.redact(&inst.vendor),
            arch: redactor.redact(&inst.arch),
            source: redactor.redact(&inst.source),
            path: redactor.redact(&inst.path.to_string_lossy()),
        })
        .collect();

    let mut analysis = Vec::new();
    let mut crash_report = None;
    let mut game_output = None;
    let mut latest_log = None;

    let instance_diag = instance.map(|inst| {
        let manifest = content::list(inst);
        let mut mod_count = 0usize;
        let mut resourcepack_count = 0usize;
        let mut shader_count = 0usize;
        let mut mods = Vec::new();
        for entry in &manifest.entries {
            match entry.kind {
                ContentKind::Mod => mod_count += 1,
                ContentKind::Resourcepack => resourcepack_count += 1,
                ContentKind::Shader => shader_count += 1,
            }
            if mods.len() < MAX_MODS_IN_BUNDLE {
                mods.push(ModDiag {
                    title: redactor.redact(&entry.title),
                    file_name: redactor.redact(&entry.file_name),
                    kind: entry.kind.project_type().to_string(),
                    version: entry.version_number.as_ref().map(|v| redactor.redact(v)),
                    project_id: entry.project_id.as_ref().map(|id| redactor.redact(id)),
                    enabled: entry.enabled,
                });
            }
        }
        let mods_omitted = manifest.entries.len().saturating_sub(mods.len());

        let sources = logs::list(inst);
        let mut seen_findings = HashSet::new();
        let mut inspect_log = |source: &logs::LogSource, limit: usize| -> Option<LogExcerpt> {
            let path = inst.dir.join(&source.id);
            let (content, total, truncated, problems) = read_and_analyze_log(&path, limit, redactor).ok()?;
            if content.trim().is_empty() && problems.is_empty() {
                return None;
            }
            let safe_name = redact_log_filename(&source.name, source.kind, redactor);
            let safe_id = redact_log_id(&source.id, &safe_name, source.kind, redactor);
            for p in problems {
                let title = redactor.redact(&p.title);
                let detail = redactor.redact(&p.detail);
                let key = (p.kind.to_string(), title.clone(), detail.clone());
                if seen_findings.insert(key) {
                    analysis.push(AnalysisFinding {
                        source: safe_name.clone(),
                        kind: p.kind.to_string(),
                        title,
                        detail,
                    });
                }
            }
            if content.trim().is_empty() {
                return None;
            }
            Some(LogExcerpt {
                id: safe_id,
                name: safe_name,
                kind: source.kind.to_string(),
                total_size: total,
                truncated,
                content,
            })
        };

        // Crash report first so crash findings appear at the top of Analysis.
        if let Some(crash) = sources.iter().find(|s| s.kind == "crash") {
            crash_report = inspect_log(crash, MAX_CRASH_BYTES);
        }
        if let Some(game) = sources.iter().find(|s| s.kind == "game") {
            game_output = inspect_log(game, MAX_LOG_TAIL_BYTES);
        }
        if let Some(latest) = sources.iter().find(|s| s.kind == "latest") {
            latest_log = inspect_log(latest, MAX_LOG_TAIL_BYTES);
        }

        let lv = inst.config.loader.kind_and_version();
        InstanceDiag {
            id: redact_instance_id(&inst.id, redactor),
            name: redactor.redact(&inst.config.name),
            minecraft: redactor.redact(&inst.config.minecraft),
            loader: lv.map_or("vanilla", |(k, _)| k.as_str()).to_string(),
            loader_version: lv.map(|(_, v)| redactor.redact(v)),
            modpack: inst.config.modpack.as_ref().map(|m| redactor.redact(&format!("{} {}", m.name, m.version))),
            memory_min_mb: inst.config.java.memory_min_mb,
            memory_max_mb: inst.config.java.memory_max_mb,
            java_path: inst.config.java.path.as_ref().map(|p| redactor.redact(&p.to_string_lossy())),
            extra_args: redact_extra_args(&inst.config.java.extra_args, redactor),
            window: inst.config.window.map(|w| format!("{}x{}", w.width, w.height)),
            server_count,
            mod_count,
            resourcepack_count,
            shader_count,
            mods,
            mods_omitted,
        }
    });

    let mut launcher_errors = Vec::new();
    let mut seen_errs = HashSet::new();
    for err in recent_errors {
        let msg = redactor.redact(&err.message);
        if !msg.is_empty() && seen_errs.insert(msg.clone()) {
            launcher_errors.push(LauncherError {
                timestamp: err.timestamp,
                source: redactor.redact(&err.source),
                message: msg,
            });
        }
    }
    for raw in extra_errors {
        let msg = truncate_bytes_utf8(&redactor.redact(raw.trim()), MAX_ERROR_MESSAGE_BYTES);
        if !msg.is_empty() && seen_errs.insert(msg.clone()) {
            launcher_errors.push(LauncherError {
                timestamp: unix_now(),
                source: "ui".to_string(),
                message: msg,
            });
        }
    }

    DiagnosticsReport {
        generated_at: unix_now(),
        system,
        java_runtimes,
        java_installs,
        instance: instance_diag,
        analysis,
        launcher_errors,
        crash_report,
        game_output,
        latest_log,
        redactor: redactor.clone(),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Markdown formatting, preview, URL building, and zip export

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() { format!("{head}...") } else { head }
}

pub fn suggested_title(report: &DiagnosticsReport) -> String {
    let prefix = report.instance.as_ref().map(|i| i.name.as_str());
    let title = if let Some(first) = report.analysis.first() {
        let raw = match prefix {
            Some(name) => format!("{name}: {}", first.title),
            None => first.title.clone(),
        };
        truncate_chars(&raw, 90)
    } else if let Some(err) = report.launcher_errors.last() {
        let line = err.message.lines().next().unwrap_or(&err.message);
        truncate_chars(&format!("Error: {line}"), 90)
    } else if let Some(inst) = &report.instance {
        truncate_chars(&format!("Problem with {} (MC {} {})", inst.name, inst.minecraft, inst.loader), 90)
    } else {
        format!("Bug report: {} {}", report.system.launcher_name, report.system.launcher_version)
    };
    report.redactor.redact(&title)
}

pub fn summary_line(report: &DiagnosticsReport) -> String {
    let mut parts = vec![
        report.system.os.clone(),
        report.system.memory_mb.map_or_else(|| "unknown RAM".to_string(), |mb| format!("{} GB RAM", (mb as f64 / 1024.0).round() as u32)),
    ];
    if let Some(inst) = &report.instance {
        parts.push(format!("{} mods", inst.mod_count));
    }
    if report.crash_report.is_some() {
        parts.push("1 crash report".to_string());
    }
    if !report.analysis.is_empty() {
        let n = report.analysis.len();
        parts.push(format!("{n} {}", if n == 1 { "finding" } else { "findings" }));
    }
    if !report.launcher_errors.is_empty() {
        let n = report.launcher_errors.len();
        parts.push(format!("{n} launcher {}", if n == 1 { "error" } else { "errors" }));
    }
    report.redactor.redact(&parts.join("  ·  "))
}

fn push_environment_and_analysis(out: &mut String, report: &DiagnosticsReport) {
    out.push_str("## Environment\n\n");
    let demo_tag = if report.system.demo { " (demo data)" } else { "" };
    out.push_str(&format!("- **Launcher:** {} {}{demo_tag}\n", report.system.launcher_name, report.system.launcher_version));
    out.push_str(&format!("- **OS:** {} ({})\n", report.system.os, report.system.arch));
    out.push_str(&format!("- **CPU:** {} ({} cores)\n", report.system.cpu, report.system.cpu_cores));
    out.push_str(&match report.system.memory_mb {
        Some(mb) => format!("- **Memory:** {mb} MB\n"),
        None => "- **Memory:** unknown\n".to_string(),
    });
    if !report.system.gpus.is_empty() {
        out.push_str(&format!("- **GPU:** {}\n", report.system.gpus.join(", ")));
    }
    if !report.java_runtimes.is_empty() || !report.java_installs.is_empty() {
        let mut java_parts = Vec::new();
        for rt in &report.java_runtimes {
            let ver = if !rt.version.is_empty() {
                rt.version.clone()
            } else if rt.major > 0 {
                format!("Java {}", rt.major)
            } else {
                "unknown".to_string()
            };
            java_parts.push(format!("{} ({ver})", rt.component));
        }
        for ji in report.java_installs.iter().take(4) {
            let ver = if ji.version.is_empty() { format!("Java {}", ji.major) } else { ji.version.clone() };
            let vendor = if ji.vendor.is_empty() { ji.source.as_str() } else { ji.vendor.as_str() };
            java_parts.push(format!("{vendor} {ver}"));
        }
        out.push_str(&format!("- **Java:** {}\n", java_parts.join(", ")));
    }
    if let Some(inst) = &report.instance {
        let loader = match &inst.loader_version {
            Some(v) => format!("{} {v}", inst.loader),
            None => inst.loader.clone(),
        };
        out.push_str(&format!("- **Instance:** {} (Minecraft {}, {})\n", inst.name, inst.minecraft, loader));
        if let Some(mp) = &inst.modpack {
            out.push_str(&format!("- **Modpack:** {mp}\n"));
        }
        out.push_str(&format!("- **Memory settings:** {} MB - {} MB\n", inst.memory_min_mb, inst.memory_max_mb));
        if let Some(jp) = &inst.java_path {
            out.push_str(&format!("- **Custom Java:** `{jp}`\n"));
        }
        if !inst.extra_args.is_empty() {
            out.push_str(&format!("- **Extra JVM args:** `{}`\n", inst.extra_args.join(" ")));
        }
        out.push_str(&format!(
            "- **Content:** {} mods, {} resource packs, {} shaders\n",
            inst.mod_count, inst.resourcepack_count, inst.shader_count
        ));
    }

    if !report.analysis.is_empty() || !report.launcher_errors.is_empty() {
        out.push_str("\n## Analysis\n\n");
        for f in &report.analysis {
            out.push_str(&format!("- **{}** ({}): {}\n", f.title, f.source, f.detail));
        }
        for err in &report.launcher_errors {
            out.push_str(&format!("- **Launcher error** ({}): {}\n", err.source, err.message));
        }
    }
}

fn tail_excerpt(text: &str, max_lines: usize, max_bytes: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    let mut joined = lines[start..].join("\n");
    if joined.len() > max_bytes {
        let mut cut = joined.len() - max_bytes;
        while cut < joined.len() && !joined.is_char_boundary(cut) {
            cut += 1;
        }
        let line_cut = joined[cut..].find('\n').map_or(cut, |p| cut + p + 1);
        joined = format!("... (truncated)\n{}", &joined[line_cut..]);
    }
    joined
}

fn head_excerpt(text: &str, max_lines: usize, max_bytes: usize) -> String {
    let mut out = String::new();
    for (idx, line) in text.lines().enumerate() {
        if idx >= max_lines || out.len() + line.len() + 1 > max_bytes {
            out.push_str("... (truncated)\n");
            break;
        }
        out.push_str(line);
        out.push('\n');
    }
    out.trim_end().to_string()
}

pub fn body_details(report: &DiagnosticsReport) -> String {
    let mut out = String::new();
    push_environment_and_analysis(&mut out, report);

    if let Some(inst) = &report.instance
        && !inst.mods.is_empty()
    {
        let total = inst.mods.len() + inst.mods_omitted;
        out.push_str(&format!("\n<details>\n<summary>Installed content ({total})</summary>\n\n"));
        for m in inst.mods.iter().take(MAX_MODS_IN_MARKDOWN) {
            let ver = m.version.as_deref().unwrap_or("unknown");
            let state = if m.enabled { "" } else { " (disabled)" };
            out.push_str(&format!("- {} ({}, {}){state}\n", m.title, m.kind, ver));
        }
        let hidden = total.saturating_sub(inst.mods.len().min(MAX_MODS_IN_MARKDOWN));
        if hidden > 0 {
            out.push_str(&format!("\n... and {hidden} more (see full diagnostics bundle).\n"));
        }
        out.push_str("\n</details>\n");
    }

    if let Some(crash) = &report.crash_report {
        let excerpt = head_excerpt(&crash.content, MAX_EXCERPT_LINES, MAX_EXCERPT_BYTES);
        out.push_str(&format!("\n<details>\n<summary>Crash report ({})</summary>\n\n```text\n{excerpt}\n```\n\n</details>\n", crash.name));
    }
    if let Some(game) = &report.game_output {
        let excerpt = tail_excerpt(&game.content, MAX_EXCERPT_LINES, MAX_EXCERPT_BYTES);
        out.push_str(&format!("\n<details>\n<summary>Game output (tail)</summary>\n\n```text\n{excerpt}\n```\n\n</details>\n"));
    }
    if let Some(latest) = &report.latest_log {
        let same_as_game = report.game_output.as_ref().is_some_and(|g| g.content == latest.content);
        if !same_as_game {
            let excerpt = tail_excerpt(&latest.content, MAX_EXCERPT_LINES, MAX_EXCERPT_BYTES);
            out.push_str(&format!("\n<details>\n<summary>latest.log (tail)</summary>\n\n```text\n{excerpt}\n```\n\n</details>\n"));
        }
    }

    report.redactor.redact(&out)
}

pub fn short_body_details(report: &DiagnosticsReport) -> String {
    let mut out = String::new();
    push_environment_and_analysis(&mut out, report);
    out.push_str("\n_Full logs and mod list were shortened to fit in the URL. Please save the diagnostics zip bundle in ferro and attach it to this issue._\n");
    report.redactor.redact(&out)
}

pub fn format_issue_markdown(description: &str, details: &str) -> String {
    let desc = description.trim();
    if desc.is_empty() {
        format!("## Summary\n\n_Describe what happened and how to reproduce it._\n\n{details}")
    } else {
        format!("## Summary\n\n{desc}\n\n{details}")
    }
}

pub fn render_issue_markdown(report: &DiagnosticsReport, description: &str) -> String {
    report.redactor.redact(&format_issue_markdown(description, &body_details(report)))
}

fn redact_json_value(value: &mut serde_json::Value, redactor: &Redactor) {
    match value {
        serde_json::Value::String(s) => {
            let redacted = redactor.redact(s);
            if redacted != *s {
                *s = redacted;
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                redact_json_value(item, redactor);
            }
        }
        serde_json::Value::Object(map) => {
            for val in map.values_mut() {
                redact_json_value(val, redactor);
            }
        }
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {}
    }
}

/// Serializes `summary.json`, redacting every string field inside the JSON tree so JSON syntax is
/// always preserved and output is guaranteed idempotent.
pub fn summary_json(report: &DiagnosticsReport) -> Result<String> {
    let mut value = serde_json::to_value(report)?;
    redact_json_value(&mut value, &report.redactor);
    Ok(serde_json::to_string_pretty(&value)?)
}

/// Returns the extra files written into the `.zip` bundle alongside `report.md`, in exact export order.
pub fn bundle_extra_parts(report: &DiagnosticsReport) -> Result<Vec<BundlePart>> {
    let mut parts = Vec::new();
    let summary = summary_json(report)?;
    parts.push(BundlePart {
        path: "summary.json".to_string(),
        label: "summary.json".to_string(),
        bytes: summary.len(),
        content: summary,
    });
    if let Some(crash) = &report.crash_report {
        let safe = sanitize_zip_entry_name(&crash.name, &report.redactor, "crash-report.txt");
        let path = sanitize_zip_entry_path(&format!("logs/{safe}"), &report.redactor, "logs/crash-report.txt");
        let label = path.rsplit('/').next().unwrap_or("crash-report.txt").to_string();
        let content = report.redactor.redact(&crash.content);
        parts.push(BundlePart { path, label, bytes: content.len(), content });
    }
    if let Some(game) = &report.game_output {
        let content = report.redactor.redact(&game.content);
        parts.push(BundlePart {
            path: "logs/game-output.log".to_string(),
            label: "game-output.log".to_string(),
            bytes: content.len(),
            content,
        });
    }
    if let Some(latest) = &report.latest_log {
        let content = report.redactor.redact(&latest.content);
        parts.push(BundlePart {
            path: "logs/latest.log".to_string(),
            label: "latest.log".to_string(),
            bytes: content.len(),
            content,
        });
    }
    Ok(parts)
}

pub fn preview(snapshot_id: String, report: &DiagnosticsReport) -> DiagnosticsPreview {
    let title = suggested_title(report);
    let initial_url_truncated = build_issue_url(&title, "", report).truncated;
    let bundle_extras = bundle_extra_parts(report).unwrap_or_default();
    DiagnosticsPreview {
        snapshot_id,
        suggested_title: title,
        instance: report.instance.as_ref().map(|i| i.id.clone()),
        instance_name: report.instance.as_ref().map(|i| i.name.clone()),
        summary_line: summary_line(report),
        body_details: body_details(report),
        has_crash_report: report.crash_report.is_some(),
        problem_count: report.analysis.len(),
        error_count: report.launcher_errors.len(),
        initial_url_truncated,
        bundle_extras,
    }
}

pub fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + input.len() / 4);
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0xF) as usize] as char);
        }
    }
    out
}

fn percent_encode_capped(input: &str, max_encoded_len: usize) -> (String, bool) {
    let mut out = String::with_capacity(input.len().min(max_encoded_len));
    let mut truncated = false;
    for ch in input.chars() {
        let mut buf = [0u8; 4];
        let piece = percent_encode(ch.encode_utf8(&mut buf));
        if out.len() + piece.len() > max_encoded_len {
            truncated = true;
            break;
        }
        out.push_str(&piece);
    }
    (out, truncated)
}

/// Builds a prefilled GitCafe new-issue URL bounded to `MAX_ISSUE_URL_LEN`.
/// Caps both title and body, falling back to the short body when the full report is too long.
pub fn build_issue_url(title: &str, description: &str, report: &DiagnosticsReport) -> IssueUrl {
    let safe_title = report.redactor.redact(title);
    let full_body = report.redactor.redact(&format_issue_markdown(description, &body_details(report)));
    let short_body = report.redactor.redact(&format_issue_markdown(description, &short_body_details(report)));
    build_issue_url_from_parts(&safe_title, &full_body, &short_body)
}

pub fn build_issue_url_from_parts(title: &str, full_body: &str, short_body: &str) -> IssueUrl {
    let base_overhead = ISSUE_NEW_URL.len() + "?title=&body=".len();
    let title_budget = MAX_ISSUE_TITLE_ENCODED_LEN.min(MAX_ISSUE_URL_LEN.saturating_sub(base_overhead));
    let (title_enc, title_truncated) = percent_encode_capped(title.trim(), title_budget);
    let prefix = format!("{ISSUE_NEW_URL}?title={title_enc}&body=");

    let full_enc = percent_encode(full_body);
    if prefix.len() + full_enc.len() <= MAX_ISSUE_URL_LEN {
        return IssueUrl { url: format!("{prefix}{full_enc}"), truncated: title_truncated };
    }
    let short_enc = percent_encode(short_body);
    if prefix.len() + short_enc.len() <= MAX_ISSUE_URL_LEN {
        return IssueUrl { url: format!("{prefix}{short_enc}"), truncated: true };
    }
    // Even the short body exceeded the budget (e.g. very long user description): trim safely on a char boundary.
    let note = "\n\n_(Truncated to fit URL; please attach the saved diagnostics zip bundle.)_";
    let note_enc = percent_encode(note);
    let remaining = MAX_ISSUE_URL_LEN.saturating_sub(prefix.len());
    if remaining <= note_enc.len() {
        let (enc_body, _) = percent_encode_capped(short_body, remaining);
        return IssueUrl { url: format!("{prefix}{enc_body}"), truncated: true };
    }
    let budget = remaining - note_enc.len();
    let (enc_body, _) = percent_encode_capped(short_body, budget);
    IssueUrl { url: format!("{prefix}{enc_body}{note_enc}"), truncated: true }
}

fn sanitize_zip_entry_name(name: &str, redactor: &Redactor, fallback: &str) -> String {
    let redacted = redactor.redact(name);
    if redacted != name || contains_redaction_marker(&redacted) {
        return fallback.to_string();
    }
    let cleaned: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .collect();
    let trimmed = cleaned.trim_matches('.');
    if trimmed.is_empty() { fallback.to_string() } else { trimmed.to_string() }
}

fn sanitize_zip_entry_path(path: &str, redactor: &Redactor, fallback: &str) -> String {
    let redacted = redactor.redact(path);
    if redacted != path || contains_redaction_marker(&redacted) {
        return fallback.to_string();
    }
    let mut segments = Vec::new();
    for seg in path.split('/') {
        let cleaned: String = seg
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
            .collect();
        let trimmed = cleaned.trim_matches('.');
        if trimmed.is_empty() {
            return fallback.to_string();
        }
        segments.push(trimmed.to_string());
    }
    if segments.is_empty() { fallback.to_string() } else { segments.join("/") }
}

/// Writes a redacted `.zip` diagnostics bundle atomically to `path` and returns the written size in bytes.
pub fn write_bundle_zip(report: &DiagnosticsReport, title: &str, description: &str, path: &Path) -> Result<u64> {
    let extras = bundle_extra_parts(report)?;
    let mut buf = Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut buf);
        let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

        let full_md = report
            .redactor
            .redact(&format!("# {}\n\n{}", title.trim(), format_issue_markdown(description, &body_details(report))));
        zip.start_file("report.md", opts)?;
        zip.write_all(full_md.as_bytes())?;

        for (idx, part) in extras.iter().enumerate() {
            let fallback = format!("logs/part-{idx}.txt");
            let entry_path = sanitize_zip_entry_path(&part.path, &report.redactor, &fallback);
            zip.start_file(&entry_path, opts)?;
            zip.write_all(part.content.as_bytes())?;
        }
        zip.finish()?;
    }
    let bytes = buf.into_inner();
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    crate::fs::write_atomic(path, &bytes).with_context(|| format!("writing {}", path.display()))?;
    Ok(bytes.len() as u64)
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::path::PathBuf;

    use super::*;
    use crate::demo;
    use crate::instance;
    use crate::paths::Paths;

    struct TempPath(PathBuf);

    impl TempPath {
        fn new(prefix: &str, suffix: &str) -> Self {
            Self(std::env::temp_dir().join(format!("{prefix}-{}{suffix}", uuid::Uuid::new_v4().simple())))
        }
    }

    impl std::ops::Deref for TempPath {
        type Target = Path;

        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    impl Drop for TempPath {
        fn drop(&mut self) {
            if self.0.is_dir() {
                let _ = std::fs::remove_dir_all(&self.0);
            } else if self.0.exists() {
                let _ = std::fs::remove_file(&self.0);
            }
        }
    }

    #[test]
    fn redacts_tokens_secrets_emails_paths_and_server_ips() {
        let redactor = Redactor::new(
            vec![r"C:\Users\Alice Smith".into()],
            vec!["play.secret-smp.org:25565".into(), "198.51.100.77:25570".into()],
        );
        let sample = "\
Path1: C:\\Users\\Alice Smith\\AppData\\Roaming\\ferro\\instances\\test\n\
Path2: C:/Users/Alice Smith/Documents/ferro.log\n\
Path3: \\\\?\\C:\\Users\\bob\\Desktop\\mod.jar\n\
Path4: D:\\Users\\charlie\\Games\\mc\n\
Path5: /home/dave/logs/latest.log\n\
Public: C:\\Users\\Public\\Documents\n\
Email: alice.smith+mc@example.com\n\
JavaObj: java.lang.Object@4f023edb\n\
JWT: eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c\n\
MC1: Session ID is token:abc123def4567890:0123456789abcdef\n\
MC2: --accessToken super_secret_mc_token --version 1.21.4\n\
XBL: Authorization: XBL3.0 x=123456789;eyJhbGciOiJSUzI1NiJ9.payload.sig\n\
Bearer: Bearer ghp_1234567890abcdef1234567890abcdef\n\
MSRefresh: M.C512_BAY.0.U.-CpSecretRefreshTokenValue1234567890\n\
JSON: {\"access_token\": \"tok_123\", \"refresh_token\": \"ref_456\", \"client_secret\": \"cs_789\"}\n\
Flags: {\"enabled\": true}\n\
Args: --version 1.21.4\n\
TOML: msa_client_id = \"my-secret-client-id\"\n\
Query: https://example.com/cb?api_key=sk_live_abcdefghijkl&password=hunter2\n\
Server1: Connecting to play.secret-smp.org:25565\n\
Server2: Ping failed for play.secret-smp.org\n\
Server3: Socket 198.51.100.77:25570 timed out\n\
IPv4: Connecting to 203.0.113.42:25565 and 192.168.1.50\n\
IPv6: Connecting to [2001:db8::1]:25565 and [2001:0db8:85a3:0000:0000:8a2e:0370:7334]\n\
LogTime: [18:44:10] [main/INFO]: Starting Minecraft 1.21.4\n\
Local: 127.0.0.1 and Windows 10.0.26100 and Forge 11.15.1.2318 and MC 1.21.4\n\
-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEAsecret\n-----END RSA PRIVATE KEY-----\n";

        let out = redactor.redact(sample);

        // Paths
        assert!(out.contains(r"%USERPROFILE%\AppData\Roaming\ferro\instances\test"), "{out}");
        assert!(out.contains("%USERPROFILE%/Documents/ferro.log"), "{out}");
        assert!(out.contains(r"%USERPROFILE%\Desktop\mod.jar"), "{out}");
        assert!(out.contains(r"%USERPROFILE%\Games\mc"), "{out}");
        assert!(out.contains("%USERPROFILE%/logs/latest.log"), "{out}");
        assert!(out.contains(r"C:\Users\Public\Documents"), "Public folder should remain: {out}");
        for forbidden in ["Alice Smith", "bob", "charlie", "dave"] {
            assert!(!out.contains(forbidden), "leaked username `{forbidden}` in:\n{out}");
        }

        // Emails & Java object hash preservation
        assert!(out.contains("Email: <redacted-email>"), "{out}");
        assert!(!out.contains("alice.smith+mc@example.com"), "{out}");
        assert!(out.contains("java.lang.Object@4f023edb"), "Java object hash must be preserved: {out}");

        // Tokens and secrets
        for secret in [
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9",
            "abc123def4567890",
            "super_secret_mc_token",
            "123456789;eyJ",
            "ghp_1234567890abcdef1234567890abcdef",
            "M.C512_BAY.0.U.-CpSecretRefreshTokenValue1234567890",
            "tok_123",
            "ref_456",
            "cs_789",
            "my-secret-client-id",
            "sk_live_abcdefghijkl",
            "hunter2",
            "MIIEpAIBAAKCAQEAsecret",
        ] {
            assert!(!out.contains(secret), "leaked secret `{secret}` in:\n{out}");
        }
        assert!(out.contains("\"enabled\": true"), "non-secret booleans stay intact: {out}");
        assert!(out.contains("--version 1.21.4"), "non-secret flags stay intact: {out}");
        assert!(out.contains("<redacted-private-key>"), "{out}");

        // Servers & IPs
        for addr in ["play.secret-smp.org", "198.51.100.77", "203.0.113.42", "192.168.1.50", "2001:db8::1", "2001:0db8:85a3:0000:0000:8a2e:0370:7334"] {
            assert!(!out.contains(addr), "leaked address `{addr}` in:\n{out}");
        }
        assert!(out.contains("<redacted-server>"), "{out}");
        assert!(out.contains("<redacted-ip>"), "{out}");
        assert!(out.contains("[18:44:10] [main/INFO]: Starting Minecraft 1.21.4"), "Log timestamps must not be treated as IPv6: {out}");
        assert!(out.contains("127.0.0.1"), "loopback stays intact: {out}");
        assert!(out.contains("Windows 10.0.26100"), "Windows version stays intact: {out}");
        assert!(out.contains("Forge 11.15.1.2318"), "Forge version stays intact: {out}");
    }

    #[test]
    fn redacts_key_value_formats_without_mangling_prose() {
        let redactor = Redactor::new(vec![], vec![]);
        let text = "No password required for offline play.\npassword=topsecret123\n\"token\": \"secret_tok\"\napi_key: sk-12345678901234567890\n";
        let out = redactor.redact(text);
        assert!(out.contains("No password required for offline play."), "{out}");
        assert!(!out.contains("topsecret123"), "{out}");
        assert!(!out.contains("secret_tok"), "{out}");
        assert!(!out.contains("sk-12345678901234567890"), "{out}");
    }

    #[test]
    fn collects_demo_crash_test_and_writes_redacted_zip_bundle() {
        let root = TempPath::new("ferro-diag-demo", "");
        demo::generate(&root, false).unwrap();
        let paths = Paths { root: root.to_path_buf() };
        let crash_inst = instance::find(&paths, "crash-test").unwrap();
        let survival_inst = instance::find(&paths, "survival-plus").unwrap();
        let java = crate::java_manage::overview(&paths, crate::java_manage::DetectionInput::default()).unwrap();

        let err_log = ErrorLog::default();
        err_log.record("launch", r"Crash Test stopped with exit code 1 (token=secret_err_tok)");
        let report = collect(true, &java, Some(&crash_inst), &err_log.snapshot(), &[], &[]);

        assert!(report.system.demo);
        assert!(!report.java_runtimes.is_empty());
        assert!(report.crash_report.is_some(), "Crash Test must include its crash report");
        assert!(report.game_output.is_some());
        assert!(report.latest_log.is_some());
        assert!(!report.analysis.is_empty(), "analyze findings must be included");
        assert!(report.analysis.iter().any(|f| f.kind == "crash" || f.kind == "missing_mod"), "{:?}", report.analysis);
        assert_eq!(report.launcher_errors.len(), 1);
        assert!(!report.launcher_errors[0].message.contains("secret_err_tok"));

        let zip_path = root.join("out").join("bundle.zip");
        let size = write_bundle_zip(&report, &suggested_title(&report), "Game crashed on startup", &zip_path).unwrap();
        assert!(size > 0);

        let file = std::fs::File::open(&zip_path).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        let mut names = Vec::new();
        for i in 0..archive.len() {
            let mut f = archive.by_index(i).unwrap();
            let name = f.name().unwrap().into_owned();
            assert!(!name.contains("accounts.dat"), "never include accounts.dat");
            let mut content = String::new();
            f.read_to_string(&mut content).unwrap();
            assert!(!content.contains("secret_err_tok"));
            names.push(name);
        }
        assert!(names.contains(&"report.md".to_string()), "{names:?}");
        assert!(names.contains(&"summary.json".to_string()), "{names:?}");
        assert!(names.contains(&"logs/game-output.log".to_string()), "{names:?}");
        assert!(names.contains(&"logs/latest.log".to_string()), "{names:?}");
        assert!(names.iter().any(|n| n.starts_with("logs/crash-")), "{names:?}");

        // Survival Plus has servers.dat; verify none of its server addresses appear anywhere in the report.
        let surv_report = collect(true, &java, Some(&survival_inst), &[], &[], &[]);
        let surv_json = serde_json::to_string(&surv_report).unwrap();
        assert!(surv_report.instance.as_ref().unwrap().server_count >= 4);
        assert!(!surv_json.contains("play.demo-survival.net"), "server IP leaked: {surv_json}");
        assert!(!surv_json.contains("minigames.demo.net"), "server IP leaked: {surv_json}");
    }

    #[test]
    fn issue_url_respects_length_limit_and_falls_back_to_short_body() {
        let short_url = build_issue_url_from_parts("Crash on launch", "Short body", "Short body");
        assert!(!short_url.truncated);
        assert!(short_url.url.starts_with("https://git.cafe/squidllee/ferro/issues/new?title=Crash%20on%20launch&body="));
        assert!(short_url.url.len() <= MAX_ISSUE_URL_LEN);

        let huge_full = "log line\n".repeat(1200);
        let concise_short = "## Summary\n\nBoom\n\nPlease attach the saved zip.";
        let fallback = build_issue_url_from_parts("Crash on launch", &huge_full, concise_short);
        assert!(fallback.truncated);
        assert!(fallback.url.len() <= MAX_ISSUE_URL_LEN);
        assert!(fallback.url.contains("attach"));

        let huge_short = "x".repeat(9000);
        let hard_capped = build_issue_url_from_parts("Title", &huge_full, &huge_short);
        assert!(hard_capped.truncated);
        assert!(hard_capped.url.len() <= MAX_ISSUE_URL_LEN);
    }

    #[test]
    fn read_tail_bounds_huge_logs() {
        let path = TempPath::new("ferro-tail", ".log");
        let mut content = String::new();
        for i in 0..4000 {
            content.push_str(&format!("[12:00:00] [main/INFO]: line number {i:05} padding padding padding\n"));
        }
        std::fs::write(&*path, &content).unwrap();
        let redactor = Redactor::new(vec![], vec![]);
        let (tail, total, truncated) = read_redacted_tail(&path, 4096, &redactor).unwrap();
        assert!(truncated);
        assert_eq!(total, content.len() as u64);
        assert!(tail.len() <= 4096);
        assert!(tail.contains("line number 03999"));
        assert!(!tail.contains("line number 00000"));
    }

    fn wait_for_event(host: &crate::api::Host, request: u64) -> serde_json::Value {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            if let Some(ev) = host.poll() {
                let v: serde_json::Value = serde_json::from_str(&ev).unwrap();
                if v["request"].as_u64() == Some(request) {
                    return v;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("timed out waiting for event for request {request}");
    }

    fn read_zip_entries(zip_path: &Path) -> std::collections::BTreeMap<String, String> {
        let file = std::fs::File::open(zip_path).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        let mut map = std::collections::BTreeMap::new();
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).unwrap();
            let name = entry.name().unwrap().into_owned();
            let mut content = String::new();
            entry.read_to_string(&mut content).unwrap();
            map.insert(name, content);
        }
        map
    }

    /// Creates a minimal instance with synthetic logs/crash/extra_args, runs diagnostics collection
    /// with `redactor`, writes the zip bundle, and asserts none of `sentinels` appear in `report.md`,
    /// `summary.json`, any bundled zip entry content, any zip entry name, or the serialized UI preview.
    fn collect_bundle_with_options(
        instance_name: &str,
        crash_file_name: &str,
        log_text: &str,
        extra_args: Vec<String>,
        redactor: &Redactor,
        sentinels: &[&str],
        case_insensitive_sentinels: &[&str],
    ) -> (DiagnosticsReport, std::collections::BTreeMap<String, String>) {
        let root = TempPath::new("ferro-diag-reg", "");
        let paths = Paths { root: root.to_path_buf() };
        let java_cfg = crate::instance::JavaSettings { extra_args, ..Default::default() };
        let inst = instance::create(
            &paths,
            crate::instance::InstanceConfig {
                name: instance_name.into(),
                minecraft: "1.21.4".into(),
                loader: crate::instance::Loader::Vanilla,
                java: java_cfg,
                window: None,
                modpack: None,
                group: None,
                created: 0,
            },
        )
        .unwrap();
        std::fs::create_dir_all(inst.dir.join("logs")).unwrap();
        std::fs::create_dir_all(inst.dir.join("minecraft").join("logs")).unwrap();
        std::fs::create_dir_all(inst.dir.join("minecraft").join("crash-reports")).unwrap();
        std::fs::write(inst.dir.join("logs").join("game-output.log"), log_text).unwrap();
        std::fs::write(inst.dir.join("minecraft").join("logs").join("latest.log"), log_text).unwrap();
        std::fs::write(inst.dir.join("minecraft").join("crash-reports").join(crash_file_name), log_text).unwrap();

        let java = JavaOverview { runtimes: vec![], installs: vec![] };
        let report = collect_with_redactor(false, &java, Some(&inst), 0, &[], &[], redactor);

        let preview_data = preview("snap-test".to_string(), &report);
        let preview_json = serde_json::to_string(&preview_data).unwrap();
        let preview_lower = preview_json.to_lowercase();
        for s in sentinels {
            assert!(!preview_json.contains(s), "sentinel `{s}` leaked in UI preview:\n{preview_json}");
        }
        for s in case_insensitive_sentinels {
            assert!(!preview_lower.contains(&s.to_lowercase()), "sentinel `{s}` leaked (ci) in UI preview:\n{preview_json}");
        }

        let title = suggested_title(&report);
        let zip_path = root.join("bundle.zip");
        write_bundle_zip(&report, &title, "Repro description", &zip_path).unwrap();
        let entries = read_zip_entries(&zip_path);
        assert!(entries.contains_key("report.md"), "bundle missing report.md: {:?}", entries.keys().collect::<Vec<_>>());
        assert!(entries.contains_key("summary.json"), "bundle missing summary.json: {:?}", entries.keys().collect::<Vec<_>>());
        assert!(entries.contains_key("logs/game-output.log"));
        assert!(entries.contains_key("logs/latest.log"));
        assert!(entries.keys().any(|k| k.starts_with("logs/crash-")), "keys: {:?}", entries.keys().collect::<Vec<_>>());
        assert!(
            serde_json::from_str::<serde_json::Value>(&entries["summary.json"]).is_ok(),
            "summary.json must remain valid JSON after final redaction pass:\n{}",
            entries["summary.json"]
        );

        // Preview and export must produce byte-identical report.md, summary.json, and logs.
        let expected_report_md = format!("# {}\n\n{}", title.trim(), format_issue_markdown("Repro description", &preview_data.body_details));
        assert_eq!(entries["report.md"], expected_report_md, "report.md differed between preview and zip export");
        for part in &preview_data.bundle_extras {
            assert_eq!(
                entries.get(&part.path).map(String::as_str),
                Some(part.content.as_str()),
                "preview/export mismatch for `{}`",
                part.path
            );
        }

        for (name, content) in &entries {
            assert_eq!(
                redactor.redact(content),
                *content,
                "redaction must be idempotent on bundled file `{name}`"
            );
            let name_lower = name.to_lowercase();
            let content_lower = content.to_lowercase();
            for s in sentinels {
                assert!(!name.contains(s), "sentinel `{s}` leaked in zip entry name `{name}`");
                assert!(!content.contains(s), "sentinel `{s}` leaked in bundled file `{name}`:\n{content}");
            }
            for s in case_insensitive_sentinels {
                let sl = s.to_lowercase();
                assert!(!name_lower.contains(&sl), "sentinel `{s}` leaked (ci) in zip entry name `{name}`");
                assert!(!content_lower.contains(&sl), "sentinel `{s}` leaked (ci) in bundled file `{name}`:\n{content}");
            }
        }

        (report, entries)
    }

    fn collect_and_assert_bundle_redacts(
        log_text: &str,
        extra_args: Vec<String>,
        redactor: &Redactor,
        sentinels: &[&str],
    ) -> std::collections::BTreeMap<String, String> {
        collect_bundle_with_options(
            "RegTest",
            "crash-2026-12-06_12.00.00-client.txt",
            log_text,
            extra_args,
            redactor,
            sentinels,
            &[],
        )
        .1
    }

    #[test]
    fn regression_token_formats() {
        let log = "\
[12:00:01] [main/INFO]: Launch args: [--username, Steve, --accessToken, SENTINEL_COMMA_TOK, --version, 1.21.4]\n\
[12:00:02] [main/INFO]: JSON args: [\"--accessToken\", \"SENTINEL_JSON_ARG_TOK\"]\n\
[12:00:03] [main/INFO]: Flag sep: --accessToken: = 'SENTINEL_COLON_EQ_TOK'\n\
[12:00:04] [main/INFO]: Header1: XBL3.0 x=987654321;SENTINEL_XBL_AFTER_SEMI\n\
[12:00:05] [main/INFO]: Header2: Authorization: Bearer    SENTINEL_BEARER_MULTI_WS\n\
[12:00:06] [main/INFO]: Header3: Authorization: Bearer\t\tSENTINEL_BEARER_TABS\n\
[12:00:07] [main/INFO]: Header4: Authorization: Token   SENTINEL_CUSTOM_SCHEME_TOK\n\
[12:00:08] [main/INFO]: Version args: [--version, 1.21.4]\n";
        let redactor = Redactor::new(vec![], vec![]);
        let entries = collect_and_assert_bundle_redacts(
            log,
            vec!["--accessToken".into(), "SENTINEL_SPLIT_EXTRA_ARG".into()],
            &redactor,
            &[
                "SENTINEL_COMMA_TOK",
                "SENTINEL_JSON_ARG_TOK",
                "SENTINEL_COLON_EQ_TOK",
                "987654321",
                "SENTINEL_XBL_AFTER_SEMI",
                "SENTINEL_BEARER_MULTI_WS",
                "SENTINEL_BEARER_TABS",
                "SENTINEL_CUSTOM_SCHEME_TOK",
                "SENTINEL_SPLIT_EXTRA_ARG",
            ],
        );
        assert!(entries["logs/latest.log"].contains("--version, 1.21.4"), "{}", entries["logs/latest.log"]);
    }

    #[test]
    fn regression_truncation_splitting_pem_block() {
        let mut log = String::new();
        // Push ~30 KB of prefix, then a PEM private key that straddles the 64 KB tail cut boundary,
        // then ~60 KB of trailing normal log lines so the cut falls right inside the PEM block.
        for i in 0..400 {
            log.push_str(&format!("[12:00:00] [main/INFO]: prefix line {i:05} padding padding padding\n"));
        }
        log.push_str("-----BEGIN RSA PRIVATE KEY-----\n");
        for i in 0..120 {
            log.push_str(&format!("SENTINEL_PEM_BEFORE_CUT_{i:04}_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\n"));
        }
        for i in 0..120 {
            log.push_str(&format!("SENTINEL_PEM_AFTER_CUT_{i:04}_BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB\n"));
        }
        log.push_str("-----END RSA PRIVATE KEY-----\n");
        for i in 0..850 {
            log.push_str(&format!("[12:01:00] [main/INFO]: trailing line {i:05} padding padding padding\n"));
        }
        assert!(log.len() > MAX_LOG_TAIL_BYTES, "test log must exceed MAX_LOG_TAIL_BYTES");

        let redactor = Redactor::new(vec![], vec![]);
        let entries = collect_and_assert_bundle_redacts(
            &log,
            vec![],
            &redactor,
            &["SENTINEL_PEM_BEFORE_CUT_", "SENTINEL_PEM_AFTER_CUT_"],
        );
        assert!(entries["logs/latest.log"].contains("trailing line 00849"));

        // Also directly test streaming redaction on a huge PEM block exceeding the tail limit.
        let path = TempPath::new("ferro-pem-large", ".log");
        let mut big = String::new();
        big.push_str("-----BEGIN PRIVATE KEY-----\n");
        for i in 0..2000 {
            big.push_str(&format!("SENTINEL_LARGE_PEM_BODY_{i:04}_CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC\n"));
        }
        big.push_str("-----END PRIVATE KEY-----\n");
        big.push_str("[12:02:00] [main/INFO]: final safe line\n");
        std::fs::write(&*path, &big).unwrap();
        let (tail, total, _) = read_redacted_tail(&path, 4096, &redactor).unwrap();
        assert_eq!(total, big.len() as u64);
        assert!(!tail.contains("SENTINEL_LARGE_PEM_BODY_"), "streaming pass leaked PEM body:\n{tail}");
        assert!(tail.contains("<redacted-private-key>"), "{tail}");
        assert!(tail.contains("final safe line"), "{tail}");
    }

    #[test]
    fn regression_toml_multiline_strings() {
        let log = concat!(
            "token = \"\"\"\n",
            "SENTINEL_TOML_DQ_LINE1\n",
            "SENTINEL_TOML_DQ_LINE2\n",
            "\"\"\"\n",
            "api_key = '''\n",
            "SENTINEL_TOML_SQ_LINE1\n",
            "SENTINEL_TOML_SQ_LINE2\n",
            "'''\n",
            "password = \"\"\"\"SENTINEL_TOML_EXTRA_QUOTES\"\"\"\"\n",
            "secret = \"\"\n",
            "normal_key = \"keep_me\"\n",
        );
        let redactor = Redactor::new(vec![], vec![]);
        let entries = collect_and_assert_bundle_redacts(
            log,
            vec![],
            &redactor,
            &[
                "SENTINEL_TOML_DQ_LINE1",
                "SENTINEL_TOML_DQ_LINE2",
                "SENTINEL_TOML_SQ_LINE1",
                "SENTINEL_TOML_SQ_LINE2",
                "SENTINEL_TOML_EXTRA_QUOTES",
            ],
        );
        assert!(entries["logs/latest.log"].contains("normal_key = \"keep_me\""), "{}", entries["logs/latest.log"]);
    }

    #[test]
    fn regression_jvm_credential_properties() {
        let log = "\
JVM args: -Dhttp.proxyPassword=SENTINEL_HTTP_PROXY_PASS -Dhttps.proxyPassword=SENTINEL_HTTPS_PROXY_PASS \
-Dhttp.proxyUser=SENTINEL_PROXY_USER -Dhttps.proxyUser=\"SENTINEL_HTTPS_PROXY_USER\" \
-Dcustom.myPasswd=SENTINEL_PASSWD -Dapp.clientSecret=SENTINEL_CLIENT_SECRET \
-Dservice.ApiKey=SENTINEL_APIKEY -Dservice.api_key=SENTINEL_API_KEY \
-Djavax.net.ssl.trustStoreCredential=SENTINEL_CREDENTIAL -Dhttp.authHeader=SENTINEL_AUTH_HEADER\n\
author: Mojang\n\
--version 1.21.4\n";
        let redactor = Redactor::new(vec![], vec![]);
        let entries = collect_and_assert_bundle_redacts(
            log,
            vec![
                "-Dhttp.proxyPassword=SENTINEL_ARG_HTTP_PASS".into(),
                "-Dhttps.proxyUser=SENTINEL_ARG_PROXY_USER".into(),
            ],
            &redactor,
            &[
                "SENTINEL_HTTP_PROXY_PASS",
                "SENTINEL_HTTPS_PROXY_PASS",
                "SENTINEL_PROXY_USER",
                "SENTINEL_HTTPS_PROXY_USER",
                "SENTINEL_PASSWD",
                "SENTINEL_CLIENT_SECRET",
                "SENTINEL_APIKEY",
                "SENTINEL_API_KEY",
                "SENTINEL_CREDENTIAL",
                "SENTINEL_AUTH_HEADER",
                "SENTINEL_ARG_HTTP_PASS",
                "SENTINEL_ARG_PROXY_USER",
            ],
        );
        assert!(entries["logs/latest.log"].contains("author: Mojang"), "{}", entries["logs/latest.log"]);
        assert!(entries["logs/latest.log"].contains("--version 1.21.4"), "{}", entries["logs/latest.log"]);
    }

    #[test]
    fn regression_windows_identity_and_escaped_paths() {
        let redactor = Redactor::with_details(
            vec![r"C:\Users\SentinelUser".into()],
            vec!["SentinelUser".into(), "al".into(), "admin".into()],
            vec![],
            vec![],
        );
        let log = "\
Logged in as SentinelUser on WORKSTATION\\SentinelUser\n\
Short word al and common word admin stay intact\n\
JSONPath1: {\"dir\": \"C:\\\\Users\\\\SentinelUser\\\\AppData\\\\Roaming\\\\ferro\"}\n\
JSONPath2: {\"dir\": \"C:\\\\Users\\\\OtherPerson\\\\Games\\\\mc\"}\n\
URLPath1: file:///C%3A%5CUsers%5CSentinelUser%5CDocuments%5Ccrash.txt\n\
URLPath2: file:///C%3A%2FUsers%2FOtherPerson%2Flogs%2Flatest.log\n\
URIPath: file:///C:/Users/Alice%20Smith/logs/latest.log\n";
        let entries = collect_and_assert_bundle_redacts(
            log,
            vec![],
            &redactor,
            &["SentinelUser", "OtherPerson", "Alice%20Smith"],
        );
        let latest = &entries["logs/latest.log"];
        assert!(latest.contains("<redacted-user>"), "{latest}");
        assert!(latest.contains("Short word al and common word admin stay intact"), "{latest}");
        assert!(latest.contains("%USERPROFILE%"), "{latest}");
    }

    #[test]
    fn regression_server_addresses_and_unbracketed_ipv6() {
        let log = "\
[18:44:10] [Render thread/INFO]: Connecting to secret-direct-smp.example.org, 25565\n\
[18:44:11] [Render thread/INFO]: Connecting to localhost, 25565\n\
[18:44:11] [Render thread/INFO]: Connecting to services, 3 attempts remain\n\
[18:44:12] [Netty/INFO]: Peer 2001:db8::dead:beef and 2001:0db8:85a3:0000:0000:8a2e:0370:7334 and fdab::cafe and fdaa::beef\n\
[18:44:13] [Netty/INFO]: Link fe80::1%eth0 and mapped ::ffff:203.0.113.99\n\
[18:44:14] [main/INFO]: Keep 1.21.4, Windows 10.0.26100, java.lang.Object@4f023edb, ::1, 127.0.0.1, f64::add(), std::f64::add\n\
[18:44:15] [main/INFO]: sha256 e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\n\
[18:44:16] [main/INFO]: sha1 da:39:a3:ee:5e:6b:4b:0d:32:55:bf:ef:95:60:18:90:af:d8:07:09\n";
        let redactor = Redactor::new(vec![], vec![]);
        let entries = collect_and_assert_bundle_redacts(
            log,
            vec![],
            &redactor,
            &[
                "secret-direct-smp.example.org",
                "localhost",
                "2001:db8::dead:beef",
                "2001:0db8:85a3:0000:0000:8a2e:0370:7334",
                "fdab::cafe",
                "fdaa::beef",
                "fe80::1%eth0",
                "::ffff:203.0.113.99",
            ],
        );
        let latest = &entries["logs/latest.log"];
        assert!(latest.contains("[18:44:10]"), "{latest}");
        assert!(latest.contains("Connecting to services, 3 attempts remain"), "{latest}");
        assert!(latest.contains("1.21.4"), "{latest}");
        assert!(latest.contains("Windows 10.0.26100"), "{latest}");
        assert!(latest.contains("java.lang.Object@4f023edb"), "{latest}");
        assert!(latest.contains("::1"), "{latest}");
        assert!(latest.contains("127.0.0.1"), "{latest}");
        assert!(latest.contains("f64::add()"), "{latest}");
        assert!(latest.contains("std::f64::add"), "{latest}");
        assert!(latest.contains("da:39:a3:ee:5e:6b:4b:0d:32:55:bf:ef:95:60:18:90:af:d8:07:09"), "{latest}");
    }

    #[test]
    fn regression_streaming_toml_and_multiline_over_4mib() {
        let mut log = String::with_capacity(5 * 1024 * 1024);
        log.push_str("[12:00:00] [main/INFO]: Starting config dump\n");
        log.push_str("token = \"\"\"\n");
        let filler = "B".repeat(2_048);
        for i in 0..2_200 {
            log.push_str(&format!("SENTINEL_TOML_OVER4M_{i:05}_{filler}\n"));
        }
        log.push_str("\"\"\"\n");
        log.push_str("\"access_token\": {\n");
        for i in 0..500 {
            log.push_str(&format!("  \"k{i}\": \"SENTINEL_ML_JSON_{i:04}\",\n"));
        }
        log.push_str("}\n");
        log.push_str("[12:05:00] [main/INFO]: Final healthy line after huge secrets\n");
        assert!(log.len() > 4 * 1024 * 1024, "log must exceed 4 MiB, got {}", log.len());

        let redactor = Redactor::new(vec![], vec![]);
        let entries = collect_and_assert_bundle_redacts(
            &log,
            vec![],
            &redactor,
            &["SENTINEL_TOML_OVER4M_", "SENTINEL_ML_JSON_"],
        );
        let latest = &entries["logs/latest.log"];
        assert!(latest.contains("Final healthy line after huge secrets"), "{latest}");
        assert!(latest.contains("token: <redacted>"), "{latest}");
        assert!(latest.contains("[2201 lines redacted]"), "{latest}");
    }

    #[test]
    fn regression_sensitive_key_word_boundaries() {
        let log = "\
[12:00:01] [main/INFO]: authlib: 6.0.54\n\
[12:00:02] [main/INFO]: tokenizer=1.2.3\n\
[12:00:03] [main/INFO]: mod.authentication: 2.3.4\n\
[12:00:04] [main/INFO]: author: Mojang\n\
[12:00:05] [main/INFO]: access_token=SENTINEL_ACCESS_TOKEN\n\
[12:00:06] [main/INFO]: authToken=SENTINEL_AUTH_TOKEN\n\
[12:00:07] [main/INFO]: http.proxyPassword=SENTINEL_PROXY_PASSWORD\n\
[12:00:08] [main/INFO]: X-Auth-Token: SENTINEL_X_AUTH_TOKEN\n\
[12:00:09] [main/INFO]: refresh_token=SENTINEL_REFRESH_TOKEN client_secret=SENTINEL_CLIENT_SECRET\n\
[12:00:10] [main/INFO]: proxypassword=SENTINEL_PROXYPASSWD proxyuser=SENTINEL_PROXYUSER\n\
[12:00:11] [main/INFO]: pwd=SENTINEL_PWD session=SENTINEL_SESSION cookie=SENTINEL_COOKIE\n\
[12:00:12] [main/INFO]: bearer=SENTINEL_BEARER private=SENTINEL_PRIVATE credentials=SENTINEL_CREDS\n\
[12:00:13] [main/INFO]: -Dpassword=SENTINEL_DPASSWORD\n";
        let redactor = Redactor::new(vec![], vec![]);
        let entries = collect_and_assert_bundle_redacts(
            log,
            vec![],
            &redactor,
            &[
                "SENTINEL_ACCESS_TOKEN",
                "SENTINEL_AUTH_TOKEN",
                "SENTINEL_PROXY_PASSWORD",
                "SENTINEL_X_AUTH_TOKEN",
                "SENTINEL_REFRESH_TOKEN",
                "SENTINEL_CLIENT_SECRET",
                "SENTINEL_PROXYPASSWD",
                "SENTINEL_PROXYUSER",
                "SENTINEL_PWD",
                "SENTINEL_SESSION",
                "SENTINEL_COOKIE",
                "SENTINEL_BEARER",
                "SENTINEL_PRIVATE",
                "SENTINEL_CREDS",
                "SENTINEL_DPASSWORD",
            ],
        );
        let latest = &entries["logs/latest.log"];
        assert!(latest.contains("authlib: 6.0.54"), "authlib over-redacted:\n{latest}");
        assert!(latest.contains("tokenizer=1.2.3"), "tokenizer over-redacted:\n{latest}");
        assert!(latest.contains("mod.authentication: 2.3.4"), "mod.authentication over-redacted:\n{latest}");
        assert!(latest.contains("author: Mojang"), "author over-redacted:\n{latest}");
        assert!(!latest.contains("<redacted>>"), "double-redaction artifact:\n{latest}");
        assert_eq!(redactor.redact(latest), *latest, "redaction must be idempotent");
        assert!(entries["report.md"].contains("authlib: 6.0.54"), "{}", entries["report.md"]);
        assert!(entries["summary.json"].contains("tokenizer=1.2.3"), "{}", entries["summary.json"]);
    }

    #[test]
    fn regression_value_shapes_escaped_json_and_xbl_space() {
        let log = concat!(
            "[12:00:01] [main/INFO]: {\"payload\":\"{\\\"access_token\\\":\\\"SENTINEL_ESC_JSON\\\"}\"}\n",
            "[12:00:02] [main/INFO]: {\"payload\":\"{\\\"access_token\\\":\\\"pre\\\\\\\"SENTINEL_ESC_QUOTE\\\\\\\"post\\\"}\"}\n",
            "[12:00:03] [main/INFO]: {\"payload\":\"{\\\"access_token\\\":{\\\"value\\\":\\\"SENTINEL_ESC_OBJ\\\"}}\"}\n",
            "[12:00:04] [main/INFO]: {\"access_token\":{\"value\":\"SENTINEL_OBJ\"}}\n",
            "[12:00:05] [main/INFO]: {\"access_token\":[\"SENTINEL_ARR_1\",{\"deep\":\"SENTINEL_ARR_2\"}],\"keep\":\"ALIVE_JSON\"}\n",
            "[12:00:06] [main/INFO]: {\"access_token\":\"foo\\\"SENTINEL_INNER_Q\\\"bar\"}\n",
            "[12:00:07] [main/INFO]: Header: XBL3.0 x=123; SENTINEL_XBL_SPACE\n",
            "[12:00:08] [main/INFO]: Header2: XBL3.0 x=456;\t  SENTINEL_XBL_TABS\n",
            "[12:00:09] [main/INFO]: \"credentials\": {\n",
            "  \"user\": \"SENTINEL_ML_OBJ_USER\",\n",
            "  \"nested\": [\"SENTINEL_ML_OBJ_ARR\"]\n",
            "}\n",
            "[12:00:10] [main/INFO]: Trailing safe line\n",
        );
        let redactor = Redactor::new(vec![], vec![]);
        let entries = collect_and_assert_bundle_redacts(
            log,
            vec![],
            &redactor,
            &[
                "SENTINEL_ESC_JSON",
                "SENTINEL_ESC_QUOTE",
                "SENTINEL_ESC_OBJ",
                "SENTINEL_OBJ",
                "SENTINEL_ARR_1",
                "SENTINEL_ARR_2",
                "SENTINEL_INNER_Q",
                "123;",
                "SENTINEL_XBL_SPACE",
                "456;",
                "SENTINEL_XBL_TABS",
                "SENTINEL_ML_OBJ_USER",
                "SENTINEL_ML_OBJ_ARR",
            ],
        );
        let latest = &entries["logs/latest.log"];
        assert!(latest.contains("access_token: <redacted>"), "{latest}");
        assert!(latest.contains("credentials: <redacted>"), "{latest}");
        assert!(latest.contains("Trailing safe line"), "{latest}");
    }

    #[test]
    fn regression_ipv6_maximal_runs_and_boundaries() {
        let log = "\
[12:00:01] [main/INFO]: ULA1 fdab::cafe and ULA2 fdaa::beef\n\
[12:00:02] [main/INFO]: Prefixed host:fdab::cafe and node:2001:db8::1\n\
[12:00:03] [main/INFO]: SHA1 da:39:a3:ee:5e:6b:4b:0d:32:55:bf:ef:95:60:18:90:af:d8:07:09\n\
[12:00:04] [main/INFO]: NineGroups 1111:2222:3333:4444:5555:6666:7777:8888:9999\n\
[12:00:05] [main/INFO]: Call f64::add() and path std::f64::add and foo::fdab::cafe and my_fdab::cafe\n";
        let redactor = Redactor::new(vec![], vec![]);
        let entries = collect_and_assert_bundle_redacts(
            log,
            vec![],
            &redactor,
            &["ULA1 fdab::cafe", "ULA2 fdaa::beef", "host:fdab::cafe", "node:2001:db8::1"],
        );
        let latest = &entries["logs/latest.log"];
        assert!(latest.contains("ULA1 <redacted-ip> and ULA2 <redacted-ip>"), "{latest}");
        assert!(latest.contains("host:<redacted-ip> and node:<redacted-ip>"), "{latest}");
        assert!(latest.contains("da:39:a3:ee:5e:6b:4b:0d:32:55:bf:ef:95:60:18:90:af:d8:07:09"), "{latest}");
        assert!(latest.contains("1111:2222:3333:4444:5555:6666:7777:8888:9999"), "{latest}");
        assert!(latest.contains("f64::add()"), "{latest}");
        assert!(latest.contains("std::f64::add"), "{latest}");
        assert!(latest.contains("foo::fdab::cafe"), "{latest}");
        assert!(latest.contains("my_fdab::cafe"), "{latest}");
    }

    #[test]
    fn regression_username_denylist_raw_analysis_and_zip_metadata() {
        // 1. Username `Missing`: `which is missing!` must survive and `missing_mod` finding must still appear,
        // while `C:\Users\Missing\...` path is still redacted.
        let missing_redactor = Redactor::with_details(
            vec![r"C:\Users\Missing".into()],
            vec!["Missing".into()],
            vec![],
            vec![],
        );
        let fabric_log = "\
[12:00:00] [main/INFO]: Game dir C:\\Users\\Missing\\AppData\\Roaming\\ferro\\instances\\test\n\
\t - Mod 'Calm Chunks' (calm-chunks) requires version 2.0.0 or later of mod 'Loom API' (loom-api), which is missing!\n";
        let (missing_report, missing_entries) = collect_bundle_with_options(
            "TestMissing",
            "crash-2026-12-06_12.00.00-client.txt",
            fabric_log,
            vec![],
            &missing_redactor,
            &[r"C:\Users\Missing"],
            &[],
        );
        assert!(missing_entries["logs/latest.log"].contains("which is missing!"), "{}", missing_entries["logs/latest.log"]);
        assert!(missing_entries["logs/latest.log"].contains(r"%USERPROFILE%\AppData\Roaming\ferro"), "{}", missing_entries["logs/latest.log"]);
        assert!(
            missing_report.analysis.iter().any(|f| f.kind == "missing_mod" && f.title.contains("Loom API")),
            "missing_mod finding lost: {:?}",
            missing_report.analysis
        );
        assert!(missing_entries["report.md"].contains("Missing mod: Loom API"), "{}", missing_entries["report.md"]);
        assert!(missing_entries["summary.json"].contains("missing_mod"), "{}", missing_entries["summary.json"]);

        // 2. Username `Fabric`: `Fabric API` must survive while path is redacted.
        let fabric_redactor = Redactor::with_details(
            vec![r"C:\Users\Fabric".into()],
            vec!["Fabric".into()],
            vec![],
            vec![],
        );
        let (_, fabric_entries) = collect_bundle_with_options(
            "TestFabric",
            "crash-2026-12-06_12.00.00-client.txt",
            "[12:00:00] [main/INFO]: Loading Fabric API from C:\\Users\\Fabric\\mods\\fabric-api.jar\n",
            vec![],
            &fabric_redactor,
            &[r"C:\Users\Fabric"],
            &[],
        );
        assert!(fabric_entries["logs/latest.log"].contains("Fabric API"), "{}", fabric_entries["logs/latest.log"]);
        assert!(fabric_entries["logs/latest.log"].contains(r"%USERPROFILE%\mods\fabric-api.jar"), "{}", fabric_entries["logs/latest.log"]);

        // 3. Username `bob` (<4 chars): bare `bob` survives while path is redacted.
        let short_redactor = Redactor::with_details(
            vec![r"C:\Users\bob".into()],
            vec!["bob".into()],
            vec![],
            vec![],
        );
        let (_, short_entries) = collect_bundle_with_options(
            "TestShort",
            "crash-2026-12-06_12.00.00-client.txt",
            "[12:00:00] [main/INFO]: Player bob opened C:\\Users\\bob\\saves\\world\n",
            vec![],
            &short_redactor,
            &[r"C:\Users\bob"],
            &[],
        );
        assert!(short_entries["logs/latest.log"].contains("Player bob opened %USERPROFILE%\\saves\\world"), "{}", short_entries["logs/latest.log"]);

        // 4. Username `SentinelBareUser`: instance id `sentinelbareuser` and crash filename
        // `zz.SentinelBareUser.txt` must not leak anywhere (report.md, summary.json, zip content, zip entry names).
        let bare_redactor = Redactor::with_details(
            vec![r"C:\Users\SentinelBareUser".into()],
            vec!["SentinelBareUser".into()],
            vec![],
            vec![],
        );
        let crash_log = "\
---- Minecraft Crash Report ----\n\
Description: Failed loading C:\\Users\\SentinelBareUser\\mods\\my-sentinelbareuser-mod.jar\n\
token=SENTINEL_CRASH_TOK\n\
java.lang.RuntimeException: SentinelBareUser crashed\n";
        let (bare_report, bare_entries) = collect_bundle_with_options(
            "SentinelBareUser",
            "zz.SentinelBareUser.txt",
            crash_log,
            vec!["-Dcustom.owner=SentinelBareUser".into()],
            &bare_redactor,
            &["SENTINEL_CRASH_TOK"],
            &["SentinelBareUser", "sentinelbareuser"],
        );
        assert!(bare_entries.contains_key("logs/crash-report.txt"), "crash zip name must be sanitised: {:?}", bare_entries.keys().collect::<Vec<_>>());
        assert!(bare_report.analysis.iter().any(|f| f.kind == "crash"), "crash finding must still be detected: {:?}", bare_report.analysis);
        assert_eq!(bare_report.instance.as_ref().unwrap().id, "redacted-instance");
    }

    #[test]
    fn regression_connecting_to_host_and_port_bounds() {
        let log = "\
[12:00:01] [main/INFO]: Connecting to services, 3 attempts remain\n\
[12:00:02] [main/INFO]: Connecting to example.com, 0\n\
[12:00:03] [main/INFO]: Connecting to example.com, 70000\n\
[12:00:04] [main/INFO]: Connecting to secret.example.net, 25565\n\
[12:00:05] [main/INFO]: Connecting to localhost, 25565\n\
[12:00:06] [main/INFO]: Connecting to 203.0.113.42, 25565\n\
[12:00:07] [main/INFO]: Connecting to [fdab::cafe], 25565\n\
[12:00:08] [main/INFO]: Connecting to direct.example.org:25565\n";
        let redactor = Redactor::new(vec![], vec![]);
        let entries = collect_and_assert_bundle_redacts(
            log,
            vec![],
            &redactor,
            &["secret.example.net", "localhost", "203.0.113.42", "fdab::cafe", "direct.example.org"],
        );
        let latest = &entries["logs/latest.log"];
        assert!(latest.contains("Connecting to services, 3 attempts remain"), "{latest}");
        assert!(latest.contains("Connecting to example.com, 0"), "{latest}");
        assert!(latest.contains("Connecting to example.com, 70000"), "{latest}");
    }

    #[test]
    fn regression_msa_client_id_from_config_and_env() {
        let root = TempPath::new("ferro-diag-msa", "");
        demo::generate(&root, false).unwrap();
        let sentinel_cfg = "SENTINEL_CFG_MSA_CLIENT_ID_998877";
        let cfg_path = root.join("config.toml");
        let existing_cfg = std::fs::read_to_string(&cfg_path).unwrap_or_default();
        std::fs::write(&cfg_path, format!("msa_client_id = \"{sentinel_cfg}\"\n{existing_cfg}")).unwrap();

        let log_path = root.join("instances").join("crash-test").join("minecraft").join("logs").join("latest.log");
        let mut latest = std::fs::read_to_string(&log_path).unwrap();
        latest.push_str(&format!("\n[12:05:00] [main/INFO]: OAuth URL https://login.live.com/?client_id%3D{sentinel_cfg}&scope=x\n"));
        latest.push_str(&format!("[12:05:01] [main/INFO]: Configured app {sentinel_cfg}\n"));
        std::fs::write(&log_path, latest).unwrap();

        let host = crate::api::Host::new(Some(root.to_path_buf()), Box::new(|| {})).unwrap();
        let req = host.send(&serde_json::json!({
            "op": "collect_diagnostics",
            "instance": "crash-test",
            "extra_errors": [format!("Auth failed for app {sentinel_cfg}")],
        }).to_string());
        let diag = wait_for_event(&host, req);
        assert_eq!(diag["type"], "diagnostics", "{diag}");
        assert!(!diag.to_string().contains(sentinel_cfg), "msa_client_id leaked in preview: {diag}");

        let snapshot_id = diag["snapshot_id"].as_str().expect("snapshot_id present").to_string();
        let bundle = root.join("msa-out.zip");
        let save_req = host.send(&serde_json::json!({
            "op": "save_diagnostics_bundle",
            "snapshot_id": snapshot_id,
            "path": bundle,
            "title": "Auth bug",
            "description": "Sign-in failed",
        }).to_string());
        let saved = wait_for_event(&host, save_req);
        assert_eq!(saved["type"], "diagnostics_saved", "{saved}");

        let entries = read_zip_entries(&bundle);
        assert!(entries.contains_key("report.md"));
        assert!(entries.contains_key("summary.json"));
        for (name, content) in &entries {
            assert!(!content.contains(sentinel_cfg), "msa_client_id leaked in `{name}`:\n{content}");
        }

        // Also verify env-seeded literal secret via Redactor::with_details.
        let sentinel_env = "SENTINEL_ENV_MSA_CLIENT_ID_445566";
        let redactor = Redactor::with_details(vec![], vec![], vec![], vec![sentinel_env.into()]);
        collect_and_assert_bundle_redacts(
            &format!("[12:00:00] [main/INFO]: Env app {sentinel_env} and client_id%3D{sentinel_env}\n"),
            vec![],
            &redactor,
            &[sentinel_env],
        );

        drop(host);
    }

    #[test]
    fn curseforge_api_key_never_reaches_a_report_or_bundle() {
        let root = TempPath::new("ferro-diag-cf", "");
        demo::generate(&root, false).unwrap();
        let sentinel = "SENTINEL_CF_KEY_$2a$10$abcdefghijklmnopqrstuv";
        let cfg_path = root.join("config.toml");
        let existing_cfg = std::fs::read_to_string(&cfg_path).unwrap_or_default();
        std::fs::write(&cfg_path, format!("curseforge_api_key = '{sentinel}'\n{existing_cfg}")).unwrap();

        let log_path = root.join("instances").join("crash-test").join("minecraft").join("logs").join("latest.log");
        let mut latest = std::fs::read_to_string(&log_path).unwrap();
        latest.push_str(&format!("\n[12:05:00] [main/INFO]: x-api-key: {sentinel}\n[12:05:01] [main/INFO]: key={sentinel} done\n"));
        std::fs::write(&log_path, latest).unwrap();

        let host = crate::api::Host::new(Some(root.to_path_buf()), Box::new(|| {})).unwrap();
        let req = host.send(&serde_json::json!({
            "op": "collect_diagnostics",
            "instance": "crash-test",
            "extra_errors": [format!("CurseForge refused key {sentinel}")],
        }).to_string());
        let diag = wait_for_event(&host, req);
        assert_eq!(diag["type"], "diagnostics", "{diag}");
        assert!(!diag.to_string().contains("SENTINEL_CF_KEY"), "CurseForge key leaked in preview: {diag}");

        let snapshot_id = diag["snapshot_id"].as_str().expect("snapshot_id present").to_string();
        let bundle = root.join("cf-out.zip");
        let save_req = host.send(&serde_json::json!({
            "op": "save_diagnostics_bundle",
            "snapshot_id": snapshot_id,
            "path": bundle,
            "title": "CurseForge bug",
            "description": "Install failed",
        }).to_string());
        let saved = wait_for_event(&host, save_req);
        assert_eq!(saved["type"], "diagnostics_saved", "{saved}");
        for (name, content) in &read_zip_entries(&bundle) {
            assert!(!content.contains("SENTINEL_CF_KEY"), "CurseForge key leaked in `{name}`:\n{content}");
        }
        drop(host);
    }

    #[test]
    fn regression_issue_url_caps_huge_title_and_error_log_caps_entry_size() {
        let huge_ascii_title = "A".repeat(5_000);
        let res = build_issue_url_from_parts(&huge_ascii_title, "Short body", "Short body");
        assert!(res.truncated);
        assert!(res.url.len() <= MAX_ISSUE_URL_LEN, "len={}", res.url.len());

        let huge_utf8_title = "🔥".repeat(2_000);
        let res_utf8 = build_issue_url_from_parts(&huge_utf8_title, &"B".repeat(9_000), &"C".repeat(9_000));
        assert!(res_utf8.truncated);
        assert!(res_utf8.url.len() <= MAX_ISSUE_URL_LEN, "len={}", res_utf8.url.len());

        let err_log = ErrorLog::default();
        err_log.record("s".repeat(500), "m".repeat(10_000));
        let snap = err_log.snapshot();
        assert_eq!(snap.len(), 1);
        assert!(snap[0].source.len() <= MAX_ERROR_SOURCE_BYTES);
        assert!(snap[0].message.len() <= MAX_ERROR_MESSAGE_BYTES);
        assert!(snap[0].message.ends_with("..."));
    }

    #[test]
    fn host_collect_and_save_exports_exact_previewed_snapshot_and_builds_url() {
        let root = TempPath::new("ferro-diag-host", "");
        demo::generate(&root, false).unwrap();
        // Plant an obvious sentinel in accounts.dat to prove diagnostics never reads it.
        std::fs::write(root.join("accounts.dat"), b"SENTINEL_ACCOUNTS_SECRET_DO_NOT_LEAK").unwrap();

        let host = crate::api::Host::new(Some(root.to_path_buf()), Box::new(|| {})).unwrap();
        let req = host.send(r#"{"op":"collect_diagnostics","instance":"crash-test","extra_errors":["Crash Test stopped (exit code 1)"]}"#);
        let diag = wait_for_event(&host, req);
        assert_eq!(diag["type"], "diagnostics", "{diag}");
        assert_eq!(diag["instance"], "crash-test");
        assert_eq!(diag["has_crash_report"], true);
        let snapshot_id = diag["snapshot_id"].as_str().expect("snapshot_id present").to_string();
        let extras = diag["bundle_extras"].as_array().expect("bundle_extras present");
        assert!(extras.iter().any(|p| p["path"] == "summary.json"), "{extras:?}");
        assert!(extras.iter().any(|p| p["path"] == "logs/latest.log"), "{extras:?}");
        let raw_diag = diag.to_string();
        assert!(!raw_diag.contains("SENTINEL_ACCOUNTS_SECRET_DO_NOT_LEAK"));
        assert!(raw_diag.contains("Rendering overlay") || raw_diag.contains("Loom API"), "{raw_diag}");

        // Mutate the log on disk AFTER preview collection; saving must export the reviewed snapshot, not the new log.
        let latest_path = root.join("instances").join("crash-test").join("minecraft").join("logs").join("latest.log");
        let mut latest = std::fs::read_to_string(&latest_path).unwrap();
        latest.push_str("\n[19:00:00] [main/INFO]: MUTATED_AFTER_PREVIEW_MARKER\n");
        std::fs::write(&latest_path, latest).unwrap();

        let bundle = root.join("diag-out.zip");
        let save_cmd = serde_json::json!({
            "op": "save_diagnostics_bundle",
            "snapshot_id": snapshot_id,
            "path": bundle,
            "title": "Edited user title",
            "description": "Edited user description with repro steps.",
        });
        let save_req = host.send(&save_cmd.to_string());
        let saved = wait_for_event(&host, save_req);
        assert_eq!(saved["type"], "diagnostics_saved", "{saved}");
        assert!(saved["bytes"].as_u64().unwrap_or(0) > 0);
        assert!(bundle.is_file());

        let entries = read_zip_entries(&bundle);
        assert!(entries["report.md"].starts_with("# Edited user title\n"), "{}", entries["report.md"]);
        assert!(entries["report.md"].contains("Edited user description with repro steps."), "{}", entries["report.md"]);
        for (name, text) in &entries {
            assert!(!text.contains("SENTINEL_ACCOUNTS_SECRET_DO_NOT_LEAK"), "leaked accounts.dat in {name}");
            assert!(!text.contains("MUTATED_AFTER_PREVIEW_MARKER"), "bundle re-collected instead of exporting snapshot in {name}");
        }
        // Every extra part shown in the UI preview must match the saved zip byte-for-byte.
        for part in extras {
            let path = part["path"].as_str().unwrap();
            let content = part["content"].as_str().unwrap();
            assert_eq!(entries.get(path).map(String::as_str), Some(content), "mismatch on bundled part `{path}`");
        }

        // Core builds the bounded GitCafe issue URL from the same snapshot, capping huge titles too.
        let url_req = host.send(&serde_json::json!({
            "op": "build_diagnostics_issue_url",
            "snapshot_id": snapshot_id,
            "title": "T".repeat(4_000),
            "description": "Edited user description with repro steps.",
        }).to_string());
        let url_ev = wait_for_event(&host, url_req);
        assert_eq!(url_ev["type"], "diagnostics_issue_url", "{url_ev}");
        let url = url_ev["url"].as_str().unwrap();
        assert!(url.starts_with(ISSUE_NEW_URL), "{url}");
        assert!(url.len() <= MAX_ISSUE_URL_LEN, "url len={}", url.len());
        assert_eq!(url_ev["truncated"], true);
        assert!(url_ev["body"].as_str().unwrap().contains("Edited user description with repro steps."));

        drop(host);
    }

    #[test]
    fn regression_bearer_escaped_whitespace() {
        let log = concat!(
            "{\"message\":\"Authorization: Bearer\\tSENTINEL\"}\n",
            "{\"message\": \"Authorization: Bearer\\tSENTINEL_JSON_BEARER_906\"}\n",
            "Authorization: Bearer\\tSENTINEL_ESCAPED_BEARER_74819\n",
            "{\"message\":\"Authorization: Bearer\\r\\nSENTINEL_CRLF_BEARER\"}\n",
            "{\"message\":\"Authorization: Bearer\\nSENTINEL_LF_BEARER\"}\n",
            "{\"message\":\"Authorization: Bearer\\u0020SENTINEL_U0020_BEARER\"}\n",
            "{\"message\":\"Authorization: Bearer\\u0009SENTINEL_U0009_BEARER\"}\n",
            "{\"message\":\"Authorization: Basic\\tYWRtaW46U0VOVElORUxfQkFTSUNfOTk=\"}\n",
            "{\"message\":\"Authorization: Token\\tSENTINEL_CUSTOM_SCHEME_TAB\"}\n",
            "{\"outer\":\"{\\\"message\\\":\\\"Authorization: Bearer\\\\tSENTINEL_NESTED_JSON_TAB\\\"}\"}\n",
            "{\"message\":\"Authorization: Bearer\\tSENTINEL_KEEP_AFTER\\n[12:00:00] [main/INFO]: Starting Minecraft 1.21.4\"}\n",
            "{\"message\":\"Authorization: Bearer\\u0020SENTINEL_KEEP_FIELD\",\"mod\":\"sodium 0.6.5\"}\n",
            "[12:00:00] [main/INFO]: Starting Minecraft 1.21.4\n",
            "{\"mod\":\"sodium 0.6.5\"}\n",
        );
        let redactor = Redactor::new(vec![], vec![]);
        let entries = collect_and_assert_bundle_redacts(
            log,
            vec![],
            &redactor,
            &[
                "SENTINEL",
                "SENTINEL_JSON_BEARER_906",
                "SENTINEL_ESCAPED_BEARER_74819",
                "SENTINEL_CRLF_BEARER",
                "SENTINEL_LF_BEARER",
                "SENTINEL_U0020_BEARER",
                "SENTINEL_U0009_BEARER",
                "YWRtaW46U0VOVElORUxfQkFTSUNfOTk=",
                "SENTINEL_CUSTOM_SCHEME_TAB",
                "SENTINEL_NESTED_JSON_TAB",
                "SENTINEL_KEEP_AFTER",
                "SENTINEL_KEEP_FIELD",
            ],
        );
        let latest = &entries["logs/latest.log"];
        assert!(latest.contains("Starting Minecraft 1.21.4"), "{latest}");
        assert!(latest.contains("\"mod\":\"sodium 0.6.5\""), "{latest}");
        assert_eq!(redactor.redact(latest), *latest, "redaction must be idempotent");
    }

    #[test]
    fn regression_analysis_does_not_leak_multiline_secrets() {
        let redactor = Redactor::new(vec![], vec![]);

        let secret_only = concat!(
            "token = \"\"\"\n",
            "Suspected Mods: SENTINEL\n",
            "\"\"\"\n",
            "token = \"\"\"\n",
            "Suspected Mods: SENTINEL_ANALYSIS_906\n",
            "\"\"\"\n",
            "Description: Rendering overlay\n",
            "password = \"\"\"\n",
            "java.lang.IllegalStateException: SENTINEL_ANALYSIS_EXCEPTION_906\n",
            "\"\"\"\n",
        );
        let (report_only, _) = collect_bundle_with_options(
            "AnalysisSecretOnly",
            "crash-2026-12-06_12.00.00-client.txt",
            secret_only,
            vec![],
            &redactor,
            &["SENTINEL", "SENTINEL_ANALYSIS_906", "SENTINEL_ANALYSIS_EXCEPTION_906"],
            &[],
        );
        assert!(report_only.analysis.is_empty(), "suppressed multiline secrets must not produce analysis findings: {:?}", report_only.analysis);

        let mixed = concat!(
            "token = \"\"\"\n",
            "Suspected Mods: SENTINEL\n",
            "\"\"\"\n",
            "---- Minecraft Crash Report ----\n",
            "Description: Ticking entity\n\n",
            "java.lang.NullPointerException: real crash\n",
            "\tat net.minecraft.world.World.tick(World.java:100)\n",
            "Suspected Mods: Ore Glow (ore-glow)\n",
        );
        let (report_mixed, entries_mixed) = collect_bundle_with_options(
            "AnalysisMixed",
            "crash-2026-12-06_12.00.01-client.txt",
            mixed,
            vec![],
            &redactor,
            &["SENTINEL"],
            &[],
        );
        assert!(
            report_mixed.analysis.iter().any(|f| f.kind == "suspected" && f.title.contains("Ore Glow")),
            "legitimate suspected mod finding must survive: {:?}",
            report_mixed.analysis
        );
        assert!(
            report_mixed.analysis.iter().any(|f| f.kind == "crash" && f.detail.contains("java.lang.NullPointerException: real crash")),
            "legitimate crash finding must survive: {:?}",
            report_mixed.analysis
        );
        assert!(entries_mixed["logs/latest.log"].contains("at net.minecraft.world.World.tick(World.java:100)"));
        assert!(entries_mixed["report.md"].contains("Suspected mod: Ore Glow (ore-glow)"));
        assert!(entries_mixed["summary.json"].contains("Ore Glow (ore-glow)"));
    }

    #[test]
    fn regression_blank_lines_keep_expecting_value_state() {
        let redactor = Redactor::new(vec![], vec![]);

        let log = concat!(
            "{\"access_token\":\n\n\"SENTINEL\"}\n",
            "{\"access_token\":\n\n\"SENTINEL_BLANK_VALUE_906\"}\n",
            "{\"refresh_token\":\r\n\r\n\"SENTINEL_CRLF_BLANK\"}\r\n",
            "{\"client_secret\":\n   \t  \r\n\"SENTINEL_WS_BLANK\"}\n",
            "{\"credentials\":\n\n{\n  \"nested\": \"SENTINEL_OBJ_AFTER_BLANK\"\n}}\n",
            "{\"token\":\n\t\n[\n  \"SENTINEL_ARR_AFTER_BLANK\"\n]}\n",
            "[12:00:10] [main/INFO]: Loaded Minecraft 1.21.4 with Fabric 0.16.10\n",
        );
        let entries = collect_and_assert_bundle_redacts(
            log,
            vec![],
            &redactor,
            &[
                "SENTINEL",
                "SENTINEL_BLANK_VALUE_906",
                "SENTINEL_CRLF_BLANK",
                "SENTINEL_WS_BLANK",
                "SENTINEL_OBJ_AFTER_BLANK",
                "SENTINEL_ARR_AFTER_BLANK",
            ],
        );
        assert!(entries["logs/latest.log"].contains("Loaded Minecraft 1.21.4 with Fabric 0.16.10"));

        let mut huge = String::with_capacity(5 * 1024 * 1024);
        let pad = "P".repeat(500);
        for i in 0..9_000 {
            huge.push_str(&format!("[12:00:00] [main/INFO]: filler {i:05} {pad}\n"));
        }
        huge.push_str("{\"access_token\":\r\n  \t \r\n\"SENTINEL_OVER4M_BLANK\"}\r\n");
        huge.push_str("[12:05:00] [main/INFO]: Healthy tail after 4 MiB\n");
        assert!(huge.len() > 4 * 1024 * 1024);

        let huge_entries = collect_and_assert_bundle_redacts(&huge, vec![], &redactor, &["SENTINEL_OVER4M_BLANK"]);
        assert!(huge_entries["logs/latest.log"].contains("Healthy tail after 4 MiB"));
    }

    #[test]
    fn regression_toml_single_and_triple_quoted_containers() {
        let log = concat!(
            "credentials = { value = '}SENTINEL' }\n",
            "credentials = { value = '}SENTINEL_TOML_TABLE_906' }\n",
            "token = [']SENTINEL_TOML_ARRAY_906']\n",
            "credentials = [\n",
            "']SENTINEL_TOML_MULTI_ARRAY_906'\n",
            "]\n",
            "credentials = { path = 'C:\\', secret = '}SENTINEL_TOML_TRAILING_BS' }\n",
            "credentials = { value = \"\"\"}SENTINEL_INLINE_TRIPLE_DQ\"\"\" }\n",
            "token = [''']SENTINEL_INLINE_TRIPLE_SQ''']\n",
            "secret = [\n",
            "  \"\"\"\n",
            "  ]SENTINEL_ML_TRIPLE_DQ\n",
            "  \"\"\",\n",
            "  '''\n",
            "  ]SENTINEL_ML_TRIPLE_SQ\n",
            "  '''\n",
            "]\n",
            "[12:00:10] [main/INFO]: Loaded mod sodium 0.6.5 on Minecraft 1.21.4\n",
        );
        let redactor = Redactor::new(vec![], vec![]);
        let entries = collect_and_assert_bundle_redacts(
            log,
            vec![],
            &redactor,
            &[
                "SENTINEL",
                "SENTINEL_TOML_TABLE_906",
                "SENTINEL_TOML_ARRAY_906",
                "SENTINEL_TOML_MULTI_ARRAY_906",
                "SENTINEL_TOML_TRAILING_BS",
                "SENTINEL_INLINE_TRIPLE_DQ",
                "SENTINEL_INLINE_TRIPLE_SQ",
                "SENTINEL_ML_TRIPLE_DQ",
                "SENTINEL_ML_TRIPLE_SQ",
            ],
        );
        let latest = &entries["logs/latest.log"];
        assert!(latest.contains("Loaded mod sodium 0.6.5 on Minecraft 1.21.4"), "{latest}");
    }

    #[test]
    fn regression_unicode_username_case_insensitive() {
        let redactor = Redactor::with_details(
            vec![r"C:\Users\Élodie".into()],
            vec!["Élodie".into()],
            vec![],
            vec![],
        );
        let log = concat!(
            "[12:00:01] [main/INFO]: User élodie logged in\n",
            "[12:00:02] [main/INFO]: User ÉLODIE logged in\n",
            "[12:00:03] [main/INFO]: User Élodie logged in\n",
            "[12:00:04] [main/INFO]: Path C:\\Users\\élodie\\AppData\\Roaming\\ferro\n",
            "[12:00:05] [main/INFO]: Encoded https://example.com/u/%C3%A9lodie\n",
            "[12:00:06] [main/INFO]: Loaded mod Fabric API 0.110.0 on Minecraft 1.21.4\n",
        );
        let (_, entries) = collect_bundle_with_options(
            "UnicodeUserTest",
            "crash-2026-12-06_12.00.00-client.txt",
            log,
            vec![],
            &redactor,
            &["%C3%A9lodie", "%c3%a9lodie"],
            &["Élodie", "élodie"],
        );
        let latest = &entries["logs/latest.log"];
        assert!(latest.contains("User <redacted-user> logged in"), "{latest}");
        assert!(latest.contains("Loaded mod Fabric API 0.110.0 on Minecraft 1.21.4"), "{latest}");
    }

    #[test]
    fn regression_unterminated_multiline_secret_notice() {
        let redactor = Redactor::new(vec![], vec![]);

        let unclosed_toml = concat!(
            "[12:00:00] [main/INFO]: Before unclosed secret\n",
            "token = \"\"\"\n",
            "SENTINEL_UNCLOSED_TOML_1\n",
            "SENTINEL_UNCLOSED_TOML_2\n",
        );
        let entries_toml = collect_and_assert_bundle_redacts(
            unclosed_toml,
            vec![],
            &redactor,
            &["SENTINEL_UNCLOSED_TOML_1", "SENTINEL_UNCLOSED_TOML_2"],
        );
        let latest_toml = &entries_toml["logs/latest.log"];
        assert!(latest_toml.contains("Before unclosed secret"), "{latest_toml}");
        assert!(latest_toml.contains("[2 lines redacted: unterminated secret value]"), "{latest_toml}");
        assert!(entries_toml["report.md"].contains("[2 lines redacted: unterminated secret value]"));
        assert!(entries_toml["summary.json"].contains("[2 lines redacted: unterminated secret value]"));
        assert_eq!(redactor.redact(latest_toml), *latest_toml, "unterminated notice must be idempotent");

        let unclosed_obj = concat!(
            "{\"token\": {\n",
            "  \"k\": \"SENTINEL_UNCLOSED_OBJ\"\n",
        );
        let entries_obj = collect_and_assert_bundle_redacts(
            unclosed_obj,
            vec![],
            &redactor,
            &["SENTINEL_UNCLOSED_OBJ"],
        );
        assert!(
            entries_obj["logs/latest.log"].contains("[1 line redacted: unterminated secret value]"),
            "{}",
            entries_obj["logs/latest.log"]
        );

        let unclosed_pem = concat!(
            "-----BEGIN RSA PRIVATE KEY-----\n",
            "SENTINEL_UNCLOSED_PEM_1\n",
            "SENTINEL_UNCLOSED_PEM_2\n",
            "SENTINEL_UNCLOSED_PEM_3\n",
        );
        let entries_pem = collect_and_assert_bundle_redacts(
            unclosed_pem,
            vec![],
            &redactor,
            &["SENTINEL_UNCLOSED_PEM_1", "SENTINEL_UNCLOSED_PEM_2", "SENTINEL_UNCLOSED_PEM_3"],
        );
        assert!(
            entries_pem["logs/latest.log"].contains("[3 lines redacted: unterminated secret value]"),
            "{}",
            entries_pem["logs/latest.log"]
        );
    }

    #[test]
    fn regression_round4_toml_literal_backslash_and_comment_bracket() {
        let redactor = Redactor::new(vec![], vec![]);
        let log = concat!(
            "credentials = { x = 'ends\\', y = \"'}SENTINEL_LITERAL_BACKSLASH_MIXED\" }\n",
            "credentials = [\n",
            "# ]\n",
            "'SENTINEL_COMMENT_BRACKET'\n",
            "]\n",
            "credentials = {\n",
            "  x = 'ends\\', y = \"'}\",\n",
            "  z = 'SENTINEL_MULTILINE_LITERAL_BACKSLASH'\n",
            "}\n",
            "SAFE_AFTER_TOML_CASES\n",
        );
        let entries = collect_and_assert_bundle_redacts(
            log,
            vec![],
            &redactor,
            &[
                "SENTINEL_LITERAL_BACKSLASH_MIXED",
                "SENTINEL_COMMENT_BRACKET",
                "SENTINEL_MULTILINE_LITERAL_BACKSLASH",
            ],
        );
        let latest = &entries["logs/latest.log"];
        assert!(latest.contains("credentials: <redacted>"), "{latest}");
        assert!(latest.contains("[3 lines redacted]"), "{latest}");
        assert!(latest.contains("SAFE_AFTER_TOML_CASES"), "{latest}");
    }

    #[test]
    fn regression_round4_escaped_newlines_tabs_formfeeds_and_nested_auth_schemes() {
        let redactor = Redactor::new(vec![], vec![]);
        // Exact Python json.dumps equivalents (depths 1, 2, 3) for escaped newlines, CRLF, tabs, form feeds,
        // and standalone Bearer / Basic / XBL3.0 schemes at arbitrary nesting depths.
        let inner_nl = "{\"access_token\":\n\"SENTINEL_KV_NL_D1\"}";
        let kv_nl_d1 = serde_json::json!({ "payload": inner_nl }).to_string();
        let inner_nl2 = "{\"access_token\":\n\"SENTINEL_KV_NL_D2\"}";
        let kv_nl_d2 = serde_json::json!({ "payload": serde_json::json!({ "payload": inner_nl2 }).to_string() }).to_string();
        let inner_crlf = "{\"access_token\":\r\n\"SENTINEL_KV_CRLF\"}";
        let kv_crlf_d2 = serde_json::json!({ "payload": serde_json::json!({ "payload": inner_crlf }).to_string() }).to_string();
        let inner_tab = "{\"access_token\":\t\"SENTINEL_KV_TAB_D2\"}";
        let kv_tab_d2 = serde_json::json!({ "payload": serde_json::json!({ "payload": inner_tab }).to_string() }).to_string();
        let inner_ff = "{\"access_token\":\u{000C}\"SENTINEL_KV_FF_D2\"}";
        let kv_ff_d2 = serde_json::json!({ "payload": serde_json::json!({ "payload": inner_ff }).to_string() }).to_string();
        let kv_dbl_tab = serde_json::json!({ "payload": r#"{"access_token":\t"SENTINEL_KV_DBL_TAB"}"# }).to_string();
        let kv_dbl_ff = serde_json::json!({ "payload": r#"{"access_token":\f"SENTINEL_KV_DBL_FF"}"# }).to_string();

        let nest = |s: &str, depth: usize| -> String {
            let mut cur = s.to_string();
            for _ in 0..depth {
                cur = serde_json::json!({ "message": cur }).to_string();
            }
            cur
        };
        let bearer_d2 = nest(r"Bearer\tSENTINEL_NESTED_BEARER_D2", 2);
        let bearer_d3 = nest(r"Bearer\tSENTINEL_NESTED_BEARER_D3", 3);
        let basic_d2 = nest(r"Basic\tSENTINEL_NESTED_BASIC_D2", 2);
        let basic_d3 = nest(r"Basic\tYWRtaW46U0VOVElORUxfQkFTSUNfRDM=", 3);
        let xbl_d2 = nest(r"XBL3.0 x=123;\tSENTINEL_NESTED_XBL_D2", 2);
        let xbl_d3 = nest(r"XBL3.0 x=456;\tSENTINEL_NESTED_XBL_D3", 3);

        let log = format!(
            "{kv_nl_d1}\n{kv_nl_d2}\n{kv_crlf_d2}\n{kv_tab_d2}\n{kv_ff_d2}\n{kv_dbl_tab}\n{kv_dbl_ff}\n\
             {bearer_d2}\n{bearer_d3}\n{basic_d2}\n{basic_d3}\n{xbl_d2}\n{xbl_d3}\n\
             clientToken = \"SENTINEL_CLIENT_TOKEN\"\n\
             xuid: SENTINEL_XUID_12345\n\
             Basic lighting enabled for Sodium 0.7.0\n\
             SAFE_AFTER_ESCAPED_CASES\n"
        );
        let entries = collect_and_assert_bundle_redacts(
            &log,
            vec![],
            &redactor,
            &[
                "SENTINEL_KV_NL_D1",
                "SENTINEL_KV_NL_D2",
                "SENTINEL_KV_CRLF",
                "SENTINEL_KV_TAB_D2",
                "SENTINEL_KV_FF_D2",
                "SENTINEL_KV_DBL_TAB",
                "SENTINEL_KV_DBL_FF",
                "SENTINEL_NESTED_BEARER_D2",
                "SENTINEL_NESTED_BEARER_D3",
                "SENTINEL_NESTED_BASIC_D2",
                "YWRtaW46U0VOVElORUxfQkFTSUNfRDM=",
                "SENTINEL_NESTED_XBL_D2",
                "SENTINEL_NESTED_XBL_D3",
                "SENTINEL_CLIENT_TOKEN",
                "SENTINEL_XUID_12345",
            ],
        );
        let latest = &entries["logs/latest.log"];
        assert!(latest.contains("Basic lighting enabled for Sodium 0.7.0"), "normal Basic prose must survive:\n{latest}");
        assert!(latest.contains("SAFE_AFTER_ESCAPED_CASES"), "{latest}");
    }

    #[test]
    fn regression_round4_unicode_usernames_and_double_escaped_bare_username() {
        // Greek uppercase ΣΟΦΟΣ (contextual final-sigma mismatch in round 4) + Élodie/élodie + tricky Unicode case folds.
        for name in ["\u{03A3}\u{039F}\u{03A6}\u{039F}\u{03A3}", "\u{00C9}lodie", "\u{0130}brahim", "A\u{0130}Bxyz", "\u{212A}elvin", "\u{03A3}\u{03BF}\u{03C6}\u{03BF}\u{03C2}"] {
            let lower = name.to_lowercase();
            let upper = name.to_uppercase();
            let redactor = Redactor::with_details(
                vec![format!("C:\\Users\\{name}")],
                vec![name.to_string()],
                vec![],
                vec![],
            );
            let log = format!(
                "User {name} logged in\n\
                 User {lower} logged in\n\
                 User {upper} logged in\n\
                 Path C:\\Users\\{name}\\Desktop\n\
                 Path C:\\Users\\{lower}\\Desktop\n\
                 Neighbor \u{1F600}\u{6F22}\u{5B57}\u{0130}i\u{0307}\u{1F600}\n\
                 Loaded mod Sodium 0.7.0\n"
            );
            let (_, entries) = collect_bundle_with_options(
                "UnicodeRound4",
                "crash-2026-12-06_12.00.00-client.txt",
                &log,
                vec![],
                &redactor,
                &[name, &lower, &upper],
                &[name, &lower, &upper],
            );
            let latest = &entries["logs/latest.log"];
            assert!(latest.contains("User <redacted-user> logged in"), "failed for {name}:\n{latest}");
            assert!(latest.contains("Loaded mod Sodium 0.7.0"), "failed for {name}:\n{latest}");
        }

        // Double-escaped and deeper-escaped word boundaries + unlocatable \uXXXX inside username (fail closed).
        let bare = Redactor::with_details(
            vec![r"C:\Users\SentinelBareUser".into()],
            vec!["SentinelBareUser".into()],
            vec![],
            vec![],
        );
        let d0 = r"Logged in\tSentinelBareUser".to_string();
        let d1 = serde_json::json!({ "message": d0 }).to_string();
        let d2 = serde_json::json!({ "message": d1 }).to_string();
        let d3 = serde_json::json!({ "message": d2 }).to_string();
        let inside_u = r#"{"message":"User Sentinel\u0042areUser joined"}"#.to_string();
        let log = format!("{d0}\n{d1}\n{d2}\n{d3}\n{inside_u}\nSAFE_AFTER_USER\n");
        let (_, entries) = collect_bundle_with_options(
            "EscapedBareUser",
            "crash-2026-12-06_12.00.00-client.txt",
            &log,
            vec![],
            &bare,
            &["SentinelBareUser"],
            &["SentinelBareUser"],
        );
        let latest = &entries["logs/latest.log"];
        assert!(latest.contains("<line redacted: username>"), "unlocatable escaped username must fail closed:\n{latest}");
        assert!(latest.contains("SAFE_AFTER_USER"), "{latest}");
    }

    #[test]
    fn regression_round4_authorization_preview_export_idempotence_and_multiline_cap() {
        let redactor = Redactor::new(vec![], vec![]);
        let log = concat!(
            "Authorization: Bearer ABCDEF0123456789\n",
            "Sodium 0.7.0\n",
            "Fabric API 0.145.0\n",
            "SAFE_AFTER\n",
        );
        // collect_bundle_with_options asserts preview == export byte-for-byte and redact(x) == x for every file.
        let entries = collect_and_assert_bundle_redacts(log, vec![], &redactor, &["ABCDEF0123456789"]);
        let latest = &entries["logs/latest.log"];
        assert_eq!(latest, "Authorization: <redacted>\nSodium 0.7.0\nFabric API 0.145.0\nSAFE_AFTER");
        let summary_val: serde_json::Value = serde_json::from_str(&entries["summary.json"]).unwrap();
        assert_eq!(summary_val["latest_log"]["content"].as_str(), Some(latest.as_str()));

        // Multiline secret exceeding MAX_MULTILINE_SECRET_LINES redacts the rest of the file with a notice.
        let mut huge = String::from("credentials = [\n");
        for i in 0..(MAX_MULTILINE_SECRET_LINES + 50) {
            huge.push_str(&format!("  'SENTINEL_CAP_{i:05}',\n"));
        }
        huge.push_str("]\nTRAILING_LINE_AFTER_CAP\n");
        let cap_out = redactor.redact(&huge);
        assert!(!cap_out.contains("SENTINEL_CAP_"));
        assert!(!cap_out.contains("TRAILING_LINE_AFTER_CAP"), "rest of file must be redacted after cap:\n{cap_out}");
        assert!(cap_out.contains("exceeded multiline limit"), "{cap_out}");
        assert_eq!(redactor.redact(&cap_out), cap_out, "cap notice must be idempotent");

        // Key followed only by whitespace (newline before `:`), serialized newline before `:`,
        // and direct-connect server hostname containing `secret` must not leak.
        let key_ws_serialized = serde_json::json!({ "payload": "{\"access_token\"\n: \"SENTINEL_KEY_NL_COLON\"}" }).to_string();
        let dangling_log = format!(
            "{{\n  \"access_token\"\n  : \"SENTINEL_SPLIT_BEFORE_COLON\"\n}}\n\
             {{\n  \"credentials\"\n  :\n  {{\n    \"k\": \"SENTINEL_SPLIT_COLON_OBJ\"\n  }}\n}}\n\
             {key_ws_serialized}\n\
             [12:00:00] [Render thread/INFO]: Connecting to secret-direct-smp.example.org:25565\n\
             SAFE_AFTER_DANGLING\n"
        );
        let dangling_entries = collect_and_assert_bundle_redacts(
            &dangling_log,
            vec![],
            &redactor,
            &[
                "SENTINEL_SPLIT_BEFORE_COLON",
                "SENTINEL_SPLIT_COLON_OBJ",
                "SENTINEL_KEY_NL_COLON",
                "secret-direct-smp.example.org",
            ],
        );
        assert!(
            dangling_entries["logs/latest.log"].contains("SAFE_AFTER_DANGLING"),
            "SAFE_AFTER_DANGLING must survive dangling-key redaction:\n{}",
            dangling_entries["logs/latest.log"]
        );
    }

    #[test]
    fn perf_linear_time_on_400kb_toml_literal_backslash_array() {
        let redactor = Redactor::new(vec![], vec![]);
        // 80,000 entries of `'\'` separated by `, ` is ~400 KB.
        let count = 80_000;
        let mut payload = String::with_capacity(count * 5 + 64);
        payload.push_str("credentials = [");
        for i in 0..count {
            if i > 0 {
                payload.push_str(", ");
            }
            payload.push_str("'\\'");
        }
        payload.push_str("]\nSAFE_AFTER_400KB\n");
        assert!(payload.len() >= 400_000, "len={}", payload.len());

        let start = std::time::Instant::now();
        let out = redactor.redact(&payload);
        let elapsed = start.elapsed();

        assert_eq!(out, "credentials: <redacted>\nSAFE_AFTER_400KB\n");
        assert_eq!(redactor.redact(&out), out);
        // Must be well under 1 s even in debug builds (and single-digit ms in release).
        let budget = if cfg!(debug_assertions) {
            std::time::Duration::from_secs(2)
        } else {
            std::time::Duration::from_millis(250)
        };
        assert!(elapsed < budget, "400 KB TOML literal array took {elapsed:?}, expected linear time < {budget:?}");
    }

    #[test]
    fn regression_round5_p1_dangling_key_and_quoted_assignment_values() {
        let redactor = Redactor::new(vec![], vec![]);
        let log = concat!(
            "password = \"PASSWORD_SENTINEL_X\"\n",
            "client_secret = \"\"\"\n",
            "MULTILINE_SENTINEL_1234567890\n",
            "\"\"\"\n",
            "SAFE_AFTER_1\n",
            "grant_type = \"refresh_token\"\n",
            "api_key = '''\n",
            "SENTINEL_GRANT_955\n",
            "'''\n",
            "SAFE_AFTER_2\n",
            "Session:\n",
            "secret = '''\n",
            "SENTINEL_HEADTRIPLE_955\n",
            "'''\n",
            "SAFE_AFTER_3\n",
            "auth:\n",
            "  token: [\n",
            "    SENTINEL_HEADCONT_955\n",
            "  ]\n",
            "SAFE_AFTER_4\n",
            "auth:\n",
            "-----BEGIN PRIVATE KEY-----\n",
            "SENTINEL_HEADPEM_955\n",
            "-----END PRIVATE KEY-----\n",
            "SAFE_AFTER_5\n",
            "{\"token_type\": \"Bearer\",\n",
            "\"x\": 1}\n",
            "token = \"\"\"\n",
            "SENTINEL_QWV_955\n",
            "\"\"\"\n",
            "SAFE_AFTER_6\n",
        );
        let entries = collect_and_assert_bundle_redacts(
            log,
            vec![],
            &redactor,
            &[
                "PASSWORD_SENTINEL_X",
                "MULTILINE_SENTINEL_1234567890",
                "SENTINEL_GRANT_955",
                "SENTINEL_HEADTRIPLE_955",
                "SENTINEL_HEADCONT_955",
                "SENTINEL_HEADPEM_955",
                "SENTINEL_QWV_955",
            ],
        );
        let latest = &entries["logs/latest.log"];
        for marker in [
            "SAFE_AFTER_1",
            "SAFE_AFTER_2",
            "SAFE_AFTER_3",
            "SAFE_AFTER_4",
            "SAFE_AFTER_5",
            "SAFE_AFTER_6",
        ] {
            assert!(latest.contains(marker), "missing {marker} in:\n{latest}");
        }
        assert!(latest.contains("grant_type = \"refresh_token\""), "non-secret grant_type should survive:\n{latest}");
    }

    #[test]
    fn regression_round5_p2_keys_formats_yaml_jsonc_and_split_keys() {
        let redactor = Redactor::new(vec![], vec![]);
        let log = concat!(
            "pass=SENTINEL_PASS_955\n",
            "jwt: SENTINEL_JWT_955\n",
            "otp: SENTINEL_OTP_955\n",
            "signature=SENTINEL_SIGNATURE_955\n",
            "https://blob.core.windows.net/c/f?sv=2020&sig=SENTINEL_URLSIG_955&se=2030\n",
            "Redirect https://login.live.com/oauth20_desktop.srf?code=SENTINEL_URLCODE_955&lc=1033\n",
            "https://example.com/cb#state=1&code=SENTINEL_FRAGCODE_955\n",
            "access_key = SENTINEL_ACCESSKEY_955\n",
            "{\"accessKey\": \"SENTINEL_ACCESSKEYCAMEL_955\"}\n",
            "signing_key = SENTINEL_SIGNINGKEY_SNAKE_955\n",
            "signingKey: SENTINEL_SIGNINGKEY_955\n",
            "encryption_key=SENTINEL_ENCKEY_955\n",
            "DefaultEndpointsProtocol=https;AccountName=x;AccountKey=SENTINEL_ACCOUNTKEY_955;\n",
            "private_key = SENTINEL_PRIVKEY_955\n",
            "secret_key = SENTINEL_SECRETKEY_955\n",
            "<password>SENTINEL_XMLPASS_955</password>\n",
            "<api_key>\nSENTINEL_XML_MULTILINE_955\n</api_key>\n",
            "[\"-password\", \"SENTINEL_SINGLEDASH_955\"]\n",
            "--password SENTINEL_DOUBLEDASH_955\n",
            "password SENTINEL_SPACESEP_955\n",
            "[12:00:00] [main/INFO]: password SENTINEL_LOG_SPACESEP_955\n",
            "password => SENTINEL_ARROW_955\n",
            "password: |\n",
            "  SENTINEL_YAMLBLOCK_1\n",
            "  SENTINEL_YAMLBLOCK_2\n",
            "SAFE_AFTER_YAML_1\n",
            "token: >-\n",
            "  SENTINEL_YAMLFOLDED_955\n",
            "SAFE_AFTER_YAML_2\n",
            "auth:\n",
            "  secret: |-\n",
            "    SENTINEL_YAML_INDENTED\n",
            "  safe_sibling: keep_yaml_sibling\n",
            "redirect=https%3A%2F%2Fx%2Fcb%3Faccess_token%3DSENTINEL_URLENC_955%26a%3D1\n",
            "{\"credentials\": {\n",
            "  // }\n",
            "  \"v\": \"SENTINEL_CCOMMENT_955\"\n",
            "}}\n",
            "SAFE_AFTER_JSONC_1\n",
            "{\"credentials\": {\n",
            "  /*\n",
            "  }\n",
            "  */\n",
            "  \"v\": \"SENTINEL_BLOCKCOMMENT_955\"\n",
            "}}\n",
            "SAFE_AFTER_JSONC_2\n",
            "{\"access_\n",
            "token\": \"SENTINEL_SPLITKEY_955\"}\n",
            "SAFE_AFTER_SPLIT_1\n",
            "{\"pass\n",
            "word\": \"SENTINEL_SPLITKEY2_955\"}\n",
            "SAFE_AFTER_SPLIT_2\n",
            "Exiting with code 1\n",
            "exit_code=0\n",
            "List<Session> activeSessions = new ArrayList<>();\n",
            "Token expired\n",
            "No password required for offline play.\n",
        );
        let entries = collect_and_assert_bundle_redacts(
            log,
            vec![],
            &redactor,
            &[
                "SENTINEL_PASS_955",
                "SENTINEL_JWT_955",
                "SENTINEL_OTP_955",
                "SENTINEL_SIGNATURE_955",
                "SENTINEL_URLSIG_955",
                "SENTINEL_URLCODE_955",
                "SENTINEL_FRAGCODE_955",
                "SENTINEL_ACCESSKEY_955",
                "SENTINEL_ACCESSKEYCAMEL_955",
                "SENTINEL_SIGNINGKEY_SNAKE_955",
                "SENTINEL_SIGNINGKEY_955",
                "SENTINEL_ENCKEY_955",
                "SENTINEL_ACCOUNTKEY_955",
                "SENTINEL_PRIVKEY_955",
                "SENTINEL_SECRETKEY_955",
                "SENTINEL_XMLPASS_955",
                "SENTINEL_XML_MULTILINE_955",
                "SENTINEL_SINGLEDASH_955",
                "SENTINEL_DOUBLEDASH_955",
                "SENTINEL_SPACESEP_955",
                "SENTINEL_LOG_SPACESEP_955",
                "SENTINEL_ARROW_955",
                "SENTINEL_YAMLBLOCK_1",
                "SENTINEL_YAMLBLOCK_2",
                "SENTINEL_YAMLFOLDED_955",
                "SENTINEL_YAML_INDENTED",
                "SENTINEL_URLENC_955",
                "SENTINEL_CCOMMENT_955",
                "SENTINEL_BLOCKCOMMENT_955",
                "SENTINEL_SPLITKEY_955",
                "SENTINEL_SPLITKEY2_955",
            ],
        );
        let latest = &entries["logs/latest.log"];
        for keep in [
            "SAFE_AFTER_YAML_1",
            "SAFE_AFTER_YAML_2",
            "safe_sibling: keep_yaml_sibling",
            "SAFE_AFTER_JSONC_1",
            "SAFE_AFTER_JSONC_2",
            "SAFE_AFTER_SPLIT_1",
            "SAFE_AFTER_SPLIT_2",
            "Exiting with code 1",
            "exit_code=0",
            "List<Session> activeSessions = new ArrayList<>();",
            "Token expired",
            "No password required for offline play.",
        ] {
            assert!(latest.contains(keep), "over-redacted `{keep}` in:\n{latest}");
        }
    }

    #[test]
    fn regression_round5_p2_preserves_diagnostic_stack_frames_exceptions_mod_lists_and_environment() {
        let redactor = Redactor::with_details(
            vec![r"C:\Users\SentinelBareUser".into()],
            vec!["SentinelBareUser".into()],
            vec![],
            vec![],
        );
        let kept_lines = [
            "[12:00:01] [Render thread/INFO]: Environment: Environment[sessionHost=https://sessionserver.mojang.com, servicesHost=https://api.minecraftservices.com, name=PROD]",
            "[12:00:01] [Render thread/INFO]: Environment: Environment[sessionHost=https://sessionserver.mojang.com, name=PROD]",
            "[12:00:01] [Render thread/WARN]: Failed to verify authentication token: 401 Unauthorized",
            "[12:00:01] [Render thread/WARN]: Failed to verify authentication token: 401",
            "com.mojang.authlib.exceptions.InvalidCredentialsException: Invalid token.",
            "Caused by: com.mojang.authlib.exceptions.InvalidCredentialsException: Status: 401",
            "\tat com.mojang.authlib.yggdrasil.YggdrasilMinecraftSessionService.joinServer(YggdrasilMinecraftSessionService.java:107)",
            "\tat net.minecraft.client.session.Session.<init>(Session.java:30)",
            "\tat me.axieum.mcmod.authme.impl.gui.AuthScreen.init(AuthScreen.java:50)",
            "\tat java.base/sun.security.rsa.RSAPrivateCrtKeyImpl.<init>(RSAPrivateCrtKeyImpl.java:90)",
            "\tat org.antlr.v4.runtime.CommonTokenStream.LT(CommonTokenStream.java:85)",
            "\tat net.minecraft.class_310.method_1574(class_310.java:877) ~[client-intermediary.jar:?]",
            "\t... 14 more",
            "com.google.gson.JsonSyntaxException: Unexpected token: } at line 3 column 2",
            "[12:00:02] [main/ERROR]: Failed to load config sodium-options.json: Unexpected token: '}'",
            "[12:00:02] [main/ERROR]: KubeJS: SyntaxError: Unexpected token: identifier (<redacted-path>#4)",
            "\tFabric Mods:",
            "\t\tsecret_rooms: Secret Rooms 6.0.0",
            "\t\tauth_me: Auth Me 8.0.0+1.21.4",
            "\t\tprivate-storage: Private Storage 1.2.0",
            "\t\tcookie-clicker: Cookie Clicker 1.0",
            "-- Mod List --",
            "\t| State | ID | Version | Source |",
            "\t| LCHIJA | secret_rooms | 6.0.0 | secretrooms-6.0.0.jar |",
            "\t- authme 8.0.0+1.21.4",
            "",
            "[12:00:03] [main/INFO]: Session: online mode",
            "Mixin apply for mod authme failed authme.mixins.json:SessionMixin from mod authme -> net.minecraft.class_320",
            "[12:00:04] [main/WARN]: Auth: falling back to offline mode",
            "[12:00:04] [main/INFO]: Loaded 3 private messages",
            "[12:00:04] [main/WARN]: Config option 'secret_doors' = true is deprecated",
            "\tSuspected Mods: Auth Me (authme)",
            "Description: Token renderer crashed",
        ];
        let mut log = kept_lines.join("\n");
        log.push_str("\ncom.mojang.authlib.exceptions.InvalidCredentialsException: access_token=SENTINEL_EX_MSG_SECRET\n");
        log.push_str("\tat com.example.SentinelBareUser.Runner.run(Runner.java:42)\n");
        log.push_str("Environment[sessionHost=https://evil.example.com?token=SENTINEL_EVIL_ENV, name=PROD]\n");

        let entries = collect_and_assert_bundle_redacts(
            &log,
            vec![],
            &redactor,
            &["SENTINEL_EX_MSG_SECRET", "SentinelBareUser", "SENTINEL_EVIL_ENV"],
        );
        let latest = &entries["logs/latest.log"];
        let got_lines: Vec<&str> = latest.lines().collect();
        for expected in kept_lines {
            assert!(
                got_lines.contains(&expected),
                "over-redacted diagnostic line:\n  expected: {expected}\n  full log:\n{latest}"
            );
        }
        assert!(
            latest.contains("com.mojang.authlib.exceptions.InvalidCredentialsException: access_token: <redacted>"),
            "exception class name must survive when message is redacted:\n{latest}"
        );
        assert!(
            latest.contains("\tat com.example.<redacted-user>.Runner.run(Runner.java:42)"),
            "username inside stack frame must still be scrubbed:\n{latest}"
        );

        // Verify demo Crash Test (3 findings, YggdrasilMinecraftSessionService frame) and Mod Hoarder (2 findings).
        let root = TempPath::new("ferro-diag-demo-r5", "");
        demo::generate(&root, false).unwrap();
        let paths = Paths { root: root.to_path_buf() };
        let java = crate::java_manage::overview(&paths, crate::java_manage::DetectionInput::default()).unwrap();
        let crash_inst = instance::find(&paths, "crash-test").unwrap();
        let hoarder_inst = instance::find(&paths, "mod-hoarder").unwrap();
        let crash_rep = collect(true, &java, Some(&crash_inst), &[], &[], &[]);
        let hoarder_rep = collect(true, &java, Some(&hoarder_inst), &[], &[], &[]);
        assert_eq!(crash_rep.analysis.len(), 3, "Crash Test findings: {:?}", crash_rep.analysis);
        assert_eq!(hoarder_rep.analysis.len(), 2, "Mod Hoarder findings: {:?}", hoarder_rep.analysis);
        let crash_content = &crash_rep.crash_report.as_ref().unwrap().content;
        assert!(
            crash_content.contains("YggdrasilMinecraftSessionService.fillProfileProperties(YggdrasilMinecraftSessionService.java:214)"),
            "demo crash report must keep YggdrasilMinecraftSessionService frame:\n{crash_content}"
        );
    }

    #[test]
    fn regression_round5_p3_unicode_obfuscation_and_username_variants() {
        let redactor = Redactor::with_details(
            vec![r"C:\Users\John Smith".into(), r"C:\Users\Christopher".into()],
            vec![
                "John Smith".into(),
                "Christopher".into(),
                "Sentineluser".into(),
                "DESKTOP-9A8B7C".into(),
            ],
            vec![],
            vec![],
        );
        let log = concat!(
            "pass\u{200b}word=SENTINEL_ZWSP_955\n",
            "pass\u{00ad}word=SENTINEL_SHY_955\n",
            "password\u{ff1a}SENTINEL_FWCOLON_955\n",
            "password\u{ff1d}SENTINEL_FWEQ_955\n",
            "p\u{0430}ssword=SENTINEL_CYR_955\n",
            "user John Smith; url John%20Smith; plus John+Smith; under John_Smith\n",
            "tmp C:\\Users\\CHRIST~1\\AppData\\Local\\Temp\\x and CHRIST~1\n",
            "host Sentineluser-PC and SentineluserPC and mc_Sentineluser and DESKTOP-9A8B7C\n",
            "user Sentinel\u{200b}user\n",
            "C%3A%5CUsers%5Csentineluser%5Cx and %53entineluser\n",
            "user \u{ff33}entineluser\n",
            "SAFE_P3_TAIL\n",
        );
        let (_, entries) = collect_bundle_with_options(
            "Round5P3",
            "crash-2026-12-06_12.00.00-client.txt",
            log,
            vec![],
            &redactor,
            &[
                "SENTINEL_ZWSP_955",
                "SENTINEL_SHY_955",
                "SENTINEL_FWCOLON_955",
                "SENTINEL_FWEQ_955",
                "SENTINEL_CYR_955",
                "John Smith",
                "John%20Smith",
                "John+Smith",
                "John_Smith",
                "CHRIST~1",
                "SentineluserPC",
                "DESKTOP-9A8B7C",
                "%53entineluser",
            ],
            &["Sentineluser", "Christopher"],
        );
        let latest = &entries["logs/latest.log"];
        assert!(latest.contains("SAFE_P3_TAIL"), "{latest}");
        assert!(latest.contains("tmp %USERPROFILE%\\AppData\\Local\\Temp\\x and <redacted-user>"), "{latest}");
    }

    #[test]
    fn regression_round6_p1_multibyte_text_before_keys_never_panics() {
        let redactor = Redactor::new(vec![], vec![]);
        // Exact reproductions from latest.log: non-ASCII text right before `token: x`.
        for line in ["Ошибка входа token: x", "日本語のテキスト token: x", "€€€€ token: x", "é token: x", "unexpectedé token: }"] {
            let _ = redactor.redact(line);
        }

        // Fuzz: random multibyte noise around every sensitive key, separator and value shape.
        let pool: Vec<char> = "aZ09 _-.:=\"'{}[]|>€éß日本語Ошибка🙂\u{200b}\u{00ad}\u{ff1a}\u{0430}\t".chars().collect();
        let seps = [": ", ":", "=", " = ", " ", "\": \"", ": x ", " : "];
        let values = [
            "x", "}", "'}'", "200", "401 Unauthorized", "日本", "€", "online mode", "\"\"\"", "{", "[", "", "- {", "200 \"\"\"",
        ];
        let prefixes = ["", "Unexpected ", "Ошибка входа ", "日本語のテキスト ", "€€€€ ", "[12:00] [main/INFO]: ", "\tat ", "Fabric Mods:\n"];
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize
        };
        let keys = SENSITIVE_KEY_WORDS.iter().copied().chain(["Bearer", "Basic", "XBL3.0", "sessionHost", "AuthClient"]);
        for key in keys {
            for _ in 0..60 {
                let mut line = String::new();
                for _ in 0..next() % 4 {
                    line.push(pool[next() % pool.len()]);
                }
                line.push_str(prefixes[next() % prefixes.len()]);
                for _ in 0..next() % 3 {
                    line.push(pool[next() % pool.len()]);
                }
                line.push_str(key);
                line.push_str(seps[next() % seps.len()]);
                line.push_str(values[next() % values.len()]);
                for _ in 0..next() % 6 {
                    line.push(pool[next() % pool.len()]);
                }
                let out = redactor.redact(&line);
                let _ = redactor.redact(&out);
            }
        }
    }

    #[test]
    #[cfg_attr(debug_assertions, ignore = "release-mode perf test: cargo test --release -p ferro-core perf_round6")]
    fn perf_round6_linear_time_on_4mib_single_lines_of_keys() {
        let redactor = Redactor::new(vec![], vec![]);
        let target = 4 * 1024 * 1024;
        let lines = [
            "token ", "token: } ", "Unexpected token: } ", "session: ok ", "auth: 404 ", "token: 200 \"\"\" x ",
            // Round 7: host keys inside (or near) an unterminated `Environment[` group.
            "sessionHost=x ", "sessionHost=x Environment[",
            // Follow-up: apostrophes and word-attached openers in tail scans.
            "session: it's ", "session: abc[def ", "session: it's [abc ",
            // Round 8: throwable-looking key prefixes must not scan the line prefix per key.
            "a.b.TokenException:",
        ]
        .map(|unit| unit.repeat(target / unit.len() + 1));
        let env_heavy = format!("Environment[{}", "sessionHost=x ".repeat(target / 14 + 1));
        let env_filler = format!("Environment[{}sessionHost=x name=PROD", "a".repeat(target));
        for (unit, line) in [
            "token ", "token: } ", "Unexpected token: } ", "session: ok ", "auth: 404 ", "token: 200 \"\"\" x ",
            "sessionHost=x ", "sessionHost=x Environment[", "session: it's ", "session: abc[def ", "session: it's [abc ",
            "a.b.TokenException:", "Environment[ + keys", "Environment[ + filler",
        ]
            .into_iter()
            .zip(lines.into_iter().chain([env_heavy, env_filler]))
        {
            let start = std::time::Instant::now();
            let out = redactor.redact(&line);
            let elapsed = start.elapsed();
            assert!(
                elapsed < std::time::Duration::from_secs(1),
                "4 MiB line of `{unit}` took {elapsed:?}, expected < 1 s"
            );
            assert!(out.len() < line.len() + 64);
        }

        // A realistic worst-case crash report: megabytes of modelled mod-list rows, parsed cell by
        // cell without closing and reopening the protected-list state for every row.
        let row = "	example.jar |Example |examplemod |mc1.20.1-0.5.8 |Manifest: NOSIGNATURE
";
        let rows = format!("Mod List:
{}", row.repeat(target / row.len() + 1));
        let start = std::time::Instant::now();
        let out = redactor.redact(&rows);
        let elapsed = start.elapsed();
        assert!(elapsed < std::time::Duration::from_secs(1), "4 MiB mod-list rows took {elapsed:?}, expected < 1 s");
        assert!(out.len() < rows.len() + 64);
    }

    #[test]
    fn regression_round6_carve_out_leaks_stay_redacted() {
        let redactor = Redactor::new(vec![], vec![]);
        let cases: &[(&str, &str, &[&str])] = &[
            // P1: multibyte text before a key.
            ("p1-cyrillic", "Ошибка входа token: SENTINEL_R6_CYR\n", &["SENTINEL_R6_CYR"]),
            ("p1-japanese", "日本語のテキスト token: SENTINEL_R6_JP\n", &["SENTINEL_R6_JP"]),
            ("p1-euro", "€€€€ token: SENTINEL_R6_EURO\n", &["SENTINEL_R6_EURO"]),
            // Round 7: only Mojang's known hosts keep an Environment line.
            (
                "env-unknown-mojang-sub",
                "Environment[sessionHost=https://zqxjkvbwmpsentinel.mojang.com, name=PROD]
",
                &["zqxjkvbwmpsentinel"],
            ),
            // Stack frames.
            ("sf-tail-kv", "\tat a.b.C.d(Foo.java:1) [token: SENTINEL_R6_SFTAIL]\n", &["SENTINEL_R6_SFTAIL"]),
            ("sf-tail-pw", "\tat a.b.C.d(Foo.java:1) ~[password: hunter2 SENTINEL_R6_SFTAILPW]\n", &["SENTINEL_R6_SFTAILPW"]),
            ("sf-tail-key", "\tat a.b.C.d(Foo.java:1) ~[password:SENTINEL_R6_JARKEY]\n", &["SENTINEL_R6_JARKEY"]),
            ("sf-source-colon", "\tat a.b(password:739152084)\n", &["739152084"]),
            // Exception headers.
            (
                "ex-thread-kv",
                "Exception in thread \"password=SENTINEL_R6_EXTHREAD\" java.lang.RuntimeException: boom\n",
                &["SENTINEL_R6_EXTHREAD"],
            ),
            (
                "ex-thread-colon",
                "Exception in thread \"main token: SENTINEL_R6_EXTHREAD2\" java.lang.RuntimeException: boom\n",
                &["SENTINEL_R6_EXTHREAD2"],
            ),
            ("ex-class-key", "Caused by: password.SENTINEL_R6_EXCLASS.FooException: x\n", &["SENTINEL_R6_EXCLASS"]),
            // Values after token/auth/session.
            ("token-status-then", "token: 200 SENTINEL_R6_STATUS\n", &["SENTINEL_R6_STATUS"]),
            ("auth-status-then", "auth: 404 a8f3k2m9x7q1\n", &["a8f3k2m9x7q1"]),
            ("session-status-then", "session: 512 Xk9mQ2vLzz\n", &["Xk9mQ2vLzz"]),
            ("unexpected-then", "Unexpected token: x SENTINEL_R6_UNEXP\n", &["SENTINEL_R6_UNEXP"]),
            ("token-two", "token: zqxjkvb zqxjkvb\n", &["zqxjkvb"]),
            ("session-diceware", "session: correct horse battery zqxjkvb\n", &["zqxjkvb"]),
            ("auth-two", "[12:00:00] [main/INFO]: Auth: zqxjkvb zqxjkvb\n", &["zqxjkvb"]),
            ("token-punct-lower", "token: - zqxjkvbwmp\n", &["zqxjkvbwmp"]),
            ("token-punct-sym", "token: * p@ss!word#zqxjkvb\n", &["zqxjkvb"]),
            // Class names, packages and file extensions used as keys.
            ("pascal-client", "AuthClient: SENTINEL_R6_AUTHCLIENT\n", &["SENTINEL_R6_AUTHCLIENT"]),
            ("pascal-provider", "TokenProvider = SENTINEL_R6_TOKPROV\n", &["SENTINEL_R6_TOKPROV"]),
            ("pascal-service", "AccessTokenService: SENTINEL_R6_ATSVC\n", &["SENTINEL_R6_ATSVC"]),
            ("pascal-context", "{\"SessionContext\": \"SENTINEL_R6_SESSCTX\"}\n", &["SENTINEL_R6_SESSCTX"]),
            ("pkg-pascal", "com.example.Password = SENTINEL_R6_PKGPASCAL\n", &["SENTINEL_R6_PKGPASCAL"]),
            ("ext-key", "password.txt = SENTINEL_R6_EXTKEY\n", &["SENTINEL_R6_EXTKEY"]),
            ("ext-key-json", "{\"token.json\": \"SENTINEL_R6_EXTJSON\"}\n", &["SENTINEL_R6_EXTJSON"]),
            // Mod lists.
            ("ml-col0", "password: Hunterzq 1.0\n", &["Hunterzq"]),
            ("ml-col0-digit", "secret: hunter2 v1.2\n", &["hunter2"]),
            ("ml-indented", "config:\n  password: Hunterzq 1.0\n", &["Hunterzq"]),
            ("ml-in-list", "Fabric Mods:\n\ttoken: Hunterzq 1.0\n", &["Hunterzq"]),
            ("ml-pipe", "| State | ID | Version |\n| token: SENTINEL_R6_MLPIPE | a | b |\n", &["SENTINEL_R6_MLPIPE"]),
            ("ml-dash", "Fabric Mods:\n- password: SENTINEL_R6_MLDASH 1.0\n", &["SENTINEL_R6_MLDASH"]),
            (
                "ml-blank-persist",
                "Fabric Mods:\n\tsodium: Sodium 0.6.0\n\n\n| password: SENTINEL_R6_MLBLANK | a | b |\n",
                &["SENTINEL_R6_MLBLANK"],
            ),
            ("ml-opener", "Fabric Mods:\n- token: { 1.0\n\"v\": \"SENTINEL_R6_MLOPEN\"\n}\n", &["SENTINEL_R6_MLOPEN"]),
            ("ml-loading", "[12:00:00] [main/INFO]: Loading 3 mods:\n\t- auth SENTINEL_R6_MLLOAD 1.0\n", &["SENTINEL_R6_MLLOAD"]),
            // Mojang environment hosts.
            ("env-evil", "Environment[sessionHost=https://evil/?token=SENTINEL_R6_ENVEVIL, name=PROD]\n", &["SENTINEL_R6_ENVEVIL"]),
            (
                "env-path",
                "Environment[sessionHost=https://sessionserver.mojang.com/SENTINEL_R6_ENVPATH, name=PROD]\n",
                &["SENTINEL_R6_ENVPATH"],
            ),
            (
                "env-amp",
                "Environment[sessionHost=https://sessionserver.mojang.com/x&access_token=SENTINEL_R6_ENVAMP, name=PROD]\n",
                &["SENTINEL_R6_ENVAMP"],
            ),
            (
                "env-userinfo",
                "Environment[sessionHost=https://sessionserver.mojang.com@evil.com/SENTINEL_R6_ENVUSER]\n",
                &["SENTINEL_R6_ENVUSER"],
            ),
            ("env-secrethost", "secretHost=https://api.mojang.com/SENTINEL_R6_ENVSECHOST\n", &["SENTINEL_R6_ENVSECHOST"]),
            (
                "env-percent",
                "Environment[sessionHost=https://sessionserver.mojang.com/x%3Ftoken%3DSENTINEL_R6_ENVPCT]\n",
                &["SENTINEL_R6_ENVPCT"],
            ),
            (
                "env-extra-key",
                "Environment[sessionHost=https://sessionserver.mojang.com, token=SENTINEL_R6_ENVKEY, name=PROD]\n",
                &["SENTINEL_R6_ENVKEY"],
            ),
            // P3: an opener after a value that used to be kept.
            ("status-opener", "token: 200 \"\"\"\nSENTINEL_R6_STATUSML\n\"\"\"\n", &["SENTINEL_R6_STATUSML"]),
            ("punct-opener", "token: - {\n\"v\": \"SENTINEL_R6_PUNCTML\"\n}\n", &["SENTINEL_R6_PUNCTML"]),
            ("prose-opener", "session: ok ok [\n\"SENTINEL_R6_PROSEML\"\n]\n", &["SENTINEL_R6_PROSEML"]),
            // A carve-out line consumed as a dangling value.
            ("dangling-frame", "password:\n\tat a.b.C.d(Foo.java:1) [SENTINEL_R6_DANGFRAME]\n", &["SENTINEL_R6_DANGFRAME"]),
            // Follow-up: throwable class names are only exception headers in exception-line shapes.
            ("throwable-equals-start", "a.b.TokenException=S3cr3t_R7_THROWEQ\n", &["S3cr3t_R7_THROWEQ"]),
            ("throwable-equals-midline", "prefix a.b.TokenException=S3cr3t_R7_THROWMID\n", &["S3cr3t_R7_THROWMID"]),
            ("throwable-caused-equals", "Caused by: a.b.TokenException=S3cr3t_R7_THROWCAUSED\n", &["S3cr3t_R7_THROWCAUSED"]),
            // Follow-up: tail opener scanning fails closed through apostrophes and attached openers.
            ("tail-apostrophe-container", "session: it's [abc\n\"SENTINEL_R7_TAILAPOS\"\n]\n", &["SENTINEL_R7_TAILAPOS"]),
            ("tail-attached-container", "session: abc[def\n\"SENTINEL_R7_TAILATTACHED\"\n]\n", &["SENTINEL_R7_TAILATTACHED"]),
            // Follow-up: parser locations must not hide secret-shaped keys in their paths.
            ("parser-jsonpath-secret", "Unexpected token: } at line 3 column 5 path $.accessToken\n", &["accessToken"]),
            ("parser-file-secret", "Unexpected token: identifier (startup_scripts/accessToken.js#4)\n", &["accessToken"]),
            // Follow-up: a row inside a real mod list still has to be a complete mod row.
            ("ml-modid-empty-name", "Fabric Mods:\n\tsecret_rooms: 1S3cr3t_R7_MLEMPTY\n", &["1S3cr3t_R7_MLEMPTY"]),
            ("ml-space-empty-name", "Fabric Mods:\n\tsecret_rooms 1S3cr3t_R7_MLSPACE\n", &["1S3cr3t_R7_MLSPACE"]),
            // Follow-up: compact malformed jar tails can carry keyless values.
            ("sf-tail-keyless", "\tat a.b.C.d(Foo.java:1) ~[SENTINEL_R7_SFKEYLESS]\n", &["SENTINEL_R7_SFKEYLESS"]),
            ("sf-tail-keyless-punct", "\tat a.b.C.d(Foo.java:1) [abc+/=SENTINEL_R7_SFPUNCT]\n", &["abc+/=SENTINEL_R7_SFPUNCT"]),
            ("sf-tail-jar-value", "\tat a.b.C.d(Foo.java:1) ~[client.jar:SENTINEL_R7_SFJARVALUE]\n", &["SENTINEL_R7_SFJARVALUE"]),
            // Follow-up: dangling values stay pending across blank and whitespace-only lines.
            ("dangling-blank-lines", "password:\n\n  \t  \nSENTINEL_R7_DANGLINGBLANK\n", &["SENTINEL_R7_DANGLINGBLANK"]),
            ("dangling-zero-width-line", "password:\n\u{200b}\nSENTINEL_R7_DANGLINGZWLINE\n", &["SENTINEL_R7_DANGLINGZWLINE"]),
            ("dangling-zero-width-after-key", "password:\u{200b}\nSENTINEL_R7_DANGLINGZWKEY\n", &["SENTINEL_R7_DANGLINGZWKEY"]),
        ];
        for (name, text, sentinels) in cases {
            let log = format!("{text}SAFE_AFTER_R6\n");
            let (_, entries) = collect_bundle_with_options(
                "Round6",
                "crash-2026-12-06_12.00.00-client.txt",
                &log,
                vec![],
                &redactor,
                &[],
                sentinels,
            );
            assert!(
                entries["logs/latest.log"].contains("SAFE_AFTER_R6"),
                "case `{name}` swallowed the following line:\n{}",
                entries["logs/latest.log"]
            );
        }
    }

    #[test]
    fn regression_round6_exact_carve_outs_keep_diagnostic_lines() {
        let redactor = Redactor::new(vec![], vec![]);
        let kept = [
            "com.google.gson.JsonSyntaxException: Unexpected token: }",
            "Unexpected token: }",
            "Unexpected token: '}'",
            "a.b.TokenException",
            "a.b.TokenException: boom",
            "Caused by: a.b.TokenException: boom",
            "[12:00:02] [main/WARN]: Failed to verify authentication token: 401",
            "[12:00:02] [main/WARN]: Failed to verify authentication token: 403 Forbidden",
            "\tat net.minecraft.class_310.method_1574(class_310.java:877) ~[client-intermediary.jar:?]",
            "\tat net.minecraft.client.Minecraft.run(Minecraft.java:123) ~[client.jar:1.20.1] {re:classloading,pl:mixin:A}",
            "\tat net.minecraft.client.Minecraft.run(Minecraft.java:123) ~[client.jar%23123!/:?] {re:mixin,re:classloading}",
            "\tat net.minecraft.client.Minecraft.run(Minecraft.java:123) ~[client.jar#123!/:1.20.1]",
            "\tat net.minecraft.class_310.method_1574(class_310.java:877) [client.jar]",
            "\tat java.base/java.lang.Thread.run(Thread.java:1583) [?:?]",
            "\tat com.example.Foo.bar(Native Method)",
            "\tat com.example.Foo.bar(SourceFile:12)",
            "\t... 3 more",
            "Exception in thread \"main\" java.lang.IllegalStateException: boom",
            "Environment[sessionHost=https://sessionserver.mojang.com, servicesHost=https://api.minecraftservices.com, name=PROD]",
        ];
        let mut log = kept.join("\n");
        log.push('\n');
        let out = redactor.redact(&log);
        for line in kept {
            assert!(out.lines().any(|l| l == line), "over-redacted `{line}`:\n{out}");
        }
        assert_eq!(redactor.redact(&out), out, "redaction must be idempotent");
    }

    #[test]
    fn regression_round7_json_string_throwable_position() {
        let line = "      \"detail\": \"com.mojang.authlib.exceptions.InvalidCredentialsException: access_token: <redacted>\",";
        let cursor = LineCursor::new(line);
        let start = line.find("com.mojang").unwrap();
        let end = line.find(": access_token").unwrap();
        assert!(is_throwable_header_position(line, &cursor, start, end));
    }


    #[test]
    fn regression_round7_review_followups_fail_closed() {
        let redactor = Redactor::new(vec![], vec![]);
        let redacted_cases = [
            ("exception-message", "Caused by: a.b.TokenException: a94f0c1e2b3945d8a6c7e8f901234567\nSAFE_AFTER\n", &["a94f0c1e2b3945d8a6c7e8f901234567"][..]),
            ("exception-thread", "Exception in thread \"worker b94f0c1e2b3945d8a6c7e8f901234567\" java.lang.RuntimeException: boom\nSAFE_AFTER\n", &["b94f0c1e2b3945d8a6c7e8f901234567"][..]),
            ("encoded-jwt", "%65%79JhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJVadQssw5c\nSAFE_AFTER\n", &["eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9", "%65%79JhbG"][..]),
            ("encoded-email", "contact alice%40example.com\nSAFE_AFTER\n", &["alice%40example.com", "alice@example.com"][..]),
            ("encoded-ip", "host 203%2e0%2e113%2e42\nSAFE_AFTER\n", &["203%2e0%2e113%2e42", "203.0.113.42"][..]),
            ("url-credential", "open https://user:pass@example.com/path\nSAFE_AFTER\n", &["user:pass@"][..]),
            ("query-secret", "open https://example.com/?token=abc123\nSAFE_AFTER\n", &["abc123"][..]),
            ("mod-version", "Fabric Mods:\nexamplemod: Example Mod 1S3cr3t_R7ADV_MLVERSION\nexamplemod: Example Mod 1S3cr3t_R7ADV_MLVERSION2\nSAFE_AFTER\n", &["S3cr3t_R7ADV_MLVERSION", "S3cr3t_R7ADV_MLVERSION2"][..]),
            ("mod-table", "| State | ID | Version |\n| L | examplemod | S3cr3t_R7ADV_MLTABLENV |\nSAFE_AFTER\n", &["S3cr3t_R7ADV_MLTABLENV"][..]),
            ("frame-tail-space", "at a.b.C.d(Foo.java:1) ~[client.jar S3cr3t_R7ADV_SFSPACE]\nSAFE_AFTER\n", &["S3cr3t_R7ADV_SFSPACE"][..]),
            ("environment-name", "Environment[sessionHost=https://sessionserver.mojang.com, name=S3cr3t_R7ADV_ENVNAME]\nSAFE_AFTER\n", &["S3cr3t_R7ADV_ENVNAME"][..]),
            ("parser-json-path", "Unexpected token: } at line 3 column 5 path $.accessToken\nSAFE_AFTER\n", &["accessToken"][..]),
            ("parser-script-path", "Unexpected token: identifier (startup_scripts/accessToken.js#4)\nSAFE_AFTER\n", &["accessToken"][..]),
            ("ansi-split-key", "pass\x1b[31mword: S3cr3t_R7ADV_ANSI\nSAFE_AFTER\n", &["S3cr3t_R7ADV_ANSI"][..]),
        ];
        for (name, input, secrets) in redacted_cases {
            let out = redactor.redact(input);
            for secret in secrets {
                assert!(!out.contains(secret), "{name} leaked `{secret}`:\n{out}");
            }
            assert!(out.contains("SAFE_AFTER"), "{name} swallowed SAFE_AFTER:\n{out}");
        }

        assert!(redactor.redact("Unexpected token: } at line 3 column 5 path $.playerPos\n").contains("path <redacted-path>"));
        assert!(redactor.redact("Unexpected token: identifier (startup_scripts/main.js#4)\n").contains("(<redacted-path>#4)"));

        let ordinary = concat!(
            "java.lang.NullPointerException: Cannot invoke \"Object.toString()\" because \"x\" is null\n",
            "java.lang.ClassNotFoundException: net.minecraft.client.Foo\n",
        );
        assert_eq!(redactor.redact(ordinary), ordinary);

        let mut blanks = "password:\n".to_string();
        for _ in 0..=MAX_EXPECTING_VALUE_BLANK_LINES {
            blanks.push('\n');
        }
        blanks.push_str("SAFE_AFTER\n");
        let out = redactor.redact(&blanks);
        assert!(out.contains("SAFE_AFTER"), "blank-line cap did not resume scanning:\n{out}");

        let escaped = "session: ok\\n\\u005babc\nS3cr3t_R7ADV_EMBEDNL\n]\nSAFE_AFTER\n";
        let out = redactor.redact(escaped);
        assert!(!out.contains("S3cr3t_R7ADV_EMBEDNL"), "escaped-newline container leaked:\n{out}");
        assert!(out.contains("SAFE_AFTER"), "escaped-newline container swallowed SAFE_AFTER:\n{out}");
    }

    #[test]
    fn regression_round8_review_followups_cell_and_token_redaction() {
        let redactor = Redactor::new(vec![], vec![]);
        let compact = "a94f0c1e2b3945d8a6c7e8f901234567";

        let input = format!("Mod List:\n example.jar |Example |examplemod |{compact} |Manifest: NOSIGNATURE\nSAFE_AFTER\n");
        let out = redactor.redact(&input);
        assert!(out.contains(" example.jar |Example |examplemod |<redacted> |Manifest: NOSIGNATURE"), "{out}");
        assert!(out.contains("SAFE_AFTER"), "{out}");
        assert!(!out.contains(compact), "{out}");

        let input = format!("Fabric Mods:\n\texamplemod: Example Mod {compact}\nSAFE_AFTER\n");
        let out = redactor.redact(&input);
        assert!(out.contains("\texamplemod: Example Mod <redacted>"), "{out}");
        assert!(out.contains("SAFE_AFTER"), "{out}");

        let fml = "| LCHIJA | FML | 8.0.99.99 | forge.jar | None |";
        let input = format!("| State | ID | Version | Source | Signature |\n{fml}\n| LCHIJA | evil | {compact} | evil.jar | None |\nSAFE_AFTER\n");
        let out = redactor.redact(&input);
        assert!(out.lines().any(|l| l == fml), "FML row changed:\n{out}");
        assert!(out.contains("| LCHIJA | evil | <redacted> | evil.jar | None |"), "{out}");
        assert!(!out.contains("<redacted-ip>"), "{out}");

        for input in [
            format!("[12:00:00] [main/ERROR]: java.lang.RuntimeException: authentication failed {compact}\n"),
            format!("[12:00:00] [main/ERROR]: Caused by: java.lang.RuntimeException: authentication failed {compact}\n"),
            format!("[12:00:00] [main/ERROR]: Exception in thread \"worker {compact}\" java.lang.RuntimeException: boom\n"),
        ] {
            let out = redactor.redact(&input);
            assert!(!out.contains(compact), "{out}");
            assert!(out.contains("<redacted-token>"), "{out}");
            assert!(out.contains("[12:00:00] [main/ERROR]:"), "{out}");
            assert!(out.contains("java.lang.RuntimeException"), "{out}");
        }

        let ticket = "EwA8A+pvBAAUKods63Ys1fGlwiccIFJ+qE1hANsAAbiIYjDJky2QL6/X8P7OGIRcd05TePim5rzQYoxgWeMpL5So";
        let out = redactor.redact(&format!("ticket: {ticket}\n"));
        assert!(!out.contains(ticket), "{out}");
        let jwe = "eyJhbGciOiJBMjU2R0NNS1ciLCJlbmMiOiJBMjU2R0NNIn0.Aa1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P.Ab12Cd34Ef56Gh78Ij90.ciphertextpart12345abcdefABCDE67890.tagpart12345abcdefABCDE67890";
        let out = redactor.redact(&format!("java.lang.RuntimeException: token {jwe}\n"));
        assert!(!out.contains("ciphertextpart12345abcdefABCDE67890"), "JWE was not fully consumed:\n{out}");
        assert!(out.contains("<redacted-token>"), "{out}");

        let ordinary = concat!(
            "MixinApplyError: Mixin [imm_ptl_core.mixins.json:common.entity_mixin.MixinEntity] from phase: DEFAULT cannot apply to method: move (Lnet/minecraft/world/entity/Entity;)V\n",
            "IllegalStateException: duplicate key /tmp/downloads/CreateDragonsPlus-1.9.1.jar\n",
            "| L | examplemod | mc1.20.1-0.5.8 | example.jar | None |\n",
            "at a.b.C.d(Foo.java:1) ~[examplemod.jar:mc1.20.1-0.5.8]\n",
            "| L | jei | 15.3.0.4 | jei-1.20.1-forge-15.3.0.4.jar | NONE |\n",
            "Environment: authHost='https://authserver.mojang.com', accountsHost='https://api.mojang.com', sessionHost='https://sessionserver.mojang.com', servicesHost='https://api.minecraftservices.com', name='PROD'\n",
        );
        assert_eq!(redactor.redact(ordinary), ordinary, "ordinary diagnostics were over-redacted");
        let env = "Environment: authHost='https://authserver.mojang.com', accountsHost='https://api.mojang.com', sessionHost='https://sessionserver.mojang.com', servicesHost='https://api.minecraftservices.com', name='PROD'";
        let prefixed = format!("[12:00:00] [main/INFO]: {env}\n");
        assert_eq!(redactor.redact(&prefixed), prefixed, "prefixed legacy environment changed");

        let path_out = redactor.redact(r"C:\Users\Alice Smith\AppData\x");
        assert_eq!(path_out, r"%USERPROFILE%\AppData\x");
    }

    #[test]
    fn regression_round9_review_followups() {
        let redactor = Redactor::new(vec![], vec![]);
        let compact = "a94f0c1e2b3945d8a6c7e8f901234567";

        // Round 3 P1: `=` inside a compact run is a separator, so key-shaped prefixes cannot hide hex tokens.
        for input in [
            format!("java.lang.RuntimeException: refresh={compact}"),
            format!("java.lang.RuntimeException: access={compact}"),
            format!("java.lang.RuntimeException: uuid={compact}"),
        ] {
            let out = redactor.redact(&input);
            assert!(!out.contains(compact), "{out}");
            assert!(out.contains("<redacted-token>"), "{out}");
            assert!(out.contains("java.lang.RuntimeException"), "{out}");
        }

        let padded = "Ab1cD2eF3gH4iJ5kL6mN7oP8qR9sT0uVwxY7z9Ab1c==";
        let out = redactor.redact(&format!("java.lang.RuntimeException: padded {padded}"));
        assert!(!out.contains(padded), "base64 padding split the token:\n{out}");
        assert!(out.contains("<redacted-token>"), "{out}");

        // Round 3 P1/P2: display and file cells fail closed for keyed assignments, exact keyless
        // token forms, JWTs, URL userinfo and URL query secrets.
        let ms_refresh = "M.C512_BAY.0.U.-CpSecretRefreshTokenValue1234567890";
        let jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJVadQssw5c";
        for (name, row, secret) in [
            ("keyed display", "example.jar |access_token=hunter2 |examplemod |1.2.3 |Manifest: NOSIGNATURE", "hunter2"),
            ("microsoft display", "example.jar |M.C512_BAY.0.U.-CpSecretRefreshTokenValue1234567890 |examplemod |1.2.3 |Manifest: NOSIGNATURE", ms_refresh),
            ("keyed file", "access_token=hunter2.jar |Example |examplemod |1.2.3 |Manifest: NOSIGNATURE", "hunter2"),
            ("url userinfo display", "example.jar |download https://user:pass@example.com/x |examplemod |1.2.3 |Manifest: NOSIGNATURE", "user:pass@"),
            ("url query display", "example.jar |download https://example.com/?code=hunter2 |examplemod |1.2.3 |Manifest: NOSIGNATURE", "hunter2"),
            ("jwt display", "example.jar |eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJVadQssw5c |examplemod |1.2.3 |Manifest: NOSIGNATURE", jwt),
        ] {
            let input = format!("Mod List:\n{row}");
            let out = redactor.redact(&input);
            assert!(!out.contains(secret), "{name} leaked `{secret}`:\n{out}");
            assert!(out.contains("|<redacted> |") || out.starts_with("Mod List:\n<redacted> |"), "{name} was not cell-redacted:\n{out}");
        }
        assert_eq!(redactor.redact(ms_refresh), "<redacted-secret>");

        // Round 3 P2: modern Forge rows carry a side column in addition to the NeoForge five-cell form.
        let forge_row = "BetterDungeons-1.16.4-1.2.1.jar |YUNG's Better Dungeons |betterdungeons |1.16.4-1.2.1 |COMMON_SET|Manifest: NOSIGNATURE";
        let input = format!("Mod List:\n\t{forge_row}");
        assert_eq!(redactor.redact(&input), input);
        let neoforge_row = "jei-1.21.1-neoforge-19.21.0.247.jar |Just Enough Items |jei |19.21.0.247 |Manifest: NOSIGNATURE";
        let input = format!("Mod List:\n\t{neoforge_row}");
        assert_eq!(redactor.redact(&input), input);

        // Round 3 P2: real mod/version shapes are not compact secrets. A `git.` commit hash may
        // use the full 40-character object id inside a validated frame-tail version.
        let git40 = "1.0.0+git.0123456789abcdef0123456789abcdef01234567";
        for input in [
            "Fabric Mods:\n\tcreate: Create 0.5.1.f".to_string(),
            "Fabric Mods:\n\tcreate: Create 0.5.1f".to_string(),
            "Fabric Mods:\n\tfabric-api: Fabric API 1.0.36+fb8d95da82".to_string(),
            "\tat com.example.Foo.bar(Foo.java:1) ~[example.jar:1.0.0+git.a1b2c3d]".to_string(),
            format!("\tat com.example.Foo.bar(Foo.java:1) ~[example.jar:{git40}]"),
        ] {
            assert_eq!(redactor.redact(&input), input, "real version was over-redacted");
        }
        let bare_git_hash = "0123456789abcdef0123456789abcdef01234567";
        let out = redactor.redact(&format!("java.lang.RuntimeException: token {bare_git_hash}"));
        assert!(out.contains("<redacted-token>"), "bare 40-hex atom leaked outside a version:\n{out}");

        // Round 3 P2: file cells may contain spaces, while path separators remain invalid.
        let spaced_row = "Some Mod-1.2.3.jar |Some Mod |somemod |1.2.3 |Manifest: NOSIGNATURE";
        let input = format!("Mod List:\n{spaced_row}");
        assert_eq!(redactor.redact(&input), input);
        let path_row = r"C:\mods\Some Mod.jar |Some Mod |somemod |1.2.3 |Manifest: NOSIGNATURE";
        let out = redactor.redact(&format!("Mod List:\n{path_row}"));
        assert!(out.contains(r"<redacted> |Some Mod |somemod |1.2.3 |Manifest: NOSIGNATURE"), "{out}");

        // Round 3 P3: after `Users\`, an unknown spaced username consumes through prose punctuation/EOL;
        // the known current profile still consumes exactly the known username.
        assert_eq!(redactor.redact(r"game dir C:\Users\Alice Smith"), r"game dir %USERPROFILE%");
        assert_eq!(redactor.redact(r"C:\Users\Alice Smith, crashed"), r"%USERPROFILE%, crashed");
        let known = Redactor::with_details(
            vec![r"C:\Users\Alice Smith".into()],
            vec!["Alice Smith".into()],
            vec![],
            vec![],
        );
        assert_eq!(known.redact(r"game dir C:\Users\Alice Smith went boom"), r"game dir %USERPROFILE% went boom");

        // Round 4 P1: IP literals embedded in free-text mod cells (inside URLs, bracketed IPv6).
        for (input, secret) in [
            ("Mod List:\nexample.jar |download http://192.168.1.50/mod.jar |examplemod |1.2.3 |Manifest: NOSIGNATURE", "192.168.1.50"),
            ("Mod List:\nexample.jar |download [2001:db8::1]/mod.jar |examplemod |1.2.3 |Manifest: NOSIGNATURE", "2001:db8::1"),
            ("Fabric Mods:\nexamplemod: download http://192.168.1.50/mod.jar 1.2.3", "192.168.1.50"),
        ] {
            let out = redactor.redact(input);
            assert!(!out.contains(secret), "IP `{secret}` leaked:\n{out}");
        }

        // Round 4 P2: bounded qualifier atoms after the numeric core are real versions.
        for row in [
            "| LCHIJA | ic2 | 2.8.170-ex112 | industrialcraft-2-2.8.170-ex112.jar | None |",
            "| LCHIJA | examplemod | 1.0-final | examplemod-1.0-final.jar | None |",
            "| LCHIJA | examplemod | 2.1.0-experimental | examplemod-2.1.0-experimental.jar | None |",
        ] {
            let input = format!("| State | ID | Version | Source | Signature |\n{row}");
            assert_eq!(redactor.redact(&input), input, "real qualifier version was over-redacted");
        }
        let out = redactor.redact("| State | ID | Version | Source | Signature |\n| L | examplemod | 1.2-a94f0c1e2b3945d8a6c7e8f901234567 | example.jar | None |");
        assert!(!out.contains("a94f0c1e2b3945d8a6c7e8f901234567"), "compact secret qualifier leaked:\n{out}");
    }

    #[test]
    fn regression_round7_demo_logs_and_crash_reports_pass_through_byte_for_byte() {
        fn visit(dir: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    visit(&path, files);
                } else if matches!(path.extension().and_then(|x| x.to_str()), Some("log" | "txt")) {
                    files.push(path);
                }
            }
        }
        let root = TempPath::new("ferro-diag-demo-r7", "");
        demo::generate(&root, false).unwrap();
        let mut files = Vec::new();
        visit(&root.join("instances"), &mut files);
        assert!(files.len() >= 10, "demo corpus did not generate logs/crash reports");
        let redactor = Redactor::new(vec![], vec![]);
        for file in files {
            let content = std::fs::read_to_string(&file).unwrap();
            let redacted = redactor.redact(&content);
            if redacted != content {
                let a = redacted.as_bytes();
                let b = content.as_bytes();
                let at = a.iter().zip(b).position(|(x, y)| x != y).unwrap_or(a.len().min(b.len()));
                panic!(
                    "demo log/crash report was not byte-for-byte stable: {} at byte {}
redacted context: {}
original context: {}",
                    file.display(),
                    at,
                    String::from_utf8_lossy(&a[at.saturating_sub(120)..(at + 240).min(a.len())]),
                    String::from_utf8_lossy(&b[at.saturating_sub(120)..(at + 240).min(b.len())])
                );
            }
        }
    }

}
