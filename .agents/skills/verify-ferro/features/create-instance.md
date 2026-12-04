# Create an instance

A user opens the New instance dialog, picks "Start from scratch", names the instance, picks a Minecraft version and a mod loader, and clicks Create. The dialog closes, a "Created <name>" toast appears, the app switches to the Instances page with the new card selected, and the instance folder plus `instance.toml` exist on disk.

## Sub-features

- `create-open` opens the dialog from Home (empty root), from the Instances page, and from Browse when there are no instances.
- `create-type` is the type step: Start from scratch / Modpack / Import, with Next or Cancel.
- `create-form` covers the name field (Create is blocked with "Give it a name to continue."), version arrows, and the Vanilla/Fabric/Quilt/NeoForge/Forge segments. The left preview panel follows the inputs.
- `create-save` creates the instance; it appears on the Instances page and in `ferro list`.
- `create-cancel` covers Cancel/X/Escape, which leave nothing on disk.

## How to get to it (user POV)

- Home with no instances: the "New instance" button.
- Instances page: the "New instance" button (top right of the grid).
- Browse with no instances: "New instance" under "Create one first."

## Driving it with verify.ps1

Preconditions:

- `launch -Run $r -Demo` (versions and loaders come from the demo catalog; the Home entry below needs an empty root, so use plain `launch` with network for that one). Doctor passes.
- On a demo root, start from Instances (547,32, then New instance 752,96); Home shows the selected instance instead of the empty-state button.

- **Open from Home.** `& $v act -Run $r -Click 120,474 -Shot 01-type-dialog`. The dialog "Choose a type" appears with "Start from scratch" outlined; the preview reads "New instance".
- **Choose scratch.** `& $v act -Run $r -Click 938,620 -Shot 02-scratch-form` (Next). The title is "Start from scratch", "Give it a name to continue." shows bottom-left, and Create is dimmed.
- **Fill in the form.** `& $v act -Run $r -Click 755,249 -Type "Verify Fabric"` (Name field), then `& $v act -Run $r -Click 755,433 -Shot 03-form-filled` (Fabric segment; Vanilla 545,433, Quilt 754,433, NeoForge 850,433, Forge 954,433). Version arrows: previous 926,341, next 970,341. The preview panel shows "Verify Fabric", "26.3 · Fabric" (or whatever version is newest).
- **Create.** `& $v act -Run $r -Click 938,620 -Wait 300 -Shot 04-creating`, then about 5 s later `& $v act -Run $r -Shot 05-created`. The Instances page shows the "Verify Fabric" card selected and a details panel with Loader "Fabric 0.x.y", Last played "Never".
- **Second view.** `& $v cli -Run $r list *> $ev/05-cli-list.txt` gives a line `verify-fabric  Verify Fabric  26.3  fabric 0.20.1`. Copy `data/instances/verify-fabric/instance.toml` to evidence; it holds `name`, `minecraft`, `[loader] kind = "fabric"` and a version.
- **Instances entry.** `& $v act -Run $r -Click 547,32`, then `-Click 752,96`. The same type dialog opens.
- **Cancel.** In the dialog `-Click 824,620` (Cancel) or `-Key Escape`. The dialog closes and `cli list` is unchanged.

## Gotchas

- The instance id is the slugified name (`Verify Fabric` becomes `verify-fabric`); CLI commands take the id or the name.
- The preview colour in the dialog differs from the card colour afterwards. The tint is seeded from the id, and the preview uses a placeholder id. This is expected.
- Creation is quick (no game files download until launch), but the toast fades after a few seconds. Shoot within about 2 s if the toast is part of the proof.
- Typing needs the field focused: click it in the same or an earlier `act`. Text is ASCII only.
- Verified 2026-12-03 at scale 1.0, on an empty real root (Home entry) and on a demo root (Instances entry; demo loader version Fabric 0.20.1, same as live). All coordinates above come from those runs' screenshots.
