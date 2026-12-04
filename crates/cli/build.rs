use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let root = manifest.join("../..").canonicalize().expect("workspace root");
    let template = root.join("assets/app.rc.in");
    let icon = root.join("assets/ferro.ico");
    println!("cargo:rerun-if-changed={}", template.display());
    println!("cargo:rerun-if-changed={}", icon.display());
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let version = std::env::var("CARGO_PKG_VERSION").expect("package version");
    let mut parts = [0u32; 4];
    for (i, part) in version.split(['+', '-']).next().unwrap_or("0").split('.').take(4).enumerate() {
        parts[i] = part.parse().unwrap_or(0);
    }
    let comma = parts.map(|p| p.to_string()).join(",");
    let icon = icon.canonicalize().expect("app icon").to_string_lossy().replace('\\', "/");
    let rc = std::fs::read_to_string(&template)
        .expect("resource template")
        .replace("@VERSION_COMMA@", &comma)
        .replace("@VERSION@", &version)
        .replace("@DESCRIPTION@", "ferro Minecraft launcher")
        .replace("@INTERNAL_NAME@", "ferro")
        .replace("@FILENAME@", "ferro.exe")
        .replace("@ICON_PATH@", &icon);
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("out dir")).join("ferro.rc");
    std::fs::write(&out, rc).expect("write resource script");
    embed_resource::compile(&out, embed_resource::NONE).manifest_required().expect("embed ferro.exe resources");
}
