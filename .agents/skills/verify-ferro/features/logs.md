# Logs and crash help

An instance's Logs tab (second tab, like OneClient) shows its logs: the launcher's game output, the game's `latest.log` and older dated logs, and crash reports. Lines are coloured by level, the time and thread are muted, and a picker switches logs. Above the log, problems the core recognised (missing mod, out of memory, wrong Java, a crash and its suspected mod, ...) are listed with a fix button where there is one ("Install Loom API", "Open settings") and "Show", which jumps to the line. Search and the All / Errors / Warnings / Info / Debug filter narrow the lines; Copy puts the shown lines on the clipboard as text. Clear log empties game output or `latest.log` and the size display drops to zero. While the instance's game runs, the open game log follows new lines. A game that exits with an error shows a toast with "View log", which opens that instance's Logs tab.

## Sub-features

- `logs-picker`: the source dropdown (Game output, latest.log, crash reports with a red icon, dated logs), "Open log", size on disk, folder, refresh, "Clear log" (game output and latest.log only).
- `logs-problems`: up to three problem rows; the fix button installs the missing mod (an op toast, then the Mods tab lists it) or opens the Settings tab.
- `logs-filter`: search field and level segments; "Nothing matches." when empty.
- `logs-copy`: copies the currently visible filtered lines to the clipboard as CRLF text and reports the count in a toast.
- `logs-clear`: empties the open game output or latest log on disk, clears the view and updates the on-disk size (including zero).
- `logs-follow`: live lines while the game runs; scrolling up stops following, scrolling to the bottom resumes it.
- `logs-crash-toast`: non-zero exit code -> error toast "<name> stopped with an error (exit code N)." with "View log".

## How to get to it (user POV)

- Instance page (double-click a card on Instances, or the gear/sliders buttons): the Logs tab.
- The crash toast's "View log" link after a game fails.

## Driving it with verify.ps1

Preconditions: `launch -Run <id> -Demo` (the demo root has crash logs, crash reports, a 1,600-line log, and a Crash Test instance that really fails until its missing library is installed). Real crashes can't be produced on demand, so this recipe has no real-root variant.

- **Open.** Instances (547,32), double-click Crash Test (second card, 424,277), Logs tab (119,205), `-Wait 900 -Shot`. Expect the "Missing mod: Loom API" row with "Install Loom API" and 16 lines ending "Exiting with code 1".
- **Fix and relaunch.** Click "Install Loom API" (about 1075,322), then Launch (1081,135) and `-Wait 3500`: the game output switches to a normal run and follows the bottom; the problem row is gone. Second view: `cli -Run <id> content crash-test` lists Loom API.
- **Crash toast.** On a Crash Test that still lacks Loom API, click Launch (1081,135) and wait about 6 s. Shoot the error toast at bottom-right; "View log" is about 1094,748 at the default size. Click it and shoot: the Logs tab is active and shows the crash output.
- **Copy.** On the log opened above, click the copy button at the right end of the search row (reference: 1136,382) and shoot the "Copied N lines" toast. Second view: in an STA PowerShell, `[System.Windows.Forms.Clipboard]::GetText()` contains `Exiting with code 1` and no longer contains an image.
- **Clear.** Note `instances/crash-test/logs/game-output.log` size, click "Clear log" (reference: 1113,259), `-Wait 1000 -Shot`. Expect "This log is empty." and `0 KB on disk`; second view: the file size is 0.
- **Picker.** Click the dropdown (167,259); rows are 44 px apart starting near y=310. The crash report shows "The game crashed: Rendering overlay" and "Suspected mod: Ore Glow".
- **Filter and search.** On Mod Hoarder (Instances card 155,613): Errors segment about 823,330 (4 lines), All 742,330, search field 300,330 then `-Type "Lazy"`.

## Gotchas

- The problem rows push the search row and the log down; read coordinates from a shot of the current log.
- A finished demo run keeps "Running" for about 45 s (the stand-in process); the crash case exits in about 3 s.
- Clearing a log does not recreate its content; relaunch the demo instance if another proof needs a fresh game-output log.
- Proven on demo data 2026-12-04 (evidence run `saveslogs-1`): crash toast "View log", Copy, Clear log including the corrected zero-size display. Wheel-scroll follow behaviour still isn't driven.
