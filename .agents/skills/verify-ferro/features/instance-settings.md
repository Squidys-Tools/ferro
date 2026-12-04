# Instance settings

The Settings tab of an instance page edits that instance's name, Minecraft version, mod loader and loader version, memory, Java, extra JVM arguments and window size. Changing anything shows "Unsaved changes". Save writes `instance.toml` and toasts "Settings saved. They apply the next time you play."; Revert restores the loaded values.

## Sub-features

- `settings-load` shows the form filled in from the instance ("Loading settings..." first).
- `settings-name` renames the instance; the page title, cards and `ferro list` follow.
- `settings-version` covers the Minecraft version arrows. An unsupported loader version falls back to the newest stable one.
- `settings-loader` covers the Vanilla/Fabric/Quilt segments plus loader version arrows ("Newest stable").
- `settings-memory` covers the max/min memory sliders.
- `settings-java` covers the detected-Java picker (Automatic, system installs, custom executable), extra JVM args, and window size presets (Game default, 1280 × 720, 1600 × 900, 1920 × 1080).
- `settings-save` / `settings-revert` cover the dirty tracking and the "Unsaved changes" hint.

## How to get to it (user POV)

- Instances page: double-click a card, then the Settings tab.
- Instances page details panel: the gear button (1063,723), then the Settings tab.
- Home: the sliders button next to Launch on the selected instance, then the Settings tab.
- Instance page Overview: the "Change the version or loader in the Settings tab." row points here.

## Driving it with verify.ps1

Preconditions:

- `launch -Run $r -Demo`. "Custom Java" (Quilt, 2-8 GB, ZGC args, 1920x1080) exercises every field; "The Extremely Long Instance Name..." and "Ünïcödé Wörld ✨" are the worst cases for the name field. Or use an instance created through the UI. Doctor passes.

- **Open.** `& $v act -Run $r -Click 547,32`, then `-DoubleClick 155,375`, then `-Click 648,205 -Wait 800 -Shot 11-settings`. Name field at 337,286, group field 337,379, version arrows 580,496 / 624,496, loader segments Vanilla 130,589 / Fabric 337,589 / Quilt 543,589, loader version arrows 580,679 / 624,679, max memory slider track y=766 (x 28-648), min memory y=842 (scroll for it).
- **Rename.** `-Click 337,286`, then `-Key Backspace -Repeat 30`, then `-Type "Renamed"`. "Unsaved changes" appears next to Save at the bottom.
- **Scroll to Save.** `& $v act -Run $r -Move 337,500 -Wheel -10 -Shot 12-dirty`. Find "Save" / "Revert" in the shot (Save is 140 wide at the left of the form, Revert 160 px right of it) and click Save.
- **Saved.** The shot shows the toast "Settings saved. They apply the next time you play." and the page title "Renamed".
- **Second view.** `& $v cli -Run $r list` shows the new name with the same id. `data/instances/<id>/instance.toml` has `name = "Renamed"`; also memory as `[java] memory_max_mb`, and the loader under `[loader]`.
- **Revert.** Change a field, click Revert. The hint returns to "Changes apply the next time you play." and `instance.toml` is unchanged (compare file hashes before and after).

## Gotchas

- The form is taller than the window. Save/Revert are only reachable after scrolling, so scroll with the pointer over the form (`-Move` first).
- Slider drags aren't supported by the helper (it only sends click = down+up at one point). A click on the track sets the value at that x, which is enough to change it.
- Renaming keeps the id and folder, so CLI commands still use the old id.
- Loader versions load from the network; "Loading..." in the loader version row means wait.
- Coordinates were taken from a screenshot of the unscrolled tab (2026-12-03); the save flow itself hasn't been driven yet. Check against a shot first.
