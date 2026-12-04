#[allow(dead_code)]
#[path = "src/archive.rs"]
mod archive;

use std::path::{Path, PathBuf};

use archive::PayloadEntry;

fn main() {
    embed_resources();
    build_payload();
}

fn embed_resources() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let root = manifest
        .join("../..")
        .canonicalize()
        .expect("workspace root");
    let template = root.join("assets/app.rc.in");
    let icon = root.join("assets/ferro.ico");
    println!("cargo:rerun-if-changed={}", template.display());
    println!("cargo:rerun-if-changed={}", icon.display());
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let version = std::env::var("CARGO_PKG_VERSION").expect("package version");
    let mut parts = [0u32; 4];
    for (i, part) in version
        .split(['+', '-'])
        .next()
        .unwrap_or("0")
        .split('.')
        .take(4)
        .enumerate()
    {
        parts[i] = part.parse().unwrap_or(0);
    }
    let comma = parts.map(|p| p.to_string()).join(",");
    let icon = icon
        .canonicalize()
        .expect("app icon")
        .to_string_lossy()
        .replace('\\', "/");
    let rc = std::fs::read_to_string(&template)
        .expect("resource template")
        .replace("@VERSION_COMMA@", &comma)
        .replace("@VERSION@", &version)
        .replace("@DESCRIPTION@", "ferro installer")
        .replace("@INTERNAL_NAME@", "ferro-setup")
        .replace("@FILENAME@", "ferro-setup.exe")
        .replace("@ICON_PATH@", &icon);
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("out dir")).join("ferro-setup.rc");
    std::fs::write(&out, rc).expect("write resource script");
    embed_resource::compile(&out, embed_resource::NONE)
        .manifest_required()
        .expect("embed ferro-setup.exe resources");
}

fn build_payload() {
    println!("cargo:rerun-if-env-changed=FERRO_INSTALLER_PAYLOAD_DIR");
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("out dir")).join("payload.bin");
    let entries = match std::env::var("FERRO_INSTALLER_PAYLOAD_DIR") {
        Ok(dir) if !dir.trim().is_empty() => {
            let dir = PathBuf::from(dir);
            println!("cargo:rerun-if-changed={}", dir.display());
            let mut entries = Vec::new();
            collect_payload(&dir, &dir, &mut entries).expect("collect installer payload");
            entries.sort_by(|a, b| a.path.cmp(&b.path));
            entries
        }
        _ => Vec::new(),
    };
    std::fs::write(out, archive::encode(&entries)).expect("write installer payload");
}

fn collect_payload(
    root: &Path,
    dir: &Path,
    entries: &mut Vec<PayloadEntry>,
) -> std::io::Result<()> {
    let mut children = std::fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    children.sort_by_key(|entry| entry.file_name());
    for child in children {
        let path = child.path();
        println!("cargo:rerun-if-changed={}", path.display());
        if child.file_type()?.is_dir() {
            collect_payload(root, &path, entries)?;
        } else if child.file_type()?.is_file() {
            let relative = path
                .strip_prefix(root)
                .expect("payload child")
                .iter()
                .map(|part| part.to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            archive::validate_archive_path(&relative).expect("valid payload path");
            entries.push(PayloadEntry {
                path: relative,
                data: std::fs::read(&path)?,
            });
        }
    }
    Ok(())
}
