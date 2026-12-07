# Windows installer

`dist/ferro-<version>-setup.exe` installs Ferro for the current Windows user without an administrator prompt. The default location is `%LOCALAPPDATA%\Programs\Ferro`; setup always creates a Start menu shortcut, can optionally create a desktop shortcut, writes a Windows Settings > Apps uninstall entry under HKCU, upgrades an existing install in place, and refuses to install over a running installed `ferro-ui.exe`. Uninstall removes program files, shortcuts and the registry entry while keeping the ferro data root unless the user explicitly chooses delete-data.

## Sub-features

- Interactive install with editable location, desktop shortcut checkbox (off by default), progress, and Launch Ferro on finish.
- Silent install with `/S`; `/D=<dir>` or `/D <dir>` overrides the target, and `/desktop` opts into the desktop shortcut.
- HKCU `Software\Microsoft\Windows\CurrentVersion\Uninstall\Ferro` contains name, version, publisher, icon, estimated size and normal/quiet uninstall commands.
- Running setup over an existing install replaces payload files in place and removes files no longer shipped, while unknown files in the folder are left alone.
- `/uninstall` removes the install; interactive uninstall has a delete-data checkbox, silent uninstall can use `/S /delete-data`. The checkbox/flag honours `FERRO_HOME` when set, otherwise `%APPDATA%\ferro`, and refuses a custom folder that does not look like a ferro data root.

## How to get to it (user POV)

Download `ferro-<version>-setup.exe` next to the portable zip and double-click it. The default Install button uses `%LOCALAPPDATA%\Programs\Ferro`. Windows Settings > Apps > Installed apps > Ferro uninstalls it; the uninstaller keeps user data unless the delete-data box is ticked.

## Driving it with verify.ps1

Preconditions: `powershell -File scripts/release.ps1` completed. The installer is a native Win32 window, not the ferro immediate-mode UI, so `verify.ps1` does not launch or inspect it; use `scripts/ui-shot.ps1` (PrintWindow) for screenshots and the file system/registry for side effects. Unlike the owner-drawn ferro UI, setup uses real child button controls; click them in test harnesses with `ChildWindowFromPoint` plus `BM_CLICK`, not mouse messages sent to the top-level window. Save everything under `.verify/installer-proof/evidence/`. At the default installer layout the Install/Uninstall/Finish button centre is 377,293 and Cancel is 482,293.

- **Silent install.** `Start-Process -Wait -PassThru <setup> -ArgumentList '/S','/D=C:\path\to\target'`; exit must be 0. Inspect the target recursively, `reg query HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\Ferro`, and the shortcut at `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Ferro\Ferro.lnk`.
- **Running-app refusal.** Start the installed `ferro-ui.exe` with a disposable `FERRO_HOME`, run silent setup over the same target, and expect exit 1 with no file replacement. Close only that started process before continuing.
- **Upgrade.** Run the same silent setup over the target again. Exit must be 0; `.ferro-install.json` still records the current version and payload files are present.
- **Interactive install.** Start setup without arguments with a disposable `FERRO_HOME` in its environment. Screenshot the first page, click 377,293 (Install), screenshot the completion state, then click 377,293 (Finish) with Launch Ferro checked. The installed `%LOCALAPPDATA%\Programs\Ferro\ferro-ui.exe` should open; screenshot it through PrintWindow and close only that process.
- **Uninstall keeping data.** Record the data root contents/hash before uninstall. Run `<target>\uninstall.exe` with `/uninstall /S` (or no `/S` and click 377,293 twice for the interactive path). Wait for the copied uninstaller to finish. The target folder, shortcuts and registry key must be gone; the data root must be unchanged.
- **Uninstall deleting data.** Use only a disposable data root. Reinstall to a disposable target, set `FERRO_HOME` to that root for the uninstaller process, then run `<target>\uninstall.exe /uninstall /S /delete-data`. The disposable root must be gone. Never point this test at the user's real `%APPDATA%\ferro`.

## Gotchas

- The real `uninstall.exe` cannot delete itself while it is running. It copies itself to `%TEMP%\ferro-uninstall-*.exe` and exits; the copy performs the uninstall, so scripted checks must wait for the registry key or target folder to disappear rather than trusting the first process lifetime.
- Put `/D` last when using the separate `/D <path>` form: it consumes the rest of the command line so paths with spaces work. `/D=C:\path` must reach setup as one quoted argument if the path contains spaces.
- The installer is not signed, so SmartScreen behaviour is unchanged.
- Do not use the real `%APPDATA%\ferro` for delete-data verification. A keep-data test may inspect it read-only; a delete-data test must use a disposable `FERRO_HOME`.
