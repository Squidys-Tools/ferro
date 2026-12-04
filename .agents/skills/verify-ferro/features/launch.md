# Launch a game

Launch prepares an instance (downloads the Java runtime, libraries, assets and client jar on first use, then builds a launch plan) and starts Minecraft with the default account. A toast reports progress and then "<name> is running · ready in N ms". What the window does next follows Settings → General → "When the game starts": Keep open, Hide (the default; the window hides to a tray icon and frees the GPU device), or Close. When the game exits, "Game closed" is shown and the play stats (Last played, Sessions, Total playtime) update.

## Sub-features

- `launch-buttons` covers the Launch button on Home (selected instance), the Instances details panel, and the instance page header.
- `launch-prepare` covers progress toasts during the first-run downloads, and errors as toasts.
- `launch-running` covers the "is running" toast, the game log, and the java process.
- `launch-game-mode` covers the Hide behaviour: the window disappears, the tray icon restores it, and so does game exit.
- `launch-stats` covers `stats.json` and the Overview stat tiles after exit.
- `launch-no-account` covers launching without an account (look for the error toast).

## How to get to it (user POV)

- Home: "Launch" under the selected instance.
- Instances: select a card, then "Launch" in the details panel (954,723).
- Instance page: "Launch" top right (1081,135).

## Driving it with verify.ps1

Preconditions:

- `launch -Seed` (offline account "Verifier" and vanilla instance "Seeded"), or an offline account added via `& $v cli -Run $r account offline Verifier`.
- About 1 GB of disk and several minutes for the first launch on a fresh root (runtime + assets).
- To keep the window drivable while the game runs, first set Settings → General → "Keep open" (`-Click 705,32`, then `-Click 851,181`) and confirm `data/config.toml` has `on_launch = "keep_open"`. To verify game mode itself, leave it on Hide.

- **Launch.** Open the instance page (Instances 547,32, then double-click the card 155,276), `-Shot 40-before`, then `-Click 1081,135 -Wait 1500 -Shot 41-preparing`. The progress toast shows bottom right.
- **Running.** Poll `data/instances/<id>/logs/game-output.log` until it contains `Loading Minecraft` (Fabric: `Loading Minecraft ... with Fabric Loader`). Shoot the "is running" toast if you catch it. Copy the log to evidence.
- **Game mode (Hide).** After launch, `& $v doctor -Run $r` reports "no main window": that is the expected result. Stop the game (`stop` kills java from this run's data dir, but that also closes the UI), or close the game window yourself. The launcher window should come back by itself on game exit (`game_exited`).
- **Stats.** After the game exits, `data/instances/<id>/stats.json` has `sessions >= 1`, `last_played`, and `play_seconds`. The Overview tiles show them (`-Click 53,205 -Shot 43-stats`).

## Gotchas

- A first launch on an empty root downloads a lot; use a long poll (minutes), not a fixed sleep. Later launches in the same run are fast.
- With Hide (default) the window is gone while the game runs, so `act` throws "no main window". This is game mode, not a crash.
- `verify.ps1 stop` kills the run's java processes too. To test the "Game closed" path, close the game from inside it or kill only the java PID (find it with `Get-CimInstance Win32_Process -Filter "Name='javaw.exe' OR Name='java.exe'"` and match this run's data path on the command line).
- Offline accounts can join singleplayer only. Microsoft sign-in can't be driven by an agent.
- Not yet driven through the UI by this skill. The CLI equivalent (`ferro launch <id> --detach`) is documented in AGENTS.md.
