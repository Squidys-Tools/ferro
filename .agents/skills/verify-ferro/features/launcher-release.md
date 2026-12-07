# Launcher release and updates

The portable release zip contains `ferro-ui.exe`, `ferro.dll`, `ferro.exe`, a README and licence notices. Both executables carry the ferro icon and Windows version metadata. Settings > Launcher > General shows the running version with a source link and an opt-out update check; on a real root a newer GitCafe release only opens a toast linking to the releases page, and demo mode never checks the network.

## Sub-features

- `portable-zip` builds `dist/ferro-<version>-windows-x64.zip`; the extracted UI runs from any folder and uses `%APPDATA%\ferro` unless `FERRO_HOME` is set.
- `version-resources` covers the file icon and executable Details properties on `ferro-ui.exe` and `ferro.exe`.
- `about-row` shows the core-reported version and the GitCafe source link on Settings > Launcher > General.
- `updates-toggle` persists `check_updates = false` in `config.toml`.
- `update-toast` appears only when GitCafe's latest release is newer; it links to the releases page and never downloads.

## How to get to it (user POV)

- Top bar: Settings, then the default Launcher > General section.
- A user installs ferro either by extracting the zip and double-clicking `ferro-ui.exe`, or with the Windows installer covered in [Windows installer](./installer.md).

## Driving it with verify.ps1

Preconditions:

- `powershell -File build.ps1` and `powershell -File scripts/release.ps1` have completed. `launch -Run $r -Demo` proves the Settings UI without touching the network. Use a fresh temporary extraction folder and fresh `FERRO_HOME` for the portable zip.

- **Open General.** `& $v act -Run $r -Click 705,32 -Wait 800 -Shot 20-settings-general`. The Check for updates row and the About ferro row are visible; the sidebar footer also shows `ferro 0.1.0`.
- **Toggle updates.** Click the switch in the Check for updates row at 1113,305 (use the shot to confirm the coordinate). The switch moves immediately. Save a second shot.
- **Second view.** Inspect `.verify/<run>/data/config.toml`; it contains `check_updates = false`. Save that text and the command exit code in evidence.
- **Zip contents.** Extract `dist/ferro-<version>-windows-x64.zip` to a new temp folder. It has `ferro-ui.exe`, `ferro.dll`, `ferro.exe`, `README.txt`, and `licenses/HUGEICONS-LICENSE.txt` plus `licenses/THIRD-PARTY.md` and `licenses/THIRD-PARTY-LICENSES.txt` at the zip root. The aggregate file includes crate copyright/licence texts plus Odin, stb_truetype, Rust runtime and MinGW-w64 runtime notices.
- **Portable run.** In that extraction folder run the UI with `FERRO_HOME` pointed at a fresh empty folder, screenshot the window, then close only that process. The fresh root gains launcher data such as `meta/version_manifest_v2.json`, and the demo marker is absent.
- **Executable properties.** In PowerShell read `(Get-Item ferro-ui.exe).VersionInfo` and `(Get-Item ferro.exe).VersionInfo`; FileVersion/ProductVersion match the workspace version and FileDescription is `ferro Minecraft launcher`. Extract the associated icons with `System.Drawing.Icon.ExtractAssociatedIcon` and save the images as evidence.
- **Update check.** There is intentionally no GitCafe release yet, so no real update toast can appear. The endpoint and comparison are covered by `launcher_update` unit tests; demo roots skip the check in `Core::launcher_update`.

## Gotchas

- Demo mode must stay offline. Do not try to force the update toast from a demo root.
- The zip is not a signed installer; SmartScreen or antivirus prompts are outside the app UI.
- `ferro.dll` must stay beside `ferro-ui.exe`. The CLI is independent but reads the same data root.
- The version resource uses the normal Unicode translation `040904B0`; the UTF-8 translation variant displays the raw fixed version but leaves the string fields blank in Explorer.
