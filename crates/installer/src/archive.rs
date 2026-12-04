//! Tiny uncompressed payload format shared by the build script and the installer.

use std::path::{Component, Path, PathBuf};

pub const MAGIC: &[u8; 8] = b"FRINST01";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PayloadEntry {
    pub path: String,
    pub data: Vec<u8>,
}

pub fn encode(entries: &[PayloadEntry]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for entry in entries {
        out.extend_from_slice(&(entry.path.len() as u32).to_le_bytes());
        out.extend_from_slice(&(entry.data.len() as u64).to_le_bytes());
        out.extend_from_slice(entry.path.as_bytes());
        out.extend_from_slice(&entry.data);
    }
    out
}

pub fn decode(bytes: &[u8]) -> Result<Vec<PayloadEntry>, String> {
    let mut cursor = Cursor { bytes, pos: 0 };
    if cursor.take(MAGIC.len())? != MAGIC {
        return Err("payload is not a ferro installer archive".to_string());
    }
    let count = cursor.u32()? as usize;
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        let path_len = cursor.u32()? as usize;
        let data_len = cursor.u64()? as usize;
        let path = String::from_utf8(cursor.take(path_len)?.to_vec())
            .map_err(|_| "payload path is not UTF-8".to_string())?;
        validate_archive_path(&path)?;
        let data = cursor.take(data_len)?.to_vec();
        entries.push(PayloadEntry { path, data });
    }
    if cursor.pos != bytes.len() {
        return Err("payload has trailing bytes".to_string());
    }
    Ok(entries)
}

struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| "payload length overflow".to_string())?;
        if end > self.bytes.len() {
            return Err("payload is truncated".to_string());
        }
        let out = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(out)
    }

    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(
            self.take(4)?
                .try_into()
                .map_err(|_| "payload is truncated")?,
        ))
    }

    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(
            self.take(8)?
                .try_into()
                .map_err(|_| "payload is truncated")?,
        ))
    }
}

/// Archive paths are portable relative paths using `/`. Reject anything that could escape the target.
pub fn validate_archive_path(path: &str) -> Result<(), String> {
    if path.is_empty() || path.len() > 240 {
        return Err("payload path is empty or too long".to_string());
    }
    if path.contains('\\') {
        return Err(format!("payload path {path:?} uses backslashes"));
    }
    let as_path = Path::new(path);
    if as_path.is_absolute()
        || as_path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(format!(
            "payload path {path:?} is not a plain relative file path"
        ));
    }
    Ok(())
}

pub fn target_path(root: &Path, archive_path: &str) -> Result<PathBuf, String> {
    validate_archive_path(archive_path)?;
    let mut out = root.to_path_buf();
    for part in archive_path.split('/') {
        out.push(part);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_round_trips() {
        let entries = vec![
            PayloadEntry {
                path: "ferro-ui.exe".into(),
                data: b"ui".to_vec(),
            },
            PayloadEntry {
                path: "licenses/THIRD-PARTY.md".into(),
                data: b"licenses".to_vec(),
            },
        ];
        let decoded = decode(&encode(&entries)).expect("decode");
        assert_eq!(decoded, entries);
    }

    #[test]
    fn archive_rejects_traversal() {
        for path in [
            "../evil.exe",
            "licenses/../evil.exe",
            "/evil.exe",
            "C:/evil.exe",
            "a\\b.exe",
            "",
        ] {
            assert!(
                validate_archive_path(path).is_err(),
                "{path} should be invalid"
            );
        }
        assert!(validate_archive_path("licenses/THIRD-PARTY.md").is_ok());
    }

    #[test]
    fn decode_rejects_truncated_payload() {
        let bytes = encode(&[PayloadEntry {
            path: "a.txt".into(),
            data: b"abc".to_vec(),
        }]);
        assert!(decode(&bytes[..bytes.len() - 1]).is_err());
    }
}
