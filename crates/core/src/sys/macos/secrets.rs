//! macOS secret storage for the account store: AES-256-GCM with a random key kept in the user's login keychain.
//!
//! ## Why the keychain is driven through `/usr/bin/security` instead of the direct SecItem API
//!
//! ferro ships unsigned/adhoc-signed, and that decides the design. Keychain items created through the SecItem
//! API get an access-control list bound to the creating binary's code-signing identity. An adhoc-signed binary
//! has no stable designated requirement, so the binding effectively lands on the binary's cdhash — which
//! changes with **every build**. Empirically on an arm64 macOS 26 VM (see `spike/reports/phase1-stream4-auth.md`
//! for the full experiments):
//!
//! - A binary reads items it created without any prompt — but only until the next rebuild.
//! - A rebuild (same name, same path, different cdhash) reading the same item triggers a keychain consent
//!   dialog in SecurityAgent. In a headless session the dialog can never be answered: the call does not return
//!   an error, it **blocks forever** (and the SecurityAgent process ends up in uninterruptible kernel sleep,
//!   unkillable even with `kill -9`).
//! - This hits every ferro CLI ↔ UI binary pair (different cdhashes), every developer rebuild, and every user
//!   update. There is no supported API to create an item whose ACL binds to nothing or to a path.
//! - `/usr/bin/security` is a stable Apple-signed binary: items it creates are owned by *its* (unchanging)
//!   identity, so later invocations of the same tool read them without any prompt, regardless of which ferro
//!   build invoked it or how ferro itself is signed. Reads and writes round-trip silently in about 20 ms.
//!   The tool also never uses interactive password entry when `-w <value>` is passed, so it cannot wedge on a
//!   hidden prompt. (The `-w` retype-stdin form, by contrast, deadlocks under concurrent use — do not use it.)
//! - Keychain operations on a *locked* keychain block waiting for an unlock dialog, so every invocation here
//!   is time-bounded; a timeout surfaces as a clear error instead of a permanent hang.
//!
//! Correctly-signed future builds (Developer ID) could use the SecItem API prompt-free; the blob format is
//! self-describing (see below), so a backend swap changes only how the key is fetched, never the file format.
//!
//! ## Format
//!
//! `protect` prepends a magic prefix so blobs are self-describing and foreign data fails loudly:
//!
//! - `ferro-mac-secret-v1\0` || 12-byte random nonce || AES-256-GCM ciphertext+tag — real roots. The key is a
//!   random 256-bit value stored (hex-encoded) as a generic-password keychain item. It is created once and
//!   never overwritten: concurrent creators race, exactly one wins, losers read the winner's key back.
//! - `ferro-demo-secret-v1\0` || ciphertext — **demo roots only** (write side gated on the `.ferro-demo`
//!   marker): a fixed key and nonce compiled into the binary, so demo data stays deterministic and
//!   decryptable offline on any machine. This is obfuscation, not encryption; it exists because demo accounts
//!   are fake data and must never depend on a machine's keychain. Demo tokens are worthless by construction.
//!
//! Anything without a known prefix — notably a Windows DPAPI blob from a copied-over data root, or plaintext
//! JSON from a tampered file — is a foreign blob and fails with a clear re-sign-in message instead of
//! decrypting to garbage.
//!
//! ## Security posture
//!
//! Equivalent to the DPAPI guarantee on Windows: tokens are encrypted at rest with a key tied to the user's
//! login keychain; copying `accounts.dat` (or the whole data root) to another machine or user yields nothing
//! decryptable. Any process running as the user can read the key (exactly as any user process can
//! CryptUnprotectData on Windows); protection is against theft of files, not against malware running as the
//! user. Deleting the keychain item permanently strands the stored accounts — the error path says to sign in
//! again. The key passes through `security`'s argv for the single creation call (reads carry no secrets);
//! the exposure window is the few milliseconds of process lifetime, accepted as strictly better than a
//! key file at rest (the alternative for unsigned builds) which is exposed permanently.

use std::path::Path;
use std::time::{Duration, Instant};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use anyhow::{Context, Result, bail};

const KEY_MAGIC: &[u8] = b"ferro-mac-secret-v1\0";
const DEMO_MAGIC: &[u8] = b"ferro-demo-secret-v1\0";
const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;
const KEYCHAIN_SERVICE: &str = "dev.ferro.launcher accounts key";
const KEYCHAIN_ACCOUNT: &str = "accounts-key-v1";
/// Keychain operations block (without erroring) when the keychain is locked or a consent dialog is up; no
/// legitimate operation takes anywhere near this long (measured: ~20 ms).
const KEYCHAIN_TIMEOUT: Duration = Duration::from_secs(10);

/// The demo backend is deliberately *not* randomness: demo data generation must be deterministic and the data
/// is fake. Do not reuse these constants for anything real; do not "improve" them into random ones.
const DEMO_KEY: [u8; KEY_LEN] = *b"ferro demo key, obfuscation!!!!!";
const DEMO_NONCE: [u8; NONCE_LEN] = *b"ferro demo\0\0";

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    hex::decode(text).ok()
}

// ---------------------------------------------------------------------------------------------------------------
// `security` command driver
//
// Every operation is a synchronous subprocess with a hard wall-clock timeout. The timeout is the whole point
// of shelling out: a keychain prompt or a wedged daemon must never hang ferro itself.

struct CommandOutput {
    status: std::process::ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Runs `/usr/bin/security` with a timeout. `Err` means the tool could not be run or did not finish in time;
/// a nonzero exit is reported in `Ok` and interpreted by the caller.
fn run_security(args: &[&str]) -> Result<CommandOutput> {
    let mut child = std::process::Command::new("/usr/bin/security")
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .context("running the `security` keychain tool")?;
    let deadline = Instant::now() + KEYCHAIN_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                let output = child.wait_with_output().context("collecting the `security` tool's output")?;
                return Ok(CommandOutput { status: output.status, stdout: output.stdout, stderr: output.stderr });
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    bail!(
                        "macOS didn't answer the keychain request in time; the login keychain may be locked (unlock it in Keychain Access) or the system keychain service may be stuck"
                    );
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(e).context("waiting for the `security` keychain tool"),
        }
    }
}

fn stderr_text(output: &CommandOutput) -> String {
    String::from_utf8_lossy(&output.stderr).trim().to_string()
}

/// Reads the hex-encoded blob key. `Ok(None)` means the item does not exist; `Err` is any real failure,
/// including a timeout (locked keychain).
fn read_keychain_key() -> Result<Option<Vec<u8>>> {
    let output = run_security(&["find-generic-password", "-s", KEYCHAIN_SERVICE, "-a", KEYCHAIN_ACCOUNT, "-w"])?;
    if output.status.success() {
        let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
        // The key is written by us as lowercase hex of exactly KEY_LEN bytes; anything else is foreign
        // keychain content the user or another tool put under this service name, which must not be used.
        let Some(bytes) = hex_decode(&text).filter(|bytes| bytes.len() == KEY_LEN) else {
            bail!("the keychain item \"{KEYCHAIN_SERVICE}\" doesn't contain a valid ferro account key; delete it in Keychain Access, then sign in again");
        };
        return Ok(Some(bytes));
    }
    let stderr = stderr_text(&output);
    if stderr.contains("could not be found") {
        return Ok(None);
    }
    bail!("couldn't read the account key from the keychain: {}", if stderr.is_empty() { format!("`security` exited with {}", output.status) } else { stderr });
}

/// Creates the keychain item with `hex_key` as its secret. Returns Ok(false) when the item already exists
/// (the duplicate race is expected: two ferro processes can both try to create the key at first use).
fn write_keychain_key(hex_key: &str) -> Result<bool> {
    // `-w <value>` (not interactive stdin): the retype-stdin form deadlocks when used concurrently and offers
    // nothing in return; the argv exposure window is a few milliseconds of process lifetime.
    let output = run_security(&["add-generic-password", "-s", KEYCHAIN_SERVICE, "-a", KEYCHAIN_ACCOUNT, "-w", hex_key])?;
    if output.status.success() {
        return Ok(true);
    }
    let stderr = stderr_text(&output);
    if stderr.contains("already exists") {
        return Ok(false);
    }
    bail!("couldn't store the account key in the keychain: {}", if stderr.is_empty() { format!("`security` exited with {}", output.status) } else { stderr });
}

/// Serializes keychain-key creation across ferro processes. Account-store operations are already serialized
/// by `accounts.lock`, but a key can also be needed outside that lock's lifetime (and the lock ordering is
/// wrong for nesting), so creation takes the lock file itself. Reads never take it.
fn key_lock_path(root: &Path) -> std::path::PathBuf {
    root.join("accounts-key.lock")
}

/// Fetches the blob key, creating and storing it on first use. Concurrent first uses are serialized on a
/// lock file; the loser re-reads the winner's key, so exactly one key ever exists per user keychain and
/// mixed-key splits are impossible.
fn blob_key(root: &Path) -> Result<Vec<u8>> {
    if let Some(key) = read_keychain_key()? {
        return Ok(key);
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    let _guard = loop {
        match crate::filelock::try_lock_file(&key_lock_path(root)) {
            Ok(Some(lock)) => break lock,
            Ok(None) => {
                if Instant::now() >= deadline {
                    bail!("another ferro process is still initializing the account key; try again in a moment");
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => return Err(e).context("locking the account key"),
        }
    };
    // Re-check under the lock: the usual case is that another process just created it.
    if let Some(key) = read_keychain_key()? {
        return Ok(key);
    }
    let mut key = [0u8; KEY_LEN];
    getrandom::fill(&mut key).context("no system randomness for the account key")?;
    let hex_key = hex::encode(key);
    if write_keychain_key(&hex_key)? {
        return Ok(key.to_vec());
    }
    // Lost a race against a non-ferro creator or a lockless peer: adopt the winner's key rather than
    // risking a split.
    if let Some(key) = read_keychain_key()? {
        return Ok(key);
    }
    bail!("the account key appeared to be stored but can't be read back; check Keychain Access for \"{KEYCHAIN_SERVICE}\"");
}

// ---------------------------------------------------------------------------------------------------------------
// Blob sealing and opening

fn seal(cipher: Aes256Gcm, nonce: &[u8; NONCE_LEN], magic: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    let ciphertext = cipher
        .encrypt(&Nonce::from(*nonce), data)
        .map_err(|_| anyhow::anyhow!("couldn't encrypt the account store"))?;
    let mut out = Vec::with_capacity(magic.len() + NONCE_LEN + ciphertext.len());
    out.extend_from_slice(magic);
    out.extend_from_slice(nonce);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

fn open(cipher: &Aes256Gcm, magic: &[u8], blob: &[u8]) -> Result<Vec<u8>> {
    let body = &blob[magic.len()..];
    if body.len() < NONCE_LEN + 16 {
        bail!("the account store is truncated or corrupt (encrypted blob is too short); delete \"accounts.dat\" in the ferro data folder and sign in again");
    }
    let (nonce, ciphertext) = body.split_at(NONCE_LEN);
    let nonce: &[u8; NONCE_LEN] = nonce.try_into().expect("split_at(NONCE_LEN) guarantees the length");
    cipher
        .decrypt(&Nonce::from(*nonce), ciphertext)
        .map_err(|_| {
            anyhow::anyhow!(
                "the account store is corrupt or was encrypted with a different key (was the keychain item replaced or recreated?); delete \"accounts.dat\" in the ferro data folder and sign in again"
            )
        })
}

fn cipher_for(key: &[u8]) -> Aes256Gcm {
    Aes256Gcm::new_from_slice(key).expect("KEY_LEN is a valid AES-256 key size")
}

fn demo_cipher() -> Aes256Gcm {
    cipher_for(&DEMO_KEY)
}

/// True for a demo data root. Mirrors `Core`'s marker check: demo-ness is a property of the root itself, so
/// it is safe to decide here without config context. Like the offline-account gate this is a policy check,
/// not a security boundary: the demo key is compiled into the binary either way, and a user pointing ferro at
/// a hand-crafted root only ever exposes fake demo tokens.
fn is_demo_root(root: &Path) -> bool {
    root.join(crate::demo::MARKER).exists()
}

/// Encrypts account-store bytes for `root`. Real roots use the keychain-held random key; demo roots use the
/// deterministic demo key so generated data never depends on this machine's keychain.
pub fn protect(data: &[u8], root: &Path) -> Result<Vec<u8>> {
    if is_demo_root(root) {
        return seal(demo_cipher(), &DEMO_NONCE, DEMO_MAGIC, data);
    }
    let key = blob_key(root)?;
    let mut nonce = [0u8; NONCE_LEN];
    getrandom::fill(&mut nonce).context("no system randomness for encrypting the account store")?;
    seal(cipher_for(&key), &nonce, KEY_MAGIC, data)
}

/// Decrypts an account-store blob. The format prefix alone decides the backend: demo blobs open without any
/// keychain access (harmless in a real root — only the write side is root-scoped, and demo tokens are fake),
/// keyed blobs need the keychain key, and anything else is foreign data (a copied Windows root, a tampered or
/// downgraded file) and fails with instructions rather than garbage.
pub fn unprotect(data: &[u8], _root: &Path) -> Result<Vec<u8>> {
    if data.starts_with(DEMO_MAGIC) {
        return open(&demo_cipher(), DEMO_MAGIC, data);
    }
    if data.starts_with(KEY_MAGIC) {
        let key = read_keychain_key()?;
        let Some(key) = key else {
            bail!(
                "these accounts can't be decrypted because the keychain item \"{KEYCHAIN_SERVICE}\" is missing or was deleted; the accounts can't be recovered. Delete \"{}\" and sign in again",
                _root.join("accounts.dat").display()
            );
        };
        return open(&cipher_for(&key), KEY_MAGIC, data);
    }
    if data.is_empty() {
        bail!("the account store is empty (the file is truncated or corrupt); delete \"accounts.dat\" in the ferro data folder and sign in again");
    }
    bail!(
        "these accounts were written in a format this Mac can't read (for example a data folder copied from Windows, which uses Windows-only encryption); delete \"accounts.dat\" in the ferro data folder and sign in again"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_root(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("ferro-secrets-{name}-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn hex_decode_rejects_malformed_key_material() {
        let bytes = [0x00u8, 0x0f, 0xf0, 0xff, 0xab];
        assert_eq!(hex_decode("000ff0ffab"), Some(bytes.to_vec()));
        assert_eq!(hex_decode("000FF0FFAB"), Some(bytes.to_vec()), "uppercase hex decodes too");
        assert_eq!(hex_decode("abc"), None, "odd length");
        assert_eq!(hex_decode("zz"), None, "non-hex");
    }

    #[test]
    fn demo_backend_is_deterministic_and_round_trips() {
        let root = test_root("demo");
        std::fs::write(root.join(crate::demo::MARKER), "demo\n").unwrap();
        let data = br#"{"accounts":[],"default":null}"#;
        let first = protect(data, &root).unwrap();
        let second = protect(data, &root).unwrap();
        assert_eq!(first, second, "demo blobs are deterministic");
        assert!(first.starts_with(DEMO_MAGIC));
        assert_eq!(unprotect(&first, &root).unwrap(), data);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn keychain_backend_round_trips_and_randomizes_nonces() {
        let root = test_root("real");
        let data = br#"{"accounts":[{"uuid":"u","name":"Player"}]}"#;
        let first = protect(data, &root).unwrap();
        let second = protect(data, &root).unwrap();
        assert!(first.starts_with(KEY_MAGIC));
        assert_ne!(first, second, "fresh random nonce per seal");
        assert_eq!(unprotect(&first, &root).unwrap(), data);
        assert_eq!(unprotect(&second, &root).unwrap(), data);
        // Same binary session or not, the key survives in the keychain: this is the reload path.
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn tampered_or_foreign_blobs_fail_clearly() {
        let root = test_root("foreign");
        let data = br#"{"accounts":[]}"#;
        let blob = protect(data, &root).unwrap();
        // Bit flip inside the ciphertext: authenticated encryption must refuse it.
        let mut tampered = blob.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        let err = unprotect(&tampered, &root).unwrap_err().to_string();
        assert!(err.contains("corrupt") || err.contains("different key"), "{err}");
        // Plaintext JSON (no magic): foreign, told to sign in again.
        let err = unprotect(data, &root).unwrap_err().to_string();
        assert!(err.contains("can't read"), "{err}");
        assert!(err.contains("sign in again"), "{err}");
        // A truncated blob with a valid prefix.
        let err = unprotect(&blob[..blob.len() - 4], &root).unwrap_err().to_string();
        assert!(err.contains("corrupt") || err.contains("truncated"), "{err}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn keychain_key_is_created_once_even_under_parallel_first_use() {
        // First-use race: several threads (stand-ins for processes sharing the keychain) all miss the initial
        // read and try to create the key. Exactly one key must result: every returned key is identical.
        let root = test_root("race");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(6));
        let mut handles = Vec::new();
        for _ in 0..6 {
            let root = root.clone();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                blob_key(&root)
            }));
        }
        let keys: Vec<Vec<u8>> = handles.into_iter().map(|h| h.join().unwrap().expect("key")).collect();
        assert!(keys.windows(2).all(|w| w[0] == w[1]), "every racer converges on the same key");
        assert_eq!(keys[0].len(), KEY_LEN);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Probe child for `store_survives_a_process_restart`: loads the store written by the parent in a fresh
    /// process, exercising the real keychain key across process boundaries.
    #[test]
    #[ignore = "probe child; only runs as a spawned subprocess"]
    fn cross_process_probe() {
        let Some(root) = std::env::var_os("FERRO_SECRETS_PROBE") else { return };
        let root = std::path::PathBuf::from(root);
        let paths = crate::paths::Paths { root };
        match crate::auth::AccountStore::load(&paths) {
            Ok(store) => {
                let names: Vec<String> = store.accounts.iter().map(|a| a.name.clone()).collect();
                println!("probe-loaded:{}", names.join(","));
            }
            Err(e) => println!("probe-error: {e:#}"),
        }
    }

    #[test]
    fn store_survives_a_process_restart() {
        let root = test_root("restart");
        let paths = crate::paths::Paths { root: root.clone() };
        let mut store = crate::auth::AccountStore::default();
        store.upsert(crate::auth::offline("RestartProof"));
        store.save(&paths).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["secrets::tests::cross_process_probe", "--ignored", "--nocapture"])
            .env("FERRO_SECRETS_PROBE", &root)
            .output()
            .expect("spawn the probe copy of the test binary");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("probe-loaded:RestartProof"),
            "a fresh process reads the store back through the keychain key (stdout: {stdout}, stderr: {})",
            String::from_utf8_lossy(&output.stderr)
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn demo_blobs_open_in_real_roots_but_real_blobs_stay_keyed() {
        // The read side dispatches on the prefix alone: fake demo data is harmless anywhere, and a keyed blob
        // never silently degrades. The write-side scoping is covered by `demo_backend_is_deterministic...`.
        let demo_root = test_root("dispatch-demo");
        std::fs::write(demo_root.join(crate::demo::MARKER), "demo\n").unwrap();
        let real_root = test_root("dispatch-real");
        let blob = protect(b"demo bytes", &demo_root).unwrap();
        assert_eq!(unprotect(&blob, &real_root).unwrap(), b"demo bytes");
        std::fs::remove_dir_all(&demo_root).unwrap();
        std::fs::remove_dir_all(&real_root).unwrap();
    }
}
