# ferro verification map

This folder is the maintained source for verifying what a ferro user can do. Read this index before driving the app, then use the matching feature file as the recipe.

## Baseline preconditions

- Fresh build: `powershell -File build.ps1`, then `verify.ps1 launch -Run <id> -Demo`: the offline demo root (17 instances, 4 accounts, fake catalog and launches). Use a real root (no flag or `-Seed`) only when the change touches downloads, real Modrinth/Mojang data or the real JVM, and say which root you used.
- `verify.ps1 doctor -Run <id>` passes with no WARN, at the default window size (client 1184x792 logical).
- Real roots only: network access to Mojang, Fabric/Quilt meta and Modrinth.
- Only drive windows started by this helper; never the user's `%APPDATA%\ferro` launcher.

## Driving conventions

- `$v = ".agents/skills/verify-ferro/verify.ps1"`. All coordinates are logical client pixels and match screenshot pixels.
- Screenshot before trusting a coordinate. Layouts reflow with the window size, and grids and lists move as content loads.
- Start each recipe from the Home page of a fresh run unless its preconditions say otherwise.
- Use `verify.ps1 cli` for preconditions and for the second view of a result, never to perform the action under test.
- Do CLI setup **before** `launch`. The UI reads instances at startup and doesn't watch the folder, so an instance created with `cli` while the UI runs stays invisible until a relaunch (`stop`, then `launch` with the same `-Run`; data is kept unless you `-Purge`). Seen 2026-12-03.

## Proof and skip reporting

- Screenshots of the action (or the filled-in form) and of the resulting state, in `.verify/<id>/evidence/`, numbered in order.
- A CLI or file view of every side effect, saved as text in the same folder with its exit code.
- Name the feature file and the entry point you used. An entry point you didn't drive is unverified, even if another path to the same feature passed.
- If a precondition can't be met (network down, no Java download, Modrinth result missing), report the failing step and the reason. Never weaken the journey.

## Feature entry contract

Each feature file has an H1, one paragraph on the user-visible behaviour, then four H2s in this order: `Sub-features`, `How to get to it (user POV)`, `Driving it with verify.ps1` (starting with `Preconditions:`), `Gotchas`.

## Features

- [NeoForge and Forge instances](./loader-forge-neoforge.md): loader choices in create/settings, demo installs, installer caching and the real NeoForge launch proof. **Proven on demo data and a real network run, 2026-12-04.**
- [Create an instance](./create-instance.md): New instance dialog from Home and Instances, scratch path with name/version/loader, the result on the Instances page and on disk. **Proven on a real root and on demo data, 2026-12-03.**
- [Instance settings](./instance-settings.md): the instance Settings tab: rename, version/loader, memory, save/revert, persisted to `instance.toml`.
- [Browse and install content](./browse-install.md): Browse page, target instance, kind tabs, Modrinth search, Install with dependencies, and the Mods tab of the instance. **Proven on demo data, 2026-12-03.**
- [Launch a game](./launch.md): Launch from Home/Instances/instance page, progress, running and closed states, play stats, crash exit, game mode (hide/tray). **Instance-page launch proven on demo data, 2026-12-03.**
- [Delete an instance](./delete-instance.md): Overview danger zone, confirmation dialog, folder removed.
- [Servers](./servers.md): the instance Servers tab: `servers.dat` entries, live status, add/edit/remove, and direct server launch. Uses demo data. **Proven on demo data, 2026-12-04.**
- [Instance management](./instance-management.md): duplicate instances, instance groups, persisted sorting, and drag/drop of `.mrpack` or local content files. **Proven on demo data, 2026-12-04.**
- [Window resizing](./resize.md): live layout while resizing from every edge, correct small/large/maximized layouts, minimize/restore and game-mode GPU restart. **Edge timings and window states proven on demo data, 2026-12-04.**
- [Worlds and screenshots](./worlds-screenshots.md): the Screenshots and Worlds tabs: thumbnails, copying/opening/deleting screenshots, backup listing, copy/replace restores, deleting backups. Uses demo data. **Proven on demo data on 2026-12-04.**
- [Logs and crash help](./logs.md): the Logs tab: log picker, problems with fixes (install a missing mod), filters and search, copy, clear, live follow, the crash toast. Uses demo data (`ferro demo`). **Proven on demo data on 2026-12-04.**
- [Skin library](./skins.md): Settings > Skins local PNG library, previews, classic/slim override, per-account selection, rename, delete and drag/drop import. **Proven on demo data, 2026-12-04.**
- [Java management](./java.md): Settings > Java runtime list, repair/remove, detected system Java, and the instance Java picker with version warnings. **Proven on demo data on 2026-12-04.**
- [Performance measurement](./performance.md): repeatable startup, memory, idle-CPU and binary-size measurement on demo data. **Proven on demo data, 2026-12-04.**
- [Launcher General settings](./settings-general.md): game-start behaviour, animation duration, and the avatar menu quick settings. **Proven on demo data, 2026-12-04.**
- [Appearance and the theme editor](./appearance-theme-editor.md): theme picker, broken/worst-case themes, Ctrl+Alt+A reset, live editor, slots, picking, save/import/export. **Proven on demo data, 2026-12-04.**
- [Storage cleanup](./storage.md): cleanup of orphaned shared files, result text, and opening the launcher folder. **Proven on demo data, 2026-12-04.**
- [Accounts and skins settings](./accounts.md): offline accounts, default/remove, Microsoft error path, avatar quick settings, Skins placeholder. **Proven on demo data, 2026-12-04.**
- [Keyboard operation](./keyboard.md): focus ring, Tab traversal, Enter/Space activation, arrows in rows and menus, page/search/refresh shortcuts, and modal focus. **Proven on demo data on 2026-12-04.**
- [Launcher release and updates](./launcher-release.md): portable zip contents and portability, executable icons/version resources, Settings > General About row, and the update-check toggle. **About row, toggle, zip portability and resources proven on demo data plus a fresh real `FERRO_HOME`, 2026-12-04.**
- [Windows installer](./installer.md): per-user setup, silent flags, shortcuts, Windows Apps entry, upgrade-in-place, running-app refusal, and both uninstall data modes. **Proven on this machine, 2026-12-04.**
- [Modpacks](./modpacks.md): install, export with options, import, and update a pack after previewing file changes. **Proven on demo data, 2026-12-04.**
- [Content updates](./content-updates.md): check compatible updates, update one content row, or update all. **Proven on demo data, 2026-12-04.**
