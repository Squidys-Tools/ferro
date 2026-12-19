# ferro

ferro is a fast, low-memory, highly customizable Minecraft: Java Edition launcher for Windows (x64) and macOS (Apple Silicon, macOS 14+). It pairs a Rust core with a native Odin interface (Direct3D 11 on Windows, Metal on macOS).

![ferro's Home page](docs/home.png)

![An instance's Mods tab](docs/instance-mods.png)

## Supported

- Vanilla Minecraft plus Fabric, Quilt, Forge and NeoForge loaders.
- Modrinth mods, resource packs, shaders and modpacks, including `.mrpack` import/export.
- CurseForge mods, resource packs, shaders and modpacks, including CurseForge `.zip` packs.
- Managed Mojang Java runtimes, detection of system Java installs, per-instance memory and Java settings.
- Themes and a built-in theme editor.

On macOS, ferro runs Minecraft 1.19 and later natively — older versions ship only x64 native libraries and can't run natively on Apple Silicon (supporting them through Rosetta 2 translation is planned). Windows has no version restriction.

## Install

Download either release artifact from [GitCafe releases](https://git.cafe/squidllee/ferro/releases):

- `ferro-<version>-setup.exe`: the per-user installer. It does not need an administrator prompt and adds Start menu shortcuts and a per-user uninstall entry.
- `ferro-<version>-windows-x64.zip`: the portable zip. Extract every file into the same folder and run `ferro-ui.exe`; keep `ferro.dll` next to it.
- `ferro-<version>-macos-arm64.zip`: the macOS app. Unzip, copy `ferro.app` anywhere (Applications is fine), and — because ferro is distributed unsigned — run `xattr -dr com.apple.quarantine /path/to/ferro.app` **before opening it the first time**, or right-click the app and choose Open. Either step is needed only once per download. (If you already opened it once without this, copy the app again with `cp -R` or re-extract the zip, then de-quarantine the copy — macOS makes the attribute unremovable after first assessment, and opening a still-quarantined app runs it translocated from a random read-only path.)

ferro updates itself from signed releases (Stable or Nightly channel, Settings > General > Updates) and installs an update only when you choose to restart. In-app updates are currently Windows-only; on macOS, replace `ferro.app` with a newer zip.

## Status

Microsoft sign-in is pending Mojang's app-ID approval.

## Build from source

On Windows you need:

- Rust stable with the `x86_64-pc-windows-gnu` target.
- Odin; `build.ps1` finds it on `PATH` or at `%LOCALAPPDATA%\Programs\odin\odin.exe`.
- MSVC Build Tools 2022 for Odin's linker.

```powershell
git clone https://git.cafe/squidllee/ferro.git
cd ferro
rustup target add x86_64-pc-windows-gnu
powershell -NoProfile -ExecutionPolicy Bypass -File build.ps1
```

The release binaries are written to `target\release`.

On macOS (Apple Silicon) you need Rust stable with the `aarch64-apple-darwin` target, Odin dev-2026-12 on `PATH` (or `$ODIN` pointing at the binary), and full Xcode — the Metal shader toolchain is not in the Command Line Tools:

```sh
git clone https://git.cafe/squidllee/ferro.git
cd ferro
rustup target add aarch64-apple-darwin
./build-macos.sh
```

Outputs land in `target/aarch64-apple-darwin/release/`, including the assembled `ferro.app`. `scripts/release-macos.sh` produces the distribution zip in `dist/`. See [AGENTS.md](AGENTS.md) for the full build, test, release and verification commands.

## License

ferro is licensed under GPL-3.0-only. See [LICENSE](LICENSE).

The GPL does not grant permission to use the Microsoft/Azure application (client) ID, CurseForge API key or update-signing key that official ferro builds use. Forks and rebranded builds must register and use their own credentials and signing keys.

NOT AN OFFICIAL MINECRAFT PRODUCT. NOT APPROVED BY OR ASSOCIATED WITH MOJANG OR MICROSOFT.

## Privacy

See [PRIVACY.md](PRIVACY.md).
