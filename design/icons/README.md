# Ferro app icon concepts

This folder is design exploration only. Nothing here is wired into the launcher build.

Each concept has:
- a hand-built 256×256 SVG master;
- hand-tuned 16, 24 and 32 px SVG variants (most 16 px versions are drawn pixel by pixel);
- PNGs at 16–512 px;
- a multi-size ICO;
- a mockup sheet showing the icon in context (Windows taskbar, Start, desktop, Explorer, Ferro's title bar, tray, and every size on dark and light).

![Overview of all concepts](overview.png)

There are two rounds. The **new set** was made after reading [HUMAN.md](https://www.human-md.ai/), Briana May's manifesto on what people still bring to the work. Its lines here are "break the rule on purpose", "find the thing in the weird place", "design for emotional resonance, not correctness" and "I'd rather be specifically wrong than vaguely correct". The **refined** set is the first round, reworked so each concept is the best version of itself.

## New set: less literal, more specific

### Ferrofluid (`ferrofluid`)
"Ferro" is also the first half of *ferrofluid*: liquid iron that grows a crown of spikes under a magnet. This is the strangest and most ownable mark here. It's iron, but alive.

**Shapes.** A glossy black dome sits in its own pool. Five concave spikes rise from it, each built from two quadratic curves meeting at a sharp tip, and each catches one sliver of light along its left flank.

**Rule broken: the dark tile.** Every other launcher icon is a light mark on a dark tile. This one inverts that: a blue tile (`#86A3FF` → `#4F77F2` → `#2C49B4`) carries ink-black fluid (`#232A3A` → `#05070B`). That makes it the only black shape on a blue field in the taskbar.

**At 16 px.** The 16 px version is drawn pixel by pixel. Three spikes go up and two lean out, over a solid pool with a single sheen line. It reads as a crown.

### Lucky Iron (`lucky-iron`)
A horseshoe is the iron object people keep for luck, which suits a launcher: you're about to go somewhere. The ends are still hot from the forge.

**Colours.** The heat runs through the real temper colours of steel, top to bottom: white-hot `#FFF4DC`, orange `#FF7A2F`, straw `#D9A35A`, bronze-purple `#9A5A8C`, then temper blue `#5580FF`, which cools into steel (`#7F8EA8` → `#B7C1D1`). Ferro's accent blue appears because heated steel really does turn that colour. Nothing was added for branding.

**Rule broken: the brand colour.** The icon leads with orange, not blue. Edge, Explorer, Store and most Windows icons are blue, so this is the only warm icon in the taskbar. It also reads as a magnet, which suits the name.

**At 16 px.** A 3 px U with one row per temper band and a nail hole in each leg.

### Fe 26 (`fe-26`)
Iron's periodic-table card: atomic number 26, symbol Fe. It's the most literal reading of "ferro" there is.

**Shapes and colours.** The letterforms are monoline paths with no font dependency, in ink `#141923` on a light steel card (`#F4F6FA` → `#C9D0DC`). The number is blue `#3F68E8` and an accent band `#5580FF` runs along the bottom.

**Rule broken: text in an icon.** You're usually told never to put text in an icon. Two letters are the exception, and here they are the whole idea. On a dark taskbar it's the brightest shape.

**At 16 px.** Pixel-drawn "Fe" with a 2 px stem and the blue band. The "26" is dropped below 24 px.

### Doorway (`doorway`)
The moment before you play: a door left ajar with daylight from another world spilling across the floor. It's about the feeling of launching, not the machinery of a launcher.

**Shapes and colours.**
- A square-topped steel doorway frames light that fades from white `#FFFFFF` to `#8EACFF`.
- The door leaf (`#3A4558` → `#1B212D`) has a small handle and is swung inward.
- A spill of `#8EACFF` → transparent fans out over the tile edge.

**Discarded arch.** An arched top was tried first and dropped: at 16 px it read as a tombstone.

**At 16 px.** A lit rectangle, a 2 px leaf with a handle pixel, and two rows of floor light.

## Refined first round

All six now share one tile:
- a `#1C2332` → `#0C0F15` gradient with a lit rim;
- a slightly larger corner radius;
- 16/24/32 px versions redrawn on the pixel grid instead of scaled down.

### Velocity F (`velocity-f`)
**What changed.** The old version was a stroked "f" with a crossbar. It is now a single solid italic F with a rounded shoulder, sheared 12° forward. The drop shadow sits inside the tile.

**Colours.** `#BCCDFF` → `#5A84FF` → `#3256CC`.

**At 16 px.** A crisp, upright pixel F, chosen because a sheared F smears at that size.

### Spark Core (`spark-core`)
**What changed.** The flat hexagon is now a bevelled iron nut with six lit faces (`#D6DDE8` … `#3A4558`). The star is longer, so its points break out of the nut, and it sits in a blue glow. The two shapes now overlap instead of nesting.

**At 16 px.** A two-tone hexagon with a four-point star and a white core.

### Ingot Prime (`ingot-prime`)
**What changed.** The old gem-like lozenge is now a real cast bar with a wide top face and a short skirt. A blue F (`#A7BCFF` → `#4D76F4`) is stamped into the top, like a maker's mark.

**At 16 px.** Two planes and a pixel F.

### Anvil Forge (`anvil-forge`)
**What changed.** The silhouette was redrawn with:
- a proper tapered horn;
- a heel;
- a waist;
- a foot.

A blue-white bar of hot work (`#4D76F4` → `#D9E4FF`) sits on the face, with rising sparks.

**At 16 px.** A pixel silhouette with a white-hot bar and two spark pixels.

### Strata (`strata`)
**What changed.** The shapes are unchanged at full size: three sheared plates (pale steel, accent blue, dark steel). The small sizes are now snapped to whole pixels, and each plate shears by an exact pixel step.

### Crucible (`crucible`)
**What changed.**
- The teardrop is now a forked, living flame with a pale core (`#E4ECFF`).
- The vessel has a pouring lip.
- A heat halo sits behind it.

### Retired: Orbit Core
Removed in this round. Its ring-and-planet read as a generic Saturn at every size, with nothing specific to Ferro. It is still in the branch history at `e385a6a`.

Other ideas sketched and dropped before drawing:
- a rust bloom (decay is the wrong emotion for a launcher);
- a lodestone compass needle (too close to a generic navigation app);
- a pure 16 px pixel-art F (it reads as a Minecraft imitation).

## Recommendation

**Lucky Iron** is the one to ship. It's:
- the most memorable;
- the only warm icon in a blue taskbar;
- built on a true detail (temper colours) that ties the brand blue to iron;
- a recognisable U at 16 px.

**Ferrofluid** is the bolder alternative if the owner wants a mark that's entirely Ferro's own. **Velocity F** remains the safe, product-first choice.

## Files

```text
<concept>/
  icon.svg          # 256x256 hand-built master
  icon-16.svg       # hand-tuned small-size variants
  icon-24.svg
  icon-32.svg
  icon.ico          # 16/24/32/48/64/256, PNG-compressed frames
  mockup.png        # contextual Windows/Ferro mockup sheet
  png/icon-{16,24,32,48,64,128,256,512}.png
```

The SVGs contain no embedded rasters and no filters. The ICO's 16/24/32 px frames come from the hand-tuned SVGs; 48/64/256 are rendered from the master.

## Regenerating

You need Python 3.11+ with Pillow and `resvg-py` (both free). The mockups use the Segoe UI fonts that ship with Windows.

```powershell
python -m pip install --user Pillow resvg-py==0.5.0
python design/icons/generate.py
```

The script:
1. validates every SVG;
2. rewrites every PNG and ICO;
3. rebuilds every mockup sheet and `overview.png`.

It never changes the SVG sources. To add a concept, add a folder with the four SVGs and an entry in `CONCEPT_SETS` at the top of `generate.py`.
