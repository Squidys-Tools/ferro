---
name: verify-ferro
description: Launch and drive the ferro Minecraft launcher's desktop UI (ferro-ui.exe, Odin/Win32/D3D11) on an isolated data dir, click and type into it with synthetic input, screenshot it, and confirm side effects through the ferro CLI and files on disk. Use whenever you need to prove a ferro UI or core change works the way a user would see it (creating instances, settings, Browse/Modrinth installs, launching, deleting), or to reproduce a UI bug.
---

# Verify ferro

The primary surface is the desktop UI `target\release\ferro-ui.exe`; it loads `ferro.dll` (the Rust core) from the same folder. The secondary surface is the CLI `target\release\ferro.exe`, which reads the same data root, so use it as the second view for proving side effects. Everything below runs in PowerShell from the repo root. Windows only.

Every interactive widget is also an API. The UI serves a control pipe (`ui/control.odin`) that lists the widgets on screen by name and clicks, focuses, types into and presses keys on them through the same paths real input takes. Drive it with `ferro ui` (`verify.ps1 ui` targets the run's PID), and prefer it to clicking at coordinates. Screenshots are still the visual proof. Pixel input (`act -Click x,y`) is the fallback for things without a widget name (hover, wheel scrolling) and for proving the mouse path itself.

For pixel input you send window messages at **logical client coordinates** (96-DPI pixels, top-left of the client area, no frame), and screenshots are saved at the same logical size, so a pixel you read off a screenshot is the coordinate you click. The helper does the DPI scaling and frame cropping.

Helper: `.agents/skills/verify-ferro/verify.ps1` (below, `$v`). Every run lives in `.verify/<run>/` (gitignored):

```
.verify/<run>/run.json      pid + process start ticks, exe, data, evidence paths
.verify/<run>/data/         FERRO_HOME for this run (the UI and `verify.ps1 cli` both use it)
.verify/<run>/evidence/     screenshots and text proofs; survives cleanup
.verify/<run>/ui-*.log      UI stdout/stderr
```

## Launch

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File build.ps1      # once, and after every source change (2-5 min cold)
$v = ".agents/skills/verify-ferro/verify.ps1"
& $v launch -Run <run-id> -Demo      # DEFAULT: offline demo root (`ferro demo`), e.g. -Run browse-1; omit -Run for a timestamp id
& $v launch -Run <run-id>            # empty root, real network (Mojang/Fabric/Quilt/Modrinth)
& $v launch -Run <run-id> -Seed      # real network + offline account "Verifier" + vanilla instance "Seeded"
```

`launch` refuses to start if `target\release\ferro-ui.exe` or `ferro.exe` is missing, sets `FERRO_HOME` to the run's `data/` for the child only, starts the UI and waits until (1) it has a main window and (2) the core has created `data/` (proof the DLL loaded and took our root). It prints `run`, `pid`, `scale`, `data`, `evidence`. Ready means usable: the Home page shows the selected instance (demo/seeded) or "Welcome to ferro" (empty root). Take a `-Shot` right away to confirm it.

**Pick the root:**

- `-Demo` is the default for UI and flow checks. `ferro demo` writes 15 instances (realistic to worst case: 400 mods, 96-character, non-ASCII and one-letter names, a crashing instance, modpacks), 4 offline accounts (default "DemoPlayer"), themes, logs, and a 233-project fake catalog. Its `config.toml` has `demo = true` and `on_launch = "keep_open"`, so the core answers every Mojang/loader/Modrinth query from the catalog, installs small fake jars, and fakes launches: a hidden `cmd` + `ping` that lives about 45 s (instances with a `demo-crash` file, like "Crash Test", exit with code 1 after about 4 s). Nothing touches the network, results are deterministic, and the top bar shows a "Demo data" badge. The badge shifts nothing else.
- Real roots (no flag, or `-Seed`) are for changes to the network path itself: downloads, Java runtimes, real Modrinth/Mojang responses, a real JVM. They need network, and a first launch downloads about 1 GB.

To seed more (a Fabric instance, a second account), run `launch` once to create the run, `stop -Run <id>`, run `& $v cli -Run <id> ...`, then `launch -Run <id>` again. The UI only reads instances at startup. An empty root needs no migrations. `-Seed` needs network (version metadata) and takes about 5 s. `-Demo` takes about 2 s and regenerates on relaunch with the same `-Run` (it only replaces a folder with its `.ferro-demo` marker), so `launch -Demo` on an existing run resets its data. Relaunch without `-Demo` to keep it (for example after a `stop`/`cli`/`launch` seeding round).

Runs are isolated: each one has its own PID and data dir, so several can run side by side. Never drive a ferro window you didn't launch with this helper (the user's own launcher uses `%APPDATA%\ferro`, which holds real accounts and worlds). The helper always targets the PID recorded in `run.json`.

## Doctor

Run this first, and again whenever a click seems to do nothing:

```powershell
& $v doctor -Run <run-id>
```

It checks that the PID is alive and is the same process (start ticks match, so a reused PID is caught), that the exe is this worktree's `target\release\ferro-ui.exe`, that the build is newer than every `.odin`/`.rs`/`.hlsl` source (a WARN here means you're testing old code: stop, rebuild, launch), that the window isn't hung, and the client size and DPI scale. Then it lists instances through the CLI on the same root. Exit code 1 means don't drive it. "no main window" usually means game mode: launching a game with "When the game starts = Hide" (the default) hides the window.

## Drive

By widget name (preferred):

```powershell
& $v ui -Run <id> widgets                          # name, rect, layer, focused/blocked/offscreen for every control on screen
& $v ui -Run <id> widgets button:                  # only names containing "button:"
& $v ui -Run <id> state                            # page, tab, dialog, menu, selected instance, toast text, running operation
& $v ui -Run <id> click top:Instances              # a real click through interact; an open dialog blocks it as it would a person
& $v ui -Run <id> click inst:<instance-id> --double   # cards open on double-click
& $v ui -Run <id> focus "field:Search instances"
& $v ui -Run <id> type "My name"                   # into the focused field
& $v ui -Run <id> key tab                          # tab enter space escape backspace left right up down f5, letters/digits
& $v ui -Run <id> key 1 --ctrl                     # Ctrl+1 (Home)
```

Names are widget ids: `button:<label>`, `icon:<key>`, `link:<label>`, `tab:<label>`, `top:<page>`, `menu:<label>`, `field:<placeholder>`, `toggle:<key>`, `segment:<option>`, `inst:<id>`, `recent:<id>` and so on; run `widgets` rather than guessing. A request is answered after the frame that handled it, so `state` right after `click` already shows the result. Widgets scrolled out of a scroll area are scrolled into view first. In game mode the window is hidden and requests fail until it returns.

By coordinates:

```powershell
& $v act -Run <id> -Click 120,474                  # move + left click (logical x,y)
& $v act -Run <id> -DoubleClick 155,375            # real WM_LBUTTONDBLCLK (cards open on double-click)
& $v act -Run <id> -Click 755,249 -Type "My name"  # click a text field to focus it, then type (WM_CHAR)
& $v act -Run <id> -Key Enter                      # Enter Escape Backspace Tab Shift+Tab arrows Space F5
& $v act -Run <id> -Key Ctrl+F                     # modifiers: Ctrl+<key>; combine as Ctrl+Shift+Tab
& $v act -Run <id> -Wheel -3                       # scroll down 3 notches over the last mouse position; -Move x,y first to pick the area
& $v act -Run <id> -Key Backspace -Repeat 20       # repeat the whole action
& $v act -Run <id> -Shot 03-form                   # screenshot only -> evidence/03-form.png
& $v act -Run <id> -Click 938,620 -Wait 3000 -Shot 04-after   # act, wait 3 s (default 400 ms), then shoot
& $v cli -Run <id> list                            # ferro.exe --root <run data> ...
```

Input goes through `SendMessage` to the window, so it works without focus and never moves the real mouse. Look at the screenshot after every step that changes the page; coordinates are not stable across window sizes.

Stable landmarks at the default window (client 1184x792 logical at any DPI; `doctor` prints the size). The top bar is the same on every page:

| Control | x,y |
|---|---|
| Home / Instances / Browse / Settings (top bar, centred) | 469,32 / 547,32 / 627,32 / 705,32 |
| Account avatar menu | 1016,32 |
| "Back to ..." link (sub-pages) | 85,80 |
| Home, empty root: New instance / Browse modpacks | 120,474 / 301,474 |
| Instances: New instance / Search instances / first card | 752,96 / 702,159 / 155,375 |
| Instance page tabs: Overview / Logs / Screenshots / Mods / Resource packs / Shaders / Worlds / Servers / Settings | 53,205 / 119,205 / 193,205 / 268,205 / 353,205 / 443,205 / 512,205 / 580,205 / 648,205 |
| Instance page: Open folder / Export / Launch | 924,135 / 976,135 / 1081,135 |
| Dialog footer (New instance): primary (Next/Create) / secondary (Cancel/Back) | 938,620 / 824,620 |

The centred nav shifts if the window width changes. Feature-specific coordinates are in `features/`.

Two things beyond the labels: text is plain ASCII only (the font atlas has no other glyphs), and controls react on mouse-up for the frame after the click, so `-Wait` before shooting (the default of 400 ms is enough for local UI; network results need 2-10 s).


Drag/drop verification: `act -DropFiles a.jar,b.zip` uses the UI's `FERRO_TEST_DROP_FILE` hook because a real cross-process `WM_DROPFILES` cannot be forged; the hook and the real `WM_DROPFILES` handler both call the same `handle_drop_paths` function.

## Evidence

Put everything for a proof in `evidence/` with an ordered prefix (`00-home.png`, `01-dialog.png`, ...). A proof contains:

- **The action and the result**: a shot before the action (or of the filled-in form) and a shot of the resulting state, not only the end screen. Toasts (bottom-right) disappear after a few seconds, so shoot within about 2 s to catch them.
- **A second, non-UI view of the side effect**: `& $v cli -Run <id> <cmd> *> $ev/NN-cli.txt` (add `"exit=$LASTEXITCODE"`), plus copies of the files the feature writes. The ones that matter are `data/instances/<id>/instance.toml`, `content.json`, `stats.json`, `logs/game-output.log`, `data/config.toml`, `data/themes/*.json` and `data/accounts.dat` (existence only, it is encrypted).
- **The real user path**: click the UI. Don't create the state under test with the CLI and then screenshot it. The CLI is for preconditions and for the second view only.
- **No mocks beyond demo mode.** Demo mode is the core's own boundary: it swaps the network and the JVM for the catalog and a fake process, and the UI, core logic, files and events are real. Say in the report that a demo run doesn't cover downloads, real Modrinth data or a real game. On a real root, Modrinth, Mojang and Fabric/Quilt meta are live; when they are down, report the failure instead of faking data. Microsoft sign-in can't be automated (it needs a browser and a Mojang-approved app id), so use offline accounts.

`$ev = (Get-Content .verify/<id>/run.json | ConvertFrom-Json).evidence`

## Cleanup

```powershell
& $v stop -Run <id>          # kills the UI's child process trees (a running game, real or demo), closes the UI (WM_CLOSE, then kill after 5 s), and kills any java/javaw whose command line contains this run's data path
& $v stop -Run <id> -Purge   # ...and deletes .verify/<id>/data (runtimes, libraries, instances: can be GBs after a launch)
```

`stop` only touches the PID in `run.json` (checked against its start time), that PID's descendants, and java started from this run's data dir. It never kills by process name. Evidence stays in `.verify/<id>/evidence/` and is never removed by the helper; delete old runs by hand when the user is done with them. Run `stop` after every failed attempt too, so no hidden window keeps running.

`cargo clean` (run when a T3 thread settles) wipes `target/` but not `.verify/`.

## Feature map

`features/README.md` indexes the user-facing features and how to prove each one. Use the matching file as the recipe, and add or fix entries when a run shows the map is wrong.
