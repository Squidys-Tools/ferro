//! Platform-neutral test helpers. The installer proper is Win32-only, but the payload archive and manifest
//! (and their tests) are platform-neutral, so their shared helpers must not live behind `cfg(windows)`.

pub fn temp_test_dir(name: &str) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_UNIQUE_SUFFIX: AtomicU64 = AtomicU64::new(0);

    let unique = format!(
        "ferro-installer-{name}-{}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        NEXT_UNIQUE_SUFFIX.fetch_add(1, Ordering::Relaxed)
    );
    std::env::temp_dir().join(unique)
}
