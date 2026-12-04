# Worlds and screenshots

The Screenshots tab shows an instance's screenshots as a grid of thumbnails (date and size under each); clicking one opens it in the default image viewer, and hovering shows a delete button. The Worlds tab lists its worlds with their icon, when they were last played and their size, plus Back up (zips the world into `minecraft/backups/<world> <date time>.zip`), open folder and delete. Deleting either asks for confirmation and moves it to the Windows Recycle Bin. Header buttons open the screenshots, saves and backups folders.

## Sub-features

- `screenshots-grid`: count and total size, thumbnails load lazily (only visible cards are requested), refresh.
- `worlds-list`: icon (or a placeholder), "Played <when>", size; newest first.
- `worlds-backup`: "Backing up..." while it runs, then a toast "Backed up <world> to the backups folder".
- `saves-delete`: confirmation dialog, then the item disappears from the list.

## How to get to it (user POV)

- Instance page tabs: Screenshots (third) and Worlds (seventh), in OneClient's order.

## Driving it with verify.ps1

Preconditions: demo data in the run's data dir before `launch` (`target\release\ferro.exe demo .verify/<id>/data`). Mod Hoarder has 4 worlds and 1 screenshot.

- **Open.** Instances (547,32), double-click Mod Hoarder (155,613), Screenshots tab (193,205) or Worlds tab (512,205), `-Wait 1500 -Shot` (thumbnails arrive a moment later).
- **Back up.** First world row's "Back up" at about 977,336. Second view: list `data/instances/mod-hoarder/minecraft/backups`.
- **Delete.** Last world row's trash icon at about 1110,599, then Delete in the dialog (787,460). Second view: the folder is gone from `saves/`. This touches the real Recycle Bin (a few KB of demo files).

## Gotchas

- Row and card coordinates depend on the list; shoot first.
- Proven on demo data 2026-12-03 (evidence run `saves-1`): both tabs, backup, delete. Not driven: opening a screenshot (it launches the system image viewer), deleting a screenshot.
