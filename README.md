# ferro

ferro is a fast, low-memory, highly customizable Minecraft: Java Edition launcher for Windows. It pairs a Rust core with a native Odin/Direct3D 11 interface.

![ferro's Home page](docs/home.png)

![An instance's Mods tab](docs/instance-mods.png)

## Supported

- Vanilla Minecraft plus Fabric, Quilt, Forge and NeoForge loaders.
- Modrinth mods, resource packs, shaders and modpacks, including `.mrpack` import/export.
- CurseForge mods, resource packs, shaders and modpacks, including CurseForge `.zip` packs.
- Managed Mojang Java runtimes, detection of system Java installs, per-instance memory and Java settings.
- Themes and a built-in theme editor.

## Install

Download either release artifact from [GitCafe releases](https://git.cafe/squidllee/ferro/releases):

- `ferro-<version>-setup.exe`: the per-user installer. It does not need an administrator prompt and adds Start menu shortcuts and a per-user uninstall entry.
- `ferro-<version>-windows-x64.zip`: the portable zip. Extract every file into the same folder and run `ferro-ui.exe`; keep `ferro.dll` next to it.

The updater has Stable and Nightly channels. Stable follows ordinary releases, while Nightly follows both ordinary releases and prerelease builds; a build starts on the channel matching its own version kind.
You can change the channel or disable automatic checks in Settings > General > Updates.
When enabled, ferro checks for updates and downloads them in the background, then installs one only when you choose to restart.
The SHA256SUMS signature is checked before download, and the release zip's hash is checked before installation.

## Status

Microsoft sign-in is pending Mojang's app-ID approval.

## Build from source

You need:

- Rust stable with the `x86_64-pc-windows-gnu` target.
- Odin; `build.ps1` finds it on `PATH` or at `%LOCALAPPDATA%\Programs\odin\odin.exe`.
- MSVC Build Tools 2022 for Odin's linker.

```powershell
git clone https://git.cafe/squidllee/ferro.git
cd ferro
rustup target add x86_64-pc-windows-gnu
powershell -NoProfile -ExecutionPolicy Bypass -File build.ps1
```

The release binaries are written to `target\release`. See [AGENTS.md](AGENTS.md) for the full build, test, release and verification commands.

## License

ferro is licensed under GPL-3.0-only. See [LICENSE](LICENSE).

The GPL does not grant permission to use ferro's Microsoft/Azure application (client) ID, CurseForge API key or update-signing key. Forks and rebranded builds must register and use their own credentials and signing keys.

NOT AN OFFICIAL MINECRAFT PRODUCT. NOT APPROVED BY OR ASSOCIATED WITH MOJANG OR MICROSOFT.

## Privacy

See [PRIVACY.md](PRIVACY.md).
