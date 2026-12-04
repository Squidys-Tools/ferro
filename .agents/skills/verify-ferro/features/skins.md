# Skin library

Settings → Account → Skins is the local Minecraft skin library. It lists imported skins with crisp front/back previews, arm model (classic or slim), a legacy-conversion note, per-account selection, rename and delete. PNG files can be imported with the Import skin button or dropped onto the Skins page. Microsoft accounts show the coming-soon upload notice; offline accounts do not.

## Sub-features

- Import a 64x64 PNG; legacy 64x32 PNGs are converted and stored as 64x64.
- Front/back preview rendering with overlays, classic/slim override, per-account selection, rename, delete.
- Demo data seeds deterministic classic, slim and legacy skins; demo ids are stable (`demo-citrus`, `demo-nebula`, `demo-legacy`, `demo-forest`).

## How to get to it (user POV)

Open Settings in the top bar, then Skins under ACCOUNT in the left section list.

## Driving it with verify.ps1

Preconditions: fresh demo run (`verify.ps1 launch -Run <id> -Demo`), `doctor` passes, default 1184x792 window.

1. Click Settings at `705,32`, then Skins at `100,350`; screenshot the library. Demo rows start around y=286 and are 126 px apart.
2. First-row controls: the Classic/Slim segmented control is around `924,308` to `1128,342` (right half/Slim around `1070,325`); edit is around `1020,382`; delete around `1066,382`. The second row's Use button is around `960,510` before edits.
3. For drag/drop import, stay on the Skins page and use `act -DropFiles <absolute png>`; this exercises the same `handle_drop_paths` path as a real drop.
4. Non-UI evidence: copy `data/skins/index.json` and list `data/skins/*.png`. Imported legacy files should be 64x64 on disk; the index records `legacy`, `model` and `selected` account-uuid mappings.

## Gotchas

- The file-picker Import button opens the native Windows dialog, which verify.ps1 cannot drive; use drag/drop for automated import proof.
- The rows are inside the Settings scroll area. With four or more rows at the default height, wheel-scroll the page before clicking lower rows.
- Preview requests are asynchronous; wait at least 400 ms after opening the page or changing the model before screenshotting.
