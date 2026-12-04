# Modpacks

Users can install a Modrinth modpack as a new instance from Browse or from the New instance dialog, export an instance as a `.mrpack` with config/local-file choices, import that file as a new instance, and update a Modrinth pack instance after seeing which pack files will be added, replaced and removed. Files the user added at other paths are left alone.

## Sub-features

- Browse → Modpacks: Install uses the newest version; Versions chooses a specific version. Both create and open a new instance.
- New instance → Modpack opens Browse on the Modpacks tab; New instance → Import opens the `.mrpack` picker.
- Instance Overview → Export as modpack (or the header share button) opens export options, then a save dialog.
- Instance Overview for a Modrinth pack: Check for pack update, inspect the change summary/list, then confirm Update modpack.

## How to get to it (user POV)

Open Browse and choose the Modpacks tab, or open an instance and use Overview. Installed pack mods remain visible on the Mods tab.

## Driving it with verify.ps1

Preconditions: fresh demo run, `doctor` clean, window 1184x792.

1. Home → Browse (619,32) → Modpacks tab (320,220). Screenshot the grid.
2. Click Kitchen Sink Install (97,416). Wait for the instance page and the `Created Kitchen Sink` toast. Confirm with `verify.ps1 cli -Run <id> list` and the new `instances/kitchen-sink-*` folder.
3. Back to Browse, use Versions (208,416 on the first card), then Install on a row; this is the specific-version path and creates another instance.
4. Instances → open `Kitchen Sink` (the generated one, not the copy if names collide) → Overview. Click Check for pack update in the pack details row. Screenshot the added/updated/removed preview, then click Update modpack. After the toast, screenshot the new pack version. Confirm `instance.toml`, `config/kitchen-sink.toml`, and that `config/user-added.toml` still exists. `verify.ps1 cli -Run <id> modpack update kitchen-sink` should print that the pack is up to date.
5. On the updated instance click Export as modpack → Export.... In the options dialog leave both toggles on for a full export, or turn one off to test the option, then click Export.... The native save dialog is not owned by `ferro-ui.exe`; once it has focus use normal foreground keyboard automation (for example `SendKeys`) to type an output path under `.verify/<id>/` and press Enter. This is the documented native-dialog workaround, not a skip of the UI path.
6. Inspect the `.mrpack` as a zip: `modrinth.index.json` plus `overrides/`; with local files off, demo Modrinth content is absent from overrides (demo URLs are intentionally outside the mrpack allow-list). Import it through New instance → Import. The native open dialog uses the same keyboard workaround. Confirm the new instance folder and that `content.json` entries have catalog `project_id`/`version_id` values rather than only local filenames.

## Gotchas

- Importing a pack locally exported from demo data must stay offline; catalog files are re-identified by hash. If imported content titles degrade to filenames, that regression is back.
- A pack update is not the per-mod Update all operation: it replaces files belonging to the old pack version. Mods/configs at other paths survive; when the new pack introduces a path already occupied by one of those user files, the preview marks it `conflict` / `keeping your file` and apply leaves the user file in place.
- Installing another version of a pack intentionally creates another instance; it is not the update flow.
- The New instance → Modpack type is a shortcut to Browse → Modpacks because installing a pack always creates a new instance.
