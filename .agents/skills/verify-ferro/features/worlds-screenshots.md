# Worlds and screenshots

The Screenshots tab shows an instance's screenshots as a grid of thumbnails (date and size under each); clicking one opens it in the default image viewer, and hovering shows Copy image and Delete buttons. Copy image puts the PNG on the clipboard as `CF_DIB`; delete asks first and moves it to the Recycle Bin. The Worlds tab lists worlds with their icon, last-played time and size. Rows with backups show the backup count and total size; clicking the row expands the zips in `minecraft/backups/`, newest first. Each backup can be restored as a new `<world> restored` copy, restored over the live world (the live world is recycled first), or deleted to the Recycle Bin. Header buttons open the screenshots, saves and backups folders.

## Sub-features

- `screenshots-grid`: count and total size, thumbnails load lazily (only visible cards are requested), refresh.
- `screenshot-open-copy-delete`: click opens the PNG in the system viewer; hover Copy image puts it on the clipboard; hover Delete asks for confirmation and recycles it.
- `worlds-list`: icon (or a placeholder), "Played <when>", world size, backup count and backup bytes; newest first.
- `worlds-backup`: "Backing up..." while it runs, then a toast "Backed up <world> to the backups folder" and the new zip appears in the expanded list.
- `backup-restore`: expandable backup rows; Restore offers "Restore as new" or "Replace existing". Copy mode creates a unique folder; replace mode recycles the live world and restores the zip contents in place.
- `backup-delete`: confirmation dialog, then the zip disappears from `minecraft/backups/` and the row count/size update.
- `saves-delete`: confirmation dialog, then the world or screenshot disappears from the list.

## How to get to it (user POV)

- Instance page tabs: Screenshots (third) and Worlds (seventh), in OneClient's order.

## Driving it with verify.ps1

Preconditions: `launch -Run <id> -Demo`. Mod Hoarder has 4 worlds, 1 screenshot, 2 backups for `New World` and 1 for `Creative Flat`.

- **Open.** Instances (547,32), double-click Mod Hoarder (155,613), Screenshots tab (193,205) or Worlds tab (512,205), `-Wait 1500 -Shot` (thumbnails arrive a moment later).
- **Expand backups.** On Worlds, click the `New World` row away from its buttons (in the reference run: 500,510). Backup rows are about 46 px high beneath it; read their coordinates from the shot.
- **Restore as a copy.** Click Restore on a backup row (reference: 1028,579), shoot the dialog, click "Restore as new" (reference: 803,481), `-Wait 1200 -Shot`. Second view: list `data/instances/mod-hoarder/minecraft/saves`; expect `New World restored` (or a numbered suffix) and `level.dat` inside it.
- **Replace.** Beforehand add or change a file in the live `New World` as precondition evidence. Click Restore on the backup, then "Replace existing" (reference: 640,481). Second view: the marker file is gone from `saves/New World` and `level.dat` has the backup contents. This touches the real Recycle Bin (a few KB of demo files).
- **Delete a backup.** Click the trash icon on a backup row (reference: 1106,453), then Delete in the dialog (reference: 787,461). Second view: the zip is gone from `minecraft/backups` and the count fell.
- **Copy a screenshot.** On Screenshots, move over the first card (reference: 170,360), shoot the hover buttons, click the copy button (left hover button, reference: 227,325). Second view: in an STA PowerShell, `[System.Windows.Forms.Clipboard]::GetImage()` is non-null; saving it should reproduce the 480x270 screenshot.
- **Open a screenshot.** Click the image away from the hover buttons (reference: 120,370). Second view: compare image-viewer processes before/after; on the reference machine a new `Photos.exe` process starts within a few seconds.
- **Delete a screenshot.** Click the delete hover button (right button, reference: 267,325), then Delete in the dialog. Second view: the PNG count in `minecraft/screenshots` is zero.

## Gotchas

- Row and card coordinates depend on the list and on restored copies moving to the top (their extracted files have fresh modification times); shoot first.
- Restoring or deleting a backup refreshes the world list. The expanded world stays expanded, but rows can reorder.
- Restore/delete use the real Recycle Bin even in a demo run (only small generated files).
- Proven on demo data 2026-12-04 (evidence runs `saveslogs-1` and `backup-1`): backup creation, expansion, copy restore, replace restore, backup delete, screenshot copy/open/delete.
