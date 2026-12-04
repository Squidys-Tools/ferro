# Delete an instance

From an instance's Overview tab, the Danger zone's "Delete" button opens a confirmation dialog. Confirming removes the instance: its folder is renamed into `instances/.trash` and then deleted, a toast reports "Deleted instance, freed <size>", and the app goes back to a page without that instance.

## Sub-features

- `delete-open` opens the confirmation dialog, titled with the instance name.
- `delete-cancel` closes the dialog and leaves everything unchanged.
- `delete-confirm` deletes: the folder disappears, the card is gone, `ferro list` no longer shows it, and the freed size appears in the toast.
- `delete-modal` checks that buttons under the dialog don't react while it is open (the "Delete" under it has the same label).

## How to get to it (user POV)

- Instance page → Overview → DANGER ZONE → "Delete instance" row → "Delete" (1067,677).

## Driving it with verify.ps1

Preconditions:

- `launch -Run $r -Demo` (15 instances; "Mod Hoarder" makes the freed-size toast meaningful, "Empty Instance" is the minimal case).

- **Open.** Instances (547,32), double-click the card (155,375); the Overview tab is the default. `-Shot 50-overview`, then `-Click 1067,677 -Shot 51-confirm`. A modal dialog asks for confirmation; find its confirm and cancel buttons in the shot.
- **Cancel.** Click the dialog's cancel button (or `-Key Escape`). `& $v cli -Run $r list` still shows the instance.
- **Confirm.** Reopen, click the confirm button, then `-Wait 1500 -Shot 52-deleted`. The toast reads "Deleted instance, freed ..." and the card is gone.
- **Second view.** `& $v cli -Run $r list *> $ev/52-cli-list.txt` no longer has the id, and `Test-Path data/instances/<id>` is False. `data/instances/.trash` may exist but must not hold the instance once deletion finishes.

## Gotchas

- If something inside the folder is locked (a running game, an Explorer window opened with "Open folder"), the rename into `.trash` fails and the instance stays whole. That is by design; stop the game first.
- The confirm dialog's button positions aren't recorded yet; read them from `51-confirm.png`.
- Not yet driven by this skill; Overview coordinates from the 2026-12-03 screenshot.
