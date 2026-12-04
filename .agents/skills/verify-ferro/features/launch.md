# Launch a game

Launch prepares an instance (on a real root: downloads the Java runtime, libraries, assets and client jar on first use, then builds a launch plan) and starts Minecraft with the default account. A progress toast ("Preparing <name>", stage and count) gives way to "<name> is running · ready in N ms"; the Launch button reads "Preparing...", then "Running". When the game exits, the toast says "Game closed", the button returns to "Launch", and the Overview stats update (Sessions, Total playtime, Average session, Last played "Just now"). What the window does while the game runs follows Settings → General → "When the game starts": Keep open, Hide (the default on a real root: the window hides to a tray icon and frees the GPU device), or Close.

## Sub-features

- `launch-buttons` covers the Launch button on Home (selected instance), the Instances details panel, and the instance page header.
- `launch-prepare` covers the progress toast with stages (checking files, libraries, assets), and errors as toasts.
- `launch-running` covers the "is running · ready in N ms" toast, the "Running" button, `logs/game-output.log`, and the game process.
- `launch-exit` covers the "Game closed" toast, Launch re-enabled, and `stats.json` with `play_seconds`.
- `launch-crash` covers a game that exits with code 1 (demo "Crash Test").
- `launch-game-mode` covers the Hide behaviour: the window disappears, the tray icon restores it, and so does game exit.
- `launch-no-account` covers launching without an account (look for the error toast).

## How to get to it (user POV)

- Home: "Launch" under the selected instance (115,507 on a demo root).
- Instances: select a card, then "Launch" in the details panel (954,723).
- Instance page: "Launch" top right (1081,135).

## Driving it with verify.ps1

Preconditions:

- `launch -Run $r -Demo`. Default account "DemoPlayer", `on_launch = "keep_open"`, and the game is a hidden `cmd` that lives about 45 s. The instance used below is "Verify Fabric" from [browse-install](./browse-install.md); any demo instance works.

- **Launch.** Open the instance page (Instances 547,32, double-click its card, or "Back to Instance" 85,80 from Browse) and `-Shot 06-instance`. Then `-Click 1081,135 -Wait 600 -Shot 07-preparing`: the button reads "Preparing..." and the toast "Preparing Verify Fabric / checking files 38 / 60" has a progress bar.
- **Running.** About 2 s later, `-Shot 08-running`: the button reads "Running", the toast "Verify Fabric is running · ready in 1680 ms", Sessions 1, Last played "Just now". `data/instances/<id>/logs/game-output.log` starts with `Loading Minecraft 26.3 with Fabric Loader 0.20.1` and lists the installed mods. The game is a child of the UI PID: `Get-CimInstance Win32_Process -Filter "ParentProcessId = <ui pid>"` shows `cmd.exe ... ping -n 46`.
- **Exit.** Poll until that child is gone (about 45 s; loop on `Get-Process -Id <child>`, don't use a fixed sleep), then `-Wait 700 -Shot 09-game-closed`: toast "Game closed", button "Launch", Total playtime "Under a minute". Save `stats.json` (`"play_seconds":45,"sessions":1`) and the game log to evidence.
- **Crash.** Launch "Crash Test" the same way. Its process exits with code 1 after about 4 s; record what the UI shows (toast text, stats) and compare with the crash log the demo wrote in its `logs/`.
- **Real root / game mode.** On a real root (`launch -Seed`), the default Hide makes the window vanish after launch, so `doctor` reports "no main window". That is the expected result, not a crash. Wait for `Loading Minecraft` in `game-output.log`, and the window returns on game exit. Set "Keep open" (Settings 705,32, then 851,181; check `on_launch = "keep_open"` in `config.toml`) to keep driving the window during play.

## Gotchas

- `verify.ps1 stop` kills the UI's child process trees, so it ends a running game too. To prove "Game closed", let the game exit by itself.
- Real roots: the first launch downloads about 1 GB; poll for minutes. Offline accounts can join singleplayer only, and Microsoft sign-in can't be driven by an agent.
- The "ready in N ms" toast fades after a few seconds; shoot within about 2 s.
- Proven 2026-12-03 on a demo root (instance page entry, prepare/running/closed, stats, `stop` killing a running game: `.verify/demo1/evidence/06-09*`). Not driven yet: Home and Instances entries, Crash Test, game mode on a real root.
