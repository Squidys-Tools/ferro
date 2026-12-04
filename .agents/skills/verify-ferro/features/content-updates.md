# Content updates

Users can check an instance's mods, resource packs and shaders for newer compatible versions, update one row, or update everything. Updating preserves whether the original file was a dependency and refreshes titles, icons and versions in the installed-content list.

## Sub-features

- Check for updates from the Mods, Resource packs or Shaders tab. The operation is instance-wide even though the button appears on each content tab.
- Rows with an update show the current version, an arrow and the new version, plus a small refresh action that updates only that project.
- Update all (n) applies every available update and reports completion with a toast.

## How to get to it (user POV)

Open an instance, choose Mods (or another content tab), use Check for updates, then either a row's update action or Update all.

## Driving it with verify.ps1

Preconditions: fresh demo run, `doctor` clean, window 1184x792.

1. Instances (547,32), search `Survival Plus` (702,159), double-click its card (155,276), then open Mods (268,205).
2. Screenshot the list before checking. Click Check for updates at (908,261). Demo Survival Plus should report two updates.
3. Scroll/search so a row with an update arrow is visible. Click that row's small refresh button (38 px square immediately left of the enabled toggle; at the default row layout its center is `row.x + row.w - 72`). Only that update disappears; Update all (1) remains. Screenshot before and after.
4. Click Update all. Wait for the `Content updated` toast, screenshot the list, then use Check for updates again; it should become Up to date.
5. Save a second view with `target\release\ferro.exe --root .verify\<id>\data updates survival-plus` (capture stdout, stderr and exit code) and inspect the version numbers in `instances/survival-plus/content.json`.

## Gotchas

- `verify.ps1 cli` in Windows PowerShell 5.1 can surface native stderr as a `NativeCommandError` even when the command exits zero. For evidence files, invoking `target\release\ferro.exe` directly with output redirection is clearer.
- The update operation applies to all content kinds, not just the tab where the button was pressed.
- Content belonging to a modpack can still be updated individually; the pack-update flow later replaces pack-owned files with the versions required by the newer pack.
