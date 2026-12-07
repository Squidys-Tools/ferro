# Performance measurement

Ferro should start quickly, idle at 0% CPU, keep its memory low as pages load icons and thumbnails, release GPU memory in hidden game mode, and keep the shipped binaries small. The repeatable performance harness measures those properties on the offline demo root without changing the interface.

## Sub-features

- Startup timing from process creation to the first presented frame and to Home being fully drawn.
- Working-set, private-bytes, thread and handle measurements on Home, Instances, Mod Hoarder's Mods tab, a Browse search, and hidden game mode.
- Idle CPU on Home.
- `ferro-ui.exe`, `ferro.dll` and `ferro.exe` sizes.

## How to get to it (user POV)

This is not a user-facing page. A maintainer builds the release binaries, runs the performance script, and reads the Markdown or JSON report. The script drives the normal UI through the same pages a user would open.

## Driving it with verify.ps1

Preconditions: `powershell -File build.ps1` has completed. No other copy of this verify run is active.

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\perf.ps1 -Run perf-after -Iterations 3
```

The script starts the UI three times with `FERRO_PERF_LOG` set, reads the startup marks, then starts a final demo run and drives: Instances (`547,32`), the Instances filter (`702,159`, text `Mod Hoarder`), the first card (`155,375`), the Mods tab (`268,205`), Browse (`627,32`), the search field (`995,171`, text `a`, Enter), Settings/Home, and Launch for hidden game mode. It writes `.verify/<run>/perf-summary.md` and `perf-summary.json`.

For visual proof, drive the same states with verify.ps1 and save screenshots in `.verify/<run>/evidence/`: Home, Instances, Mod Hoarder's Mods tab, and Browse search. A CLI instance list and `doctor` output can be saved beside them as the non-UI view.

## Gotchas

- `main` is milliseconds from process creation to the start of Odin `main`; it includes Windows loader and antivirus noise. Compare medians, and treat very large one-off `main` values as machine noise.
- PowerShell's `[int]` rounds rather than truncates; the median helper uses `Math.Floor` deliberately.
- The measurement hooks cost nothing when `FERRO_PERF_LOG` is not set.
- Hidden game mode has no window, so it cannot be screenshotted with `PrintWindow`; use the memory report and doctor/log evidence there.

Proven on demo data, 2026-12-04: `.verify/perf-after/perf-summary.md` and screenshots in `.verify/perf-proof/evidence/`.
