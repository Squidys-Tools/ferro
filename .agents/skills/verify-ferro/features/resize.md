# Window resizing

Resizing the launcher from any edge keeps the layout live instead of lagging behind the pointer, including top and left edge drags. The same drawing path also has to survive minimize/restore, maximize/restore and game mode's GPU shutdown and restart.

## Sub-features

- `resize-edges` covers scripted SetWindowPos resize series from the right, bottom, left and top edges.
- `resize-layout` covers correct layout at the minimum size, the default size, a large size, and maximized.
- `resize-window-states` covers minimize/restore, maximize/restore and the custom window buttons.
- `resize-game-mode` covers game mode (`on_launch = "hide"`): the window hides, the device is released, and it comes back correctly.

## How to get to it (user POV)

Drag any edge or corner of the launcher window, use the minimize/maximize/restore buttons in the custom top-right chrome, or launch a game with Settings -> General -> "When the game starts" set to Hide.

## Driving it with verify.ps1

Preconditions:

- `launch -Run $r -Demo`, then `doctor -Run $r` passes.
- Use `scripts/resize-bench.ps1`; it reads the run's `run.json` and writes CSV/JSON timings to the run evidence directory.

Recipe:

1. `& $v act -Run $r -Shot 00-home-default` for the default 1184x792 client.
2. `powershell -File scripts/resize-bench.ps1 -Run $r -Label after` measures 24 outward and 24 inward steps for each edge (192 calls total). Compare the summary means; they should stay inside a 60 Hz frame budget rather than around the old 25 ms/step.
3. `powershell -File scripts/resize-bench.ps1 -Run $r -ResizeTo 900,620`, then screenshot; repeat at `1460,940` and back at `1184,792`. Each screenshot should show the normal Home layout, not stretched or stale content.
4. Click the custom maximize/restore button (centred at `width - 69,32`; at the default width that is `1115,32`) and screenshot both states. Click minimize (`width - 115,32`, default `1069,32`) and restore the window with `ShowWindow(SW_RESTORE)`; screenshot it.
5. For game mode, use a root whose `config.toml` has `on_launch = "hide"` before the UI starts. Launch an instance, confirm the window hides and the demo game process starts, wait for game exit, and confirm the window returns with a correct frame.

## Gotchas

- The benchmark uses outer-window `SetWindowPos` coordinates internally but `-ResizeTo` takes logical client pixels, matching screenshots.
- The first resize can allocate driver resources; the benchmark performs two unmeasured warm-up resizes before measuring.
- Programmatic SetWindowPos does not send `WM_ENTERSIZEMOVE`/`WM_EXITSIZEMOVE`, so it measures the expensive per-size work but not the modal mouse-drag loop itself.
- Proven on demo data 2026-12-04: means improved from about 24-25 ms/step to 7-11 ms/step from every edge; small, large, maximized, restored and minimized/restored screenshots all laid out correctly.
