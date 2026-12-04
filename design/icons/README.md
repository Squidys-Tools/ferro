# Ferro app icon concepts

Design exploration only: nothing here is wired into the launcher build. Each concept has a hand-built 256×256 SVG master, hand-tuned 16/24/32 px SVG variants, rendered PNGs, a multi-size ICO, and a contextual mockup sheet.

![Overview of all concepts](overview.png)

## Concepts

### 1. Velocity F — `velocity-f`

A fast, product-first monogram: a rounded lowercase `f` stem is cut by a forward-sheared crossbar, so the letter reads as both “ferro” and forward motion without using any Minecraft imagery. The blue gradient runs from `#9AB4FF` through the launcher accent `#5580FF` to `#315FD6`, on the shared dark `#181E2B` → `#0D0F15` tile with a `#34405A` edge. At 16 px the curved joins and highlight are removed, the stem and bar are deliberately overweighted, and the result is a crisp, highly legible `F`.

### 2. Spark Core — `spark-core`

A forge spark held inside an iron hexagonal core: the most balanced meeting of the name (“ferro”), energy, and the launcher’s modular/modded ecosystem. The outer ring uses steel tones from `#8794A9` to `#384457`; the four-point spark uses `#A9C0FF`, `#5580FF`, and `#2F55C4` with a white-hot `#FFFFFF` center. At 16 px the ring is thicker, the inner hexagon is enlarged, and the spark becomes a simple high-contrast star that remains recognizable in tray and taskbar use.

### 3. Ingot Prime — `ingot-prime`

A literal but geometric take on iron: a solid faceted ingot with a broad top plane, tapered sides, and a small blue reflected edge. The metal planes move from `#EEF3FA` and `#AEB9CA` into `#536176`/`#384457`, with `#5580FF` used sparingly so the object still reads as iron rather than plastic. At 16 px the end facets and accent are stripped away, leaving a bold two-plane metal lozenge; it is abstract at that size but crisp and distinctive.

### 4. Anvil Forge — `anvil-forge`

A hard-edged side-profile anvil: pointed horn, flat heel, narrow waist, and a rectangular foot, with a small forge spark and a restrained blue glow. The steel body uses the shared `#D7E0EC` → `#8F9CB1` → `#536176` gradient, outlined in `#202839`; the glow and spark use `#5580FF`/`#8EACFF`. At 16 px the highlight and facial detail disappear in favor of a single silhouette plus glow, keeping the shape blocky and readable rather than noisy.

### 5. Strata — `strata`

A non-literal systems metaphor: three forward-sheared plates represent launcher layers—game, loader, mods—and Ferro’s customizability while keeping a sense of speed. The top plate is pale steel (`#EEF3FA`/`#AEB9CA`), the active middle layer is the accent gradient (`#9AB4FF` → `#5580FF` → `#315FD6`), and the lower layer is dark steel (`#8794A9` → `#384457`). At 16 px it becomes three bold horizontal strips with clear separation, one of the cleanest small-size silhouettes in the set.

### 6. Orbit Core — `orbit-core`

A lighter, more cosmic abstraction: a small blue core circled by a steel orbital path and satellite node, suggesting a lightweight launcher core with instances, runtimes, mods, and accounts moving around it. The core uses `#A9C0FF` → `#5580FF` → `#2F55C4`, the ring uses `#D7E0EC`/`#8F9CB1`/`#536176`, and the center is pure white. At 16 px it reduces to a simple ring-plus-dot mark, which stays crisp though the metaphor becomes more generic.

### 7. Crucible — `crucible`

A blue-hot flame rising from a steel crucible: the most expressive forge metaphor, tying “ferro” to heat and making the accent color feel like molten energy rather than decoration. The flame runs from `#A9C0FF` through `#5580FF` to `#2F55C4` with a pale `#DCE8FF` inner flame; the vessel uses `#EEF3FA`/`#AEB9CA` over `#384457`. At 16 px the vessel is compressed into a few solid shapes and the flame dominates, producing a clear blue teardrop-over-cup mark.

## Recommendation

**Velocity F** is the strongest primary candidate: it is the most ownable, the clearest at 16 px, and the best fit for a fast lightweight launcher rather than a game or a blacksmithing tool. **Spark Core** is the best iron-themed alternative and would sit especially well beside the Ferro Dark UI. **Strata** is the safest abstract backup if the owner wants no letterform and no literal metal reference.

## Files

Each concept directory has the same layout:

```text
<concept>/
  icon.svg          # 256x256 hand-built master
  icon-16.svg       # hand-tuned small-size variants
  icon-24.svg
  icon-32.svg
  icon.ico          # 16/24/32/48/64/256, PNG-compressed frames
  mockup.png        # contextual Windows/Ferro mockup sheet
  png/
    icon-16.png     # rendered PNGs: 16, 24, 32, 48, 64, 128, 256, 512
    ...
```

The SVGs contain no embedded rasters and no filter effects. ICO files use the hand-tuned SVG variants for 16, 24, and 32 px; 48/64/256 are rendered from the 256 px master.

## Regenerating

Requires Python 3.11+ with Pillow and `resvg-py` (both free/open-source). The mockups use the Segoe UI fonts that ship with Windows.

```powershell
python -m pip install --user Pillow resvg-py==0.5.0
python design/icons/generate.py
```

Run from the repository root. The script validates every SVG, rewrites every PNG and ICO, rebuilds all seven mockup sheets, and rewrites `overview.png`. It does not change the SVG sources.
