# ferro

Hosted only on GitCafe: https://git.cafe/squidllee/ferro (public). Never mirror it to GitHub or GitLab. Use the `cafe` CLI for repos, pull requests and issues; never `gh`.

Minecraft launcher: Rust core + Odin UI, Windows-only for now. Scope: vanilla, Fabric, Quilt, Modrinth (content + `.mrpack`). CurseForge, Forge/NeoForge not yet.

## Layout
- `crates/core` - all launcher logic (metadata, downloads, Java runtimes, launch plans, Microsoft auth, instances, `api` message protocol).
  - `modrinth.rs` API client; `content.rs` per-instance mods/packs/shaders (`content.json`, hash-addressed `store/` hard-linked into instances, dependency resolution, updates); `mrpack.rs` modpack import/export (path + download-host validation).
  - `Config` (`<root>/config.toml`): `theme`, `on_launch` (`keep_open` | `hide` | `exit`).
  - `settings.rs` validates instance setting changes (`InstanceChanges`, all fields optional); `Core::update_instance` resolves Minecraft/loader versions (an unsupported loader version falls back to the newest stable one when the Minecraft version changes) and saves `instance.toml`. Plans rebuild automatically because the plan key covers the config.
  - `icons.rs` downloads project icons into `<root>/cache/icons`, decodes (png/webp/jpeg/gif) and scales them; the UI gets raw RGBA (base64) in `icon` events.
  - `gc.rs` reclaims disk: store files with link count 1, and libraries/assets/client jars/runtimes no `launch-plan.json` references. `Core::storage_lock` (RwLock) keeps cleanup from racing downloads. Deleted instances are renamed into `instances/.trash` first so a locked folder never ends up half-deleted.
- `crates/ffi` - `ferro.dll`, a C ABI over `ferro_core::api::Host`: JSON commands in, JSON events out, plus a Win32 event handle the UI waits on.
- `crates/cli` - `ferro.exe`, a CLI over `ferro_core::Core`.
- `ui/` - Odin UI (`ferro-ui.exe`): Win32 + D3D11, one instanced-quad shader (`ui/shaders.hlsl`, per-quad clip rect for scroll areas), immediate-mode widgets, loads `ferro.dll` with `core:dynlib`.
  - Layout and navigation follow OneClient: a top bar (logo, centred Home / Instances / Browse / Settings, account avatar menu, our own window buttons) over the page; no sidebar. Sub-pages (one instance, Browse, Settings, theme editor) show a "Back to <page>" link from `app.history` (`navigate` / `go_back`).
    - Home: the selected instance large over the `hero` slot (Launch, open, folder) and the three most recently played as cards plus an "All" tile. Instances: filterable card grid plus a details panel; double-click opens. Instance page: Overview (play stats, details, export, delete), Mods / Resource packs / Shaders (installed content, "Add content" opens Browse for that instance and kind), Settings. Browse: target-instance picker, kind tabs, result card grid. Settings: Launcher (General, Appearance, Storage) and Account (Accounts, Skins) sections. New instance is a dialog: choose a type (scratch / modpack / import), then the form.
    - Progress, errors and short status messages are toasts in the bottom-right corner (`set_status` hides after a few seconds via `WM_TIMER`).
  - Window chrome: `WM_NCCALCSIZE` drops the system caption (side/bottom resize frame stays), `WM_NCHITTEST` makes the top bar `HTCAPTION` except over `app.chrome_hot` rects that the frame records for its buttons. `WM_MOUSELEAVE` is only requested while the real pointer is over the window, so synthetic test input isn't cancelled.
  - Icons: Hugeicons (free stroke-rounded set, MIT). `scripts/hugeicons.py` subsets the font into `ui/assets/hugeicons.ttf` (embedded with `#load`) and generates `ui/icon_set.odin` (`Icon` enum); add icons there and re-run it, never hand-edit `icon_set.odin`. Draw with `glyph(g, icon, cx, cy, color, small)`.
  - Fonts: one atlas packed with stb_truetype's pack API (`body`, `strong` = body size in the title face, `title`, `hero` = 2x title, ASCII only, plus icons); it grows from 1024 to 4096 px until everything fits.
  - Play stats: the core writes `<instance>/stats.json` (`last_played`, `play_seconds`, `sessions`) on launch and exit; they're flattened into the `instances` event. Modpacks from Modrinth also keep `icon_url`, shown on cards.
  - `main.odin` window/loop/theme/file dialogs/game mode/chrome, `events.odin` core event handling and UI-side state, `layout.odin` frame, top bar, menus, toasts, dialogs and shared pieces, `home.odin`, `instances.odin` (Instances page, new-instance dialog, instance page), `browse.odin`, `prefs.odin` (Settings page), `ui.odin` widgets, `gfx.odin` renderer.
  - `settings.odin`: instance Settings tab (form loaded with `get_instance`, saved with one `update_instance`; `Form_Values` compares against what was loaded for "unsaved changes").
  - `theme.odin`: fixed layout, themable look. Built-in theme is `ferro-dark` (only default; no light theme for now). Theme files live in `<root>/themes/<id>.json` (path comes from the core's `config` event; hot-reloaded). Minimum file: `name`, `canvas`, `accent`; the rest of the palette is derived and text is nudged to readable contrast. Optional `colors` (any `Theme_Colors` field), `font`, `radius`, `spacing`, and `slots`: per-slot `fill`/`border`/`border_width`/`radius`/`text`/`effect`/`strength`. Slot names are in `SLOT_NAMES` (stable; `name:state` slots inherit their base slot's overrides). Effects: `paper`, `brush`, `enso`, `mountains`, `greyscale`, `gradient` (fill at the top to border at the bottom). Layout slots: `topbar`, `hero` (Home background; `strength` = how much of the selected instance's colour washes in), `card` (`strength` = per-instance tint), `card:hover`, `card:selected`, `panel` (details panels and setting rows), `menu`, `toast`, `avatar`, `window.close:hover`; `sidebar` is the Settings section list.
  - Slots can also take `image` (a file name in the themes folder, decoded by the core's `decode_image`, drawn cover-fit, up to 4 per theme) and `image_opacity`.
  - `editor.odin`: theme editor page (Settings → Appearance → Theme editor). Edits a draft `Theme_File` and rebuilds the live theme on every change; "Pick from window" records `draw_slot` hits for one frame-click and selects the topmost. Save writes `<themes_dir>/<id>.json` atomically; editing the built-in theme makes a copy. Import/Export copy JSON files.
  - `transition.odin`: page/tab/dialog fade+slide over `animation_ms` (launcher config, 0-400, default 0), disabled when Windows animations are off. `Gfx.alpha`/`offset_y` apply to every quad pushed.
  - All themable drawing goes through `draw_slot(slot, rect)` / `slot_text(slot)` in `ui.odin`; new UI should use slots rather than raw colours. Ctrl+Alt+A resets to the built-in theme.
  - `icons.odin`: icon atlas (RGBA, `ICON_ATLAS` px, cell = 44 px × DPI); reset when full, on DPI change and in game mode. Shader mode 6 draws it (greyscale when the `icon` slot has `effect: greyscale`).
  - Dialogs (version picker, delete confirmation) set `ui.modal`; `interact` ignores everything not drawn with `ui.in_modal`, including press state, so same-label buttons underneath can't steal clicks.
  - Game mode (`on_launch = hide`): on `launched` the UI hides the window, releases the D3D device (`gfx_shutdown`) and trims its working set; a tray icon or `game_exited` restores it.

## Commands
- `t3.json` exposes Run (dev data) / Build / Test / Lint / Rebuild icons as T3 Code actions; `scripts/dev.ps1` builds and opens the UI on `.dev-data`. "Clean build output" (`cargo clean`, which also removes the Odin exe in `target/`) runs when a thread with its own worktree settles.
- Build everything: `powershell -File build.ps1` (Odin lives at `%LOCALAPPDATA%\Programs\odin\odin.exe` if not on PATH).
- Tests: `cargo test --workspace`; lint: `cargo clippy --workspace`.
- Odin UI only: `odin build ui -out:target/release/ferro-ui.exe -subsystem:windows -o:speed` (needs `ferro.dll` next to the exe).
- Dev data dir: pass `--root .dev-data` to the CLI or set `FERRO_HOME` (the UI honours `FERRO_HOME`). `.dev-data` is gitignored.
- End-to-end check: `ferro --root .dev-data create Test --loader fabric`, `ferro --root .dev-data account offline Dev`, `ferro --root .dev-data launch test --detach`, then look for `Loading Minecraft ... with Fabric Loader` in `.dev-data/instances/test/logs/game-output.log`.
- Modrinth check: `ferro --root .dev-data install test iris` (pulls Sodium as a dependency), `ferro ... updates test --apply`, `ferro ... modpack install fabulously-optimized`, `ferro ... modpack export <instance> out.mrpack`, `ferro ... project-versions fabulously-optimized`, `ferro ... delete <instance> --yes`, `ferro ... clean`, `ferro ... settings <instance> --memory-max 6144 --window 1280x720 --jvm-args "-XX:+UseZGC"`.
- UI screenshots / synthetic input: `powershell -File scripts/ui-shot.ps1 -ProcId <pid> [-Click "x,y"] [-Move "x,y"] [-Wheel -3] [-Type "text"] [-Out file.png]` (client-area coordinates; uses PrintWindow so it works without focus). Screenshots include the invisible resize frame: client x ≈ screenshot x - 7, y = screenshot y (no system title bar). `-Type` text starting with `-` needs a leading space (PowerShell reads it as a parameter).

## Notes
- Known issue (to fix later): resizing from the top edge is very laggy (sides and title-bar dragging are fine). Likely suspects: `WM_SIZE` resizes the swapchain and redraws synchronously on every step, and a top-edge resize also moves the window, so each step repositions and re-presents the flip-model swapchain.
- Rust toolchain is `x86_64-pc-windows-gnu`; Odin links with MSVC Build Tools 2022.
- Dynamic CDS (`class_data_sharing`) is off by default: creating the archive at JVM exit hung Mojang's Java 25 runtime. The base CDS archive is generated per runtime (`-Xshare:dump`, lands in `bin/server/`).
- Quilt's meta API is unordered and lists loaders that can't run new versions; versions are sorted newest-first in `meta::loader_versions`.
- Child processes must not inherit the launcher's std handles (`win::stop_inheriting_std_handles`), otherwise a detached game holds the caller's pipe open.
- `sha2` is pinned to `=0.11.1` (0.11.2 was yanked; newer releases were under a week old).
- Microsoft sign-in needs an Azure app id (`msa_client_id` in `<root>/config.toml` or `FERRO_MSA_CLIENT_ID`) approved by Mojang for the Minecraft services API.
