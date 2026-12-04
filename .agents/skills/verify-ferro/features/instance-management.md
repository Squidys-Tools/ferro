# Instance management

The Instances page groups instances with optional group headers and filter chips, sorts them by name, last played, date created or play time (persisted in `config.toml`), and duplicates an instance from its details panel or Overview tab. Dropping a `.mrpack` imports it as a new instance; dropping `.jar`/`.zip` content while an instance is open installs it there as a mod, resource pack or shader pack.

## Sub-features

- Duplicate an instance, choosing whether worlds and backups come along; the copy is named `<name> (copy)` and store-backed content is hard-linked.
- Set, choose, filter and display instance groups.
- Choose and persist the Instances page sort order.
- Drag/drop local `.mrpack`, mod `.jar`, resource-pack `.zip` and shader `.zip` files; every installed file gets a toast.

## How to get to it (user POV)

Open **Instances** for the grid, group chips and sort control. Select a card for the details panel's copy button, or double-click a card and use **Overview → Duplicate instance**. The group field is under the instance's **Settings** tab. Drop files anywhere on the window; content files only install when an instance page is open.

## Driving it with verify.ps1

Preconditions: fresh build; `launch -Run $r -Demo`; `doctor` passes. All coordinates are for the default window.

- **Groups/sorting.** Click Instances (547,32). The group chips are below the type filters, the sort control is above them, and group headers appear in the grid. Click a group chip or a sort segment, screenshot the result, and inspect `data/config.toml` after changing the sort. Relaunching without `-Demo` keeps the choice.
- **Duplicate.** On Instances, click the first card once (155,375), then the copy button in the details panel (around 1010,722; confirm in the screenshot). In the dialog leave worlds on or off as needed and click **Duplicate**. The copy opens as `<name> (copy)`; compare both `instance.toml` files and content files on disk.
- **Settings group.** Open an instance, click Settings (648,205), type in the Group field (337,379) or click an existing-group chip, then Save. `instance.toml` contains `group = "..."`.
- **Dropped content.** Create fixture archives with the right marker entries (`fabric.mod.json`, `pack.mcmeta`, `shaders/x`). Open an instance, then `act -DropFiles mod.jar,pack.zip,shader.zip -Wait 1500 -Shot ...`; shoot again after about 4 s to catch the queued toast. Inspect the instance `content.json` and the `mods/`, `resourcepacks/` and `shaderpacks/` files.
- **Dropped modpack.** Create a `.mrpack` whose `modrinth.index.json` has no download entries and whose overrides contain local files. From any page `act -DropFiles pack.mrpack -Wait 2500 -Shot ...`; a new instance with the pack name appears. Inspect its `instance.toml`, `content.json` and copied override files.

## Gotchas

- A real cross-process `WM_DROPFILES` cannot be posted because the HGLOBAL belongs to the sender. `-DropFiles` uses the env-gated test hook; it and the real `WM_DROPFILES` handler both call `handle_drop_paths`.
- Dropped `.jar`/`.zip` files need an open instance page; otherwise the toast explains that an instance must be opened first.
- Toasts queue when several files are dropped together, so later ones appear only after the earlier toast times out.
