# Browse and install content

Browse searches Modrinth (or, on a demo root, the fake catalog) for mods, resource packs, shaders or modpacks that fit a target instance (version and loader). Install adds the project and its required dependencies to that instance, and the card's button turns into "Installing...", then a green check and "Installed". The instance's Mods / Resource packs / Shaders tab then lists it.

## Sub-features

- `browse-source` covers the Modrinth / CurseForge switch next to the picker (`ferro ui click segment:browse-sourceCurseForge`). CurseForge on a demo root searches the fake `cf:` catalog; a build without a key shows "CurseForge isn't available in this build." Installing `hand-delivered` (a blocked file) opens "Download from CurseForge"; copy its jar from `demo/blocked` into `demo/downloads` to finish.
- `browse-target` covers the target-instance picker (top left, "<name> · <version> · <loader>") and its dropdown menu of instances.
- `browse-kinds` covers the tabs: Mods / Resource packs / Shaders / Modpacks (the heading changes to "Browse <kind>").
- `browse-search` covers the "Search Modrinth" / "Search CurseForge" field, the result count ("133 results" on demo, "11.3k results" live), "Load more", and "No results."
- `browse-install` covers Install, then Installing..., then Installed, with dependencies pulled in.
- `browse-versions` covers the Versions button, which opens a version picker dialog.
- `browse-empty` covers what Browse shows with no instances: "Create one first." plus a New instance button.

## How to get to it (user POV)

- The Browse item in the top bar (the target defaults to the selected instance).
- Instance page, Mods/Resource packs/Shaders tab: "Add content" opens Browse for that instance and kind.
- Home with no instances: "Browse modpacks".

## Driving it with verify.ps1

Preconditions:

- `launch -Run $r -Demo`. Then create a fresh Fabric instance "Verify Fabric" through the UI with [create-instance](./create-instance.md) (from Instances: 547,32, then 752,96, 938,620, 755,249 + type, 755,433, 938,620). A fresh instance makes the install the only change; the demo instances already hold content.

- **Open.** `& $v act -Run $r -Click 627,32 -Wait 1500 -Shot 02-browse`. "Browse mods", the target "Verify Fabric · 26.3 · Fabric", "133 results", and a 4-column grid; the demo's first card is "Silent Particles".
- **Search.** `-Click 995,171 -Type "silent particles" -Key Enter -Wait 1500 -Shot 03-search`. "1 results" and a single Silent Particles card.
- **Install.** `-Click 97,416 -Wait 200 -Shot 04-installing`, then about 3 s later `-Shot 05-installed`. The card shows a green check with "Installed" in place of the Install button. (Other cards: columns step about 283 px, rows about 182 px from 97,416.)
- **Second view.** `& $v cli -Run $r content verify-fabric *> $ev/05-cli-content.txt` lists `Silent Particles 3.10.4+26.3` and `Loom API 2.14.3+26.3 [dependency]`. `data/instances/verify-fabric/minecraft/mods/` holds both jars (tiny fake files on demo), and `content.json` names both.
- **Instance tab.** `-Click 85,80` ("Back to Instance"), then the Mods tab (268,205). The installed list shows both; shoot it.
- **Live variant (real root).** The same steps work with real projects: search "sodium" for a plain install, or "iris" to pull Sodium in as a dependency. Cards are ordered by live popularity.

## Gotchas

- Results are filtered to the target's version and loader. In the demo catalog, "Swiftlight" has no 26.3 Fabric version, so it shows "No results." for this target even though `ferro search swiftlight` (unfiltered) finds it. Check with `cli search <q> --instance <id>` before deciding a search is broken.
- To replace the query, click the field and `-Key Backspace -Repeat <n>` first; typing appends.
- Search starts on Enter, not while typing.
- The grid loads asynchronously and icons stream in later. Wait about 1.5 s (demo) or 2-3 s (live) after a search or tab change before reading coordinates.
- Proven 2026-12-03 on a demo root (`.verify/demo1/evidence/02-05*`). The Versions dialog, kind tabs and the "Add content" entry haven't been driven yet.
