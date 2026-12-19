//! Platform glue the rest of the core uses instead of touching OS APIs directly. `windows.rs` is the Win32
//! implementation; `macos.rs` is the macOS one. The public surface is the facade below, so call sites say
//! `crate::sys::...` and never care which OS they compile for.
//!
//! Locking and filesystem mechanics live in `crate::filelock` and `crate::fs`; this module is process info,
//! hardware/OS strings, shell integration (open URL, trash), secrets and the case-folding key every
//! file-name comparison must route through.

#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

// Explicit re-exports (not a glob) so the fold helpers defined here can share implementation pieces with the
// platform modules without name collisions.
#[cfg(target_os = "macos")]
pub(crate) use macos::{
    cpu_name, current_username, free_disk_bytes, gpu_names, link_count, open_url, os_version, physical_memory_mb, process_creation_time, process_running,
    protect, recycle, stop_inheriting_std_handles, total_memory_mb, unprotect,
};
#[cfg(windows)]
pub(crate) use windows::{
    cpu_name, current_username, free_disk_bytes, gpu_names, link_count, open_url, os_version, physical_memory_mb, process_creation_time, process_running,
    protect, recycle, stop_inheriting_std_handles, total_memory_mb, unprotect,
};

/// Path/classpath list separator for this platform (`;` on Windows, `:` elsewhere). Used for Java `-cp`
/// arguments and Mojang's `${classpath_separator}` substitution.
pub(crate) const CLASSPATH_SEPARATOR: char = if cfg!(windows) { ';' } else { ':' };

/// The host OS name in Mojang's rule vocabulary: every `os.name` in version metadata rules and every key of
/// the legacy `natives` classifier maps uses this spelling. macOS is the legacy `"osx"`, *not* "macos" —
/// the natives classifier *values* (`natives-macos`) spell it the modern way, but rule names and map keys
/// never changed. Rust target names don't line up with this table (`"macos"` vs `"osx"`), so it is mapped
/// explicitly rather than derived.
#[cfg(windows)]
pub(crate) const MOJANG_OS_NAME: &str = "windows";
#[cfg(target_os = "macos")]
pub(crate) const MOJANG_OS_NAME: &str = "osx";
#[cfg(target_os = "linux")]
pub(crate) const MOJANG_OS_NAME: &str = "linux";
// Off the three supported desktop targets there is no correct name: rules simply never match by os name.
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub(crate) const MOJANG_OS_NAME: &str = "unknown";

/// Folds a file name or path-ish string into the key every case-insensitive comparison in ferro routes through.
/// The key is only for comparison, never for the name shown or written.
///
/// - Windows: NTFS/`CompareStringOrdinal` semantics — each UTF-16 unit is uppercased with Windows' simple 1:1
///   table (`RtlUpcaseUnicodeChar`), which notably does *not* fold `ß` to `SS` (Rust's Unicode lowercase would).
/// - macOS: APFS is case-insensitive but Unicode-normalization-aware, so a name written in NFC and one written
///   in NFD are the *same file*. The key is therefore NFD-normalized first, then simple-uppercased per UTF-16
///   unit (approximating Unicode simple case folding: units whose full uppercase is a single BMP character are
///   mapped; multi-character expansions such as `ß`→`SS` and astral characters are left unchanged, matching the
///   Windows table for the overwhelmingly ASCII names mod files actually have). It is not a byte-exact copy of
///   APFS's normalization (which excludes a few Unicode ranges); that is harmless because keys are only ever
///   compared against other keys produced here, never against names the filesystem itself reports in a canonical
///   form — and case-insensitive APFS lookups are performed by the filesystem, not by string comparison.
///
/// Do not add case comparisons elsewhere (`to_lowercase`/`to_uppercase` on file names or paths); route them
/// here. Two legacy exceptions are internal and self-consistent: `gc::key` (its keys are built and compared
/// only inside gc) — ported onto this helper anyway — and per-path prefix logic in launcher_import.
pub(crate) fn fold_key(text: &str) -> String {
    #[cfg(windows)]
    {
        windows_uppercase(text)
    }
    #[cfg(not(windows))]
    {
        imp::fold_key(text)
    }
}

/// Byte-oriented form of `fold_key` for unix paths, where a file name is a byte string that need not be valid
/// UTF-8. Each maximal valid-UTF-8 span is folded exactly like `fold_key` (NFD + simple uppercase); invalid
/// bytes pass through unchanged. Keys built this way are still only ever compared against other keys, so the
/// exact treatment of invalid bytes matters only for distinctness — and distinct byte strings always produce
/// distinct keys (the fold never *introduces* invalid bytes, so a valid span can never collide with passthrough
/// bytes). On macOS this is theoretical armor: APFS refuses invalid-UTF-8 names at the VFS layer, so in
/// practice every span is the whole name.
#[cfg(unix)]
pub(crate) fn fold_key_bytes(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(valid) => {
                out.extend_from_slice(fold_key(valid).as_bytes());
                break;
            }
            Err(err) => {
                let valid_up_to = err.valid_up_to();
                if valid_up_to > 0 {
                    // The prefix is valid UTF-8 by the contract of `valid_up_to`.
                    let span = std::str::from_utf8(&rest[..valid_up_to]).expect("valid_up_to prefix is valid UTF-8");
                    out.extend_from_slice(fold_key(span).as_bytes());
                }
                let bad = err.error_len().unwrap_or(rest.len() - valid_up_to);
                out.extend_from_slice(&rest[valid_up_to..valid_up_to + bad]);
                rest = &rest[valid_up_to + bad..];
            }
        }
    }
    out
}

// Windows-domain folding used inside Windows-domain path keys (launcher_import) and for raw UTF-16 names that
// may hold unpaired surrogates (valid file names on both NTFS and APFS; in-place because surrogate pairs must
// stay exactly as they are). These are intentionally the *same implementation* as `fold_key` on every platform:
// they compare names the way NTFS would, which is a property of the data (paths imported from Windows
// launchers), not of the host OS. Note the in-place form cannot apply NFD normalization (it can change length),
// so it is the right key only for paths that are already normalized the same way.
pub(crate) fn windows_uppercase(text: &str) -> String {
    imp::windows_table_fold(text)
}

// The raw-unit form is Windows-domain only: unpaired surrogates exist in NTFS names, while unix names are
// byte strings compared through `fold_key`'s text form. Its only caller (`launcher_import::path_key`) is
// cfg(windows), so the wrapper is too.
#[cfg(windows)]
pub(crate) fn windows_uppercase_units(units: &mut [u16]) {
    imp::windows_table_fold_units(units);
}

/// Shared, pure-Rust pieces of the folding implementation. `windows_table_fold*` uses Unicode simple case
/// folding semantics approximated per UTF-16 unit; on Windows the platform implementation overrides it with the
/// authoritative `RtlUpcaseUnicodeChar` table.
pub(crate) mod imp {
    /// Simple-uppercase one UTF-16 unit in place. BMP characters whose full uppercase is a single BMP character
    /// are uppercased; anything else (surrogate units, astral characters, multi-character expansions like
    /// `ß`→`SS`, or characters whose uppercase left the BMP) is unchanged. This is close to Windows'
    /// `RtlUpcaseUnicodeChar` for ASCII and Latin-1-heavy mod file names; the authoritative table is used on
    /// Windows itself (which is why this fallback only exists off Windows).
    #[cfg(not(windows))]
    pub(crate) fn fold_unit(unit: u16) -> u16 {
        let Some(c) = char::from_u32(unit as u32) else {
            return unit; // unpaired surrogate: not a character, stays as-is
        };
        let mut upper = c.to_uppercase();
        let (Some(first), None) = (upper.next(), upper.next()) else {
            return unit; // multi-character expansion (ß → SS): simple folding leaves it unchanged
        };
        let mut buf = [0u16; 2];
        match first.encode_utf16(&mut buf).len() {
            1 => buf[0],
            _ => unit, // uppercase left the BMP: unchanged, like the Windows table
        }
    }

    #[cfg(windows)]
    pub(crate) fn windows_table_fold_units(units: &mut [u16]) {
        // The authoritative Windows simple-uppercase table.
        use windows_sys::Wdk::System::SystemServices::RtlUpcaseUnicodeChar;
        for unit in units.iter_mut() {
            *unit = unsafe { RtlUpcaseUnicodeChar(*unit) };
        }
    }

    #[cfg(not(windows))]
    pub(crate) fn windows_table_fold_units(units: &mut [u16]) {
        for unit in units.iter_mut() {
            *unit = fold_unit(*unit);
        }
    }

    pub(crate) fn windows_table_fold(text: &str) -> String {
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        windows_table_fold_units(&mut wide);
        String::from_utf16(&wide).expect("1:1 UTF-16 uppercasing keeps valid surrogate pairs")
    }

    #[cfg(not(windows))]
    pub(crate) fn fold_key(text: &str) -> String {
        use unicode_normalization::UnicodeNormalization;
        windows_table_fold(&text.nfd().collect::<String>())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn simple_fold_matches_windows_table_shape() {
            assert_eq!(windows_table_fold("loom-api-ünïcode.jar"), "LOOM-API-ÜNÏCODE.JAR");
            // ß has no single-character uppercase: it does *not* become SS or ẞ.
            assert_eq!(windows_table_fold("ß-mod.jar"), "ß-MOD.JAR");
            assert_eq!(windows_table_fold("ẞ-mod.jar"), "ẞ-MOD.JAR");
            assert_ne!(windows_table_fold("ẞ-mod.jar"), windows_table_fold("ß-mod.jar"));
        }

        // `fold_unit` is the pure-Rust fallback table and only exists off Windows (Windows folds through
        // `RtlUpcaseUnicodeChar`, which the other test exercises end-to-end).
        #[cfg(not(windows))]
        #[test]
        fn fold_units_leave_surrogates_and_expansions_alone() {
            assert_eq!(fold_unit(0xD800), 0xD800, "lone surrogates are not characters");
            assert_eq!(fold_unit('ß' as u16), 'ß' as u16);
            assert_eq!(fold_unit('ü' as u16), 'Ü' as u16);
            assert_eq!(fold_unit('a' as u16), 'A' as u16);
        }
    }
}
