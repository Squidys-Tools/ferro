# Servers

The Servers tab lists the multiplayer servers stored in an instance's `minecraft/servers.dat`: icon (when the entry has one), name, address, live status (MOTD, players, version and latency, or Offline), plus hidden entries. Users can add, edit and remove entries; edits preserve unrelated data in the file. Join launches the instance directly into that server.

## Sub-features

- `servers-list`: entries decode from uncompressed NBT, icons render, status is fetched concurrently with a short timeout.
- `servers-edit`: add/edit dialogs validate non-empty name and address; remove asks for confirmation; writes are atomic and preserve unknown tags.
- `servers-join`: Join follows the normal launch flow and passes quick-play arguments to versions that support them.

## How to get to it (user POV)

- Instance page tabs: Servers (eighth), between Worlds and Settings.

## Driving it with verify.ps1

Preconditions: demo data in the run's data dir before `launch` (`target\release\ferro.exe demo .verify/<id>/data`). Survival Plus has four demo servers: three online and one deterministic Offline entry.

- **Open.** Instances (547,32), search Survival Plus if needed, double-click its card, Servers tab (580,205). Take a `-Wait 1500 -Shot` so demo statuses and icons arrive.
- **Add.** "Add server" is at the top-right of the tab. Fill Name and Address, Save, then confirm the row appears. Second view: `data/instances/survival-plus/minecraft/servers.dat` exists and `ferro.exe` output or a small NBT inspection shows the new entry.
- **Edit.** Click the pencil on the new row, change Name/Address, Save, screenshot the changed row.
- **Remove.** Click the trash icon on the new row, then Remove in the dialog. Second view: the entry is absent from `servers.dat`; the original demo entries remain in order.
- **Join.** Click Join on the first server, wait for the game-output log, stop the demo game from the UI if necessary. Second view: `data/instances/survival-plus/logs/game-output.log` contains `Quick play multiplayer play.demo-survival.net:25565`.

## Gotchas

- Row coordinates depend on how many servers are present and whether a game is running; shoot first.
- Demo statuses are deterministic fakes (`offline` in the host means Offline) and never touch TCP. Demo launches are fake `cmd` processes; this proves argument plumbing only, not a real JVM or a real server connection.

Proven on demo data 2026-12-04 (evidence run `servers-1`): list/status/icons/offline/hidden, add, edit, remove, Join and the demo game log.
