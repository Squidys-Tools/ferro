# Ferro app icon concepts

This folder is design exploration only. Nothing here is wired into the launcher build.

Each concept has:
- a hand-built 256×256 SVG master;
- hand-tuned 16, 24 and 32 px SVG variants;
- PNGs at 16–512 px;
- a multi-size ICO;
- a mockup sheet showing the icon in context (Windows taskbar, Start, desktop, Explorer, Ferro's title bar, tray, and every size on dark and light).

![Overview of the four concepts](overview.png)

The owner's four favourites remain. Everything else (Lucky Iron, Misprint, Pressed, Folded, Velocity F, Crucible, and earlier Fe 26, Ingot Prime, Anvil Forge, Doorway and Orbit Core) is removed but still in the branch history (`e385a6a`, `009e1da`, `3f2dbfc`).

The second round was guided by [HUMAN.md](https://www.human-md.ai/), Briana May's working manifesto: break a rule on purpose and say why; find the idea in a specific, odd place; "make 50 things, throw away 47, talk about the 3".

## Spark Core (`spark-core`)
A bevelled iron nut with a four-point star breaking out of it, in a blue glow. Iron is the hardware; the spark is the game starting.

**Colours.** The nut's six faces run from `#D6DDE8` to `#3A4558`. The star runs from `#C9D7FF` through `#5580FF` to `#3155C8` around a white core, with a soft blue glow behind it.

**At 16 px.** A two-tone hexagon with a four-point star and a white centre pixel.

## Into the Sun (`into-the-sun`)
HUMAN.md's "'Don't shoot into the sun' is a rule. Break it." This is a sunrise photographed straight into the sun, and every new world starts at dawn.

**Colours and details.**
- Sky `#121829` → `#2A2A45` → `#6B4256`, with a bloom of `#FFF3DC` / `#FFD08A` / `#FF8A4A`.
- The sun `#FFFAF0` sits on a dark ridge (`#151A26` → `#07090D`) with an orange rim light `#FFC27A`. Uneven diffraction rays come off it.
- The flare is photographically accurate: hexagonal aperture ghosts lie on the line from the sun through the frame's centre, plus one faint ring (`#C48CFF`).
- An anamorphic streak (`#8EACFF`) runs across the frame. Ferro's blue is there because lens coatings really do tint flare blue.

**At 16 px.** Redrawn to be bolder: a 6 px sun disc on the blue streak, one ray, two ghost blocks, and the orange rim light on the ridge.

## Ferrofluid (`ferrofluid`)
"Ferro" is also the first half of *ferrofluid*: liquid iron that grows spikes near a magnet. This version is the new look, seen from straight above.

**Shapes.** Over a magnet, ferrofluid forms a hexagonal grid of cones (the Rosensweig pattern). The dome is packed with cone tips in that grid. Each tip catches a white highlight on its upper left and a blue reflection on its lower right. Spikes of uneven length lean outward around the rim.

**Colours.** Black ink (`#56627E` → `#020305`) on a pale steel tile (`#F3F6FA` → `#C7CFDB`), with a blue `#5580FF` halo where the fluid sits.

**Rule broken: the dark tile.** It's the only light tile in the set and the darkest mark.

**Risk.** A round, spiky black shape can read as a sea mine or a virus. The glossy highlights and the blue halo are there to make it read as liquid.

**At 16 px.** A drawn-down vector: a black ball with nine short spikes and three highlights. The pale tile also needs its rim on a light taskbar.

## Strata (`strata`)
Three sheared plates (pale steel, accent blue, dark steel), now arranged as an F. Each plate is shorter than the one above, and their left ends line up along one leaning edge that forms the stem.

**Colours.**
- Top plate: `#EEF3FA` → `#738197`.
- Middle plate: `#9AB4FF` → `#5580FF` → `#315FD6`.
- Bottom plate: `#8794A9` → `#384457`.

**At 16 px.** Drawn pixel by pixel. Each plate is three rows and steps one pixel left on its lower edge, so the lean stays crisp instead of blurring.

## Variations: Spark Core and Into the Sun

The two front-runners, four ways each (Cobalt, Ember, Blue Hour and Aperture were dropped; see commit `90cb2bf`). These are only the 256 px dark masters (same tile, rim and no-filter rules as the concepts above), with PNGs at 48, 256 and 512 px. Small sizes come once a variation is picked.

![Variations](variations/overview.png)

**Spark Core**
- **Forged.** The spark lights the nut from inside. Each bevel fades from steel at its outer edge to blue-white (`#A9C0FF` mixed in) at the hole, the hole itself glows `#3A5BD0` → `#0A0D16`, and a `#C9D7FF` line catches the inner edge.
- **Flat.** Two tones and one blue, nothing soft: upper half `#C9D2DF`, lower half `#7D8AA0`, a solid `#5580FF` star cut out of the nut by a 10 px tile-coloured gap, and a white centre. It's the one most likely to survive being printed on a sticker or shrunk.
- **Faceted (3D).** The nut has real thickness: side walls (`#4A5568` → `#262D3B`) show below it, and you can see down into the bore. The spark is a cut gem in eight flat facets lit from the upper left (`#E4ECFF` down to `#233F9E`). It floats, casting a shadow onto the nut.
- **Isometric (3D).** The nut lies flat and is seen from above at an angle. It has a steel top (`#EEF2F8` → `#7F8CA2`), three lit side walls and a threaded bore. The spark climbs out of the hole on a beam of light and washes the top face blue.

**Into the Sun**
- **Sea.** A flat horizon over water. The sun is half set and its reflection breaks into a column of `#FFD08A` glints that fade as they come closer.
- **Blocky.** The ridge is built from blocks, with sunlit tops (`#FFC27A`) only on the blocks near the sun. It's the one Minecraft nod, made from plain geometry rather than borrowed art.
- **Pixel Dawn.** Pixel art on a 29 × 29 grid (8 px cells), in block-game colours. A banded sky is dithered one row at a time. A square sun has square rings of glow and rises behind far hills. A hillside of grass (`#6FAE3E`), dirt (`#8A5A3A`) and stone (`#7D7E86`) sits in front, and the grass tops nearest the sun catch the light. The lens flare is square, in Ferro blue. All the textures are original noise, not copied from any game.
- **Pixel Shore.** The same grid and sky over water blocks (`#2A4594`). The sun's reflection breaks into warm blocks, and a sand-and-grass bank sits on the left.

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
3. rebuilds every mockup sheet and `overview.png`;
4. renders the variation PNGs and `variations/overview.png`.

It never changes the SVG sources. To add a concept, add a folder with the four SVGs and an entry in `CONCEPT_SETS` at the top of `generate.py`.
