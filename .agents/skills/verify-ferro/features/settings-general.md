# Launcher General settings

General settings control what the launcher does when a game starts (keep open, hide, or exit) and how long panel animations last. Changes apply immediately, are written to `config.toml`, and are also mirrored in the avatar menu's quick settings.

## Sub-features

- `on-launch`: Keep open / Hide / Exit segmented control. Hide minimizes the UI to the tray while the game runs; Exit closes the launcher after launch.
- `animation-duration`: slider from instant (0 ms) to 400 ms in 25 ms steps. The copy says when motion is instant because the slider is off or Windows animations are disabled.

## How to get to it (user POV)

Top bar -> Settings -> General (the first Launcher section). The avatar menu in the top-right also exposes Hide while playing and Animations as quick settings.

## Driving it with verify.ps1

Preconditions:

- `launch -Run $r -Demo`; doctor passes. Start on Home, then open Settings with `-Click 700,32`.
- **Layout.** `-Shot 01-general`. The section list is at x 24-202. General is already selected. The first row starts near y=150; the three segments are around x=730/815/900, y=185. The animation row is directly below, with the slider around x=730-990, y=275.
- **Change game-start behaviour.** Click each segment and screenshot the result. Clicking Hide or Exit writes `on_launch = "hide"` or `"exit"` in `data/config.toml`; save that file view with `Get-Content data/config.toml | Out-File evidence/02-config.txt`.
- **Animation slider.** Click near the right end of the slider track, screenshot the row, and check `animation_ms` in `config.toml`. Click x=730 for 0 ms and confirm the row says instant/off rather than incorrectly claiming windows fade in.
- **Second view.** The avatar button is around x=1016,y=32. Open it, screenshot it, click each quick tile once, and compare the same `config.toml` keys. Clicking Open launcher folder closes the menu and opens Explorer; use this only as a smoke check because Explorer is outside the helper window.

## Gotchas

- Don't actually launch after choosing Hide/Exit unless that is the flow under test; it changes window lifetime.
- Slider input is click-at-position, not a drag. The control snaps to 25 ms.
- Windows' system animation setting can force motion off even when the configured duration is nonzero.
