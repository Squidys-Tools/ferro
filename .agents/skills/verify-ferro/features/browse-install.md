# Browse and install content

Browse searches Modrinth for mods, resource packs, shaders or modpacks that fit a target instance (version and loader). Install adds the project and its required dependencies to that instance, and the card's button turns into "Installing...", then "Installed". The instance's Mods / Resource packs / Shaders tab then lists it.

## Sub-features

- `browse-target` covers the target-instance picker (top left, "<name> · <version> · <loader>") and its dropdown menu of instances.
- `browse-kinds` covers the tabs: Mods / Resource packs / Shaders / Modpacks (the heading changes to "Browse <kind>").
- `browse-search` covers the "Search Modrinth" field, the result count ("11.3k results"), "Load more", and "No results."
- `browse-install` covers Install, then Installing..., then Installed, with dependencies pulled in.
- `browse-versions` covers the Versions button, which opens a version picker dialog.
- `browse-empty` covers what Browse shows with no instances: "Create one first." plus a New instance button.

## How to get to it (user POV)

- The Browse item in the top bar (the target defaults to the selected instance).
- Instance page, Mods/Resource packs/Shaders tab: "Add content" opens Browse for that instance and kind.
- Home with no instances: "Browse modpacks".

## Driving it with verify.ps1

Preconditions:

- A Fabric instance (create one with [create-instance](./create-instance.md), or, as setup before `launch`, `& $v cli -Run $r create "Verify Fabric" --loader fabric`. A `cli` create while the UI runs doesn't show up until a relaunch) and network access to Modrinth.

- **Open.** `& $v act -Run $r -Click 627,32 -Wait 3000 -Shot 20-browse`. "Browse mods", the target "Verify Fabric · 26.3 · Fabric", and a 4-column result grid. With default sorting, the first card is usually Fabric API.
- **Search.** `-Click 995,171 -Type "sodium" -Key Enter -Wait 3000 -Shot 21-search`. The results narrow; find the Sodium card in the shot.
- **Install.** Click that card's "Install" button (blue, bottom left of the card; first card at 97,416, columns step about 283 px, rows about 182 px). `-Wait 500 -Shot 22-installing`, then a few seconds later `-Shot 23-installed`. The button reads "Installed".
- **Second view.** `& $v cli -Run $r content verify-fabric *> $ev/23-content.txt` lists Sodium. `data/instances/verify-fabric/content.json` names it, and a `.jar` sits in `data/instances/verify-fabric/minecraft/mods/`.
- **Instance tab.** `-Click 85,80` ("Back to ...") or open the instance and its Mods tab (177,205). The installed list shows the mod; shoot it.
- **Dependency case.** Install "Iris Shaders"; Sodium is pulled in as a dependency (see AGENTS.md: `ferro install test iris`).

## Gotchas

- The grid loads asynchronously and icons stream in later. Wait 2-3 s after any search or tab change before reading coordinates.
- Search starts on Enter (the field returns `submitted`), not while typing.
- Modrinth popularity changes the order. Never hard-code a card position; find the card in a fresh shot.
- Results are filtered to the target's version and loader, so a vanilla target shows few or no mods.
- Coordinates from the 2026-12-03 Browse screenshot; the install itself hasn't been driven yet.
