# Ferro app icon concepts

This folder is design exploration only. Nothing here is wired into the launcher build.

Each concept has:
- a hand-built 256×256 SVG master;
- hand-tuned 16, 24 and 32 px SVG variants;
- PNGs at 16–512 px;
- a multi-size ICO;
- a mockup sheet showing the icon in context (Windows taskbar, Start, desktop, Explorer, Ferro's title bar, tray, and every size on dark and light).

![Overview of the two concepts](overview.png)

The owner's two favourites remain. Everything else (the Spark Core vector master until `45944e2`, Into the Sun, Lucky Iron, Misprint, Pressed, Folded, Velocity F, Crucible, and earlier Fe 26, Ingot Prime, Anvil Forge, Doorway and Orbit Core) is removed but still in the branch history (`e385a6a`, `009e1da`, `3f2dbfc`; Into the Sun and its Pixel Dawn variation until `2487f7b`).

The second round was guided by [HUMAN.md](https://www.human-md.ai/), Briana May's working manifesto: break a rule on purpose and say why; find the idea in a specific, odd place; "make 50 things, throw away 47, talk about the 3".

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

## Shortlist

The owner's shortlist: Spark Core (a bevelled iron nut with a spark breaking out of it) in twelve styles, and two abstract concepts drawn from iron itself (Temper and Damascus). Earlier variations are in the history at `90cb2bf`, `a6a2a69`, `db0076d`, `cbb7a9b` (Block F and Iron Helm), `bb57ac6` (flat, polished and line styles), `e36efae` (Bloom, Block, Voxel and Glow pixel takes), `2487f7b` (paper cut, riso and stained glass takes, and Lattice in pixel art), `1419e91` (Sparks), `05ade20` (Damascus in steel grey with a blue centre), `45944e2` (Spark Ore, and Damascus in pixel, riso and linocut) and `5412485` (Lattice Riso, Field and Meteorite).

How the pixel ones are built:
- Every icon is a 29 × 29 grid of 8 px cells that fills the 232 px tile. It is clipped to the tile's rounded corners and drawn with `shape-rendering="crispEdges"`, so cells stay sharp at 256 and 512 px.
- Only flat colour per cell: no gradients, filters or images.
- Textures are original, seeded noise in block-game colours, not copied from any game.

All variations are 256 px masters with PNGs at 48, 256 and 512 px, with no filters or embedded images. The hand-tuned 16/24/32 versions and the `.ico` come once a design is picked.

![Shortlist](variations/overview.png)

**Spark Core** (`variations/spark-core/`)

Every style uses the same geometry: a pointy-top hexagonal nut (outer radius 86, bore radius 50) lit from the upper left, and a four-point spark (98 px tall, 88 px wide) split into eight facets, lit on the upper-left side of each point.
- **Pixel Forged.** The nut as an item sprite on 2:1 pixel edges, in a nine-tone steel ramp (`#232A38` to `#EEF2F8`). Its bevels are heated blue (`#A9C0FF` mixed in) toward a glowing `#3155C8` bore. A four-point spark in a blue ramp (`#1C2F78` to `#FFFFFF`) sits in a dithered blue halo. Both have a `#07090E` outline.
- **Riso.** Two halftone inks on cream paper (`#F3EEE2`). Slate `#2D3443` shades each face of the nut by how much light it catches, with a solid slate bore and fine slate edges. Blue `#3A5CE0` prints the spark (solid on the shaded facets, halftone on the lit ones) and a halftone glow around the nut, slightly out of register.
- **Etched.** A brushed steel plate (`#F2F5FA` to `#7F8CA2`) with the nut engraved into it: dark cut lines with a bright edge below each. The spark is inlaid blued steel (`#A9C0FF` → `#3A5FD6` lit, `#3A5FD6` → `#121D4D` shaded) in a blue heat glow, with a diagonal sheen and a soft vignette.
- **Linocut.** One blue ink (`#2B49C0`) on cream paper (`#F1EBDD`). A hand-inked block with a sunburst of gouges carved around the nut. The nut's faces are carved with lines that get heavier as the face gets darker; the spark is carved out with a ridge down each point. Gouge nicks and stray ink flecks.
- **Paper cut.** Stacked paper layers on navy (`#161C2B`), each with a soft three-step shadow: a navy disc, the pale nut (`#C9D1DD`) with its shaded lower faces as two further layers, a cut-out bore showing deep blue underneath, and the spark (`#5580FF`, `#C9D7FF`, white) on top.
- **Stained glass.** Lead (`#0C0F16`) cames around a sunburst of blue glass, lighter near the centre. Each face of the nut is two steel-grey panes, the bore is dark blue glass, and the spark is eight blue panes (`#9AB4FF` lit, `#3F63DB` shaded) around a white centre. A soft light falls from the upper left.
- **Flat.** Solid colour only: the six original steel faces (`#D6DDE8` to `#3A4558`), a black bore, a two-tone spark (`#7397FF` / `#3F63DB`) with a pale inner star, and two faint blue rings behind.
- **Line.** A single 6 px line weight: the nut in steel (`#AEB9CB`) with its bevels, the spark outlined in `#5580FF` over it, and a thin pale inner star.
- **Engraving.** Banknote line work on cream paper. A blue guilloche rosette sits inside a double rule. The nut's faces are engraved in slate lines that thicken on the darker faces, with a cross-hatched bore. The spark is engraved in blue lines that run along each facet, thin where lit and heavy where shaded.
- **Enamel pin.** A die-struck metal pin (`#F4F7FB` → `#6A768C`) with flat enamel fills: steel greys for the faces, `#1A2140` for the bore, `#5580FF` for the spark and `#C9D7FF` for its centre. It casts a shadow on the dark tile, with a gloss highlight across the top.
- **Neon.** Neon tubes on a dark wall (`#090C13`): the nut in cool white (`#9FB4D8`) with a break at the top where the spark passes, and the spark in Ferro blue. The glow is the same path stroked five times, wider and fainter each time.
- **Blueprint.** A technical drawing in white on blue (`#2350B8` → `#183A8A`) with a grid, centre lines, a dashed construction circle, a hatched bore, dimension lines with arrowheads (no numbers) and a callout on one corner.

**Temper: Pixel** (`variations/temper/pixel.svg`). When steel is heated, a thin oxide layer colours it straw, then bronze, purple and finally blue: Ferro's accent is the colour of tempered steel. A wavy heat line runs corner to corner across a brushed-steel plate (`#525E73` to `#EEF2F8`). Ragged bands of temper colour step out from it: pale blue `#C9D7FF`, Ferro blue `#5580FF`, dark blue `#2F4CC0`, purple `#5A3AA6`, brown-purple `#7C4566`, bronze `#A5683A`, straw `#C99B4C` and pale straw `#DCC58A`.

**Damascus: Etched** (`variations/damascus/etched.svg`). Pattern-welded steel: layers of bright steel and blued steel, folded and forged together, then etched so the layers show. Here they flow in rings around a raindrop "eye" and out into waves, and Ferro's blue is the blued steel. The layer pattern is traced as contour lines (marching squares) and each blued layer is drawn as a stroke as wide as the layer. Blued layers (`#3A5FD6` to `#121D4D`, lit from the top left) sit on a bright steel plate (`#EEF2F8` to `#7F8CA2`). Bright highlights run down the steel layers, with a diagonal sheen and a soft vignette.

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
