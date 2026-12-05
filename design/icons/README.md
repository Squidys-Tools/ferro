# Ferro app icon concepts

This folder is design exploration only. Nothing here is wired into the launcher build.

Each concept has:
- a hand-built 256×256 SVG master;
- hand-tuned 16, 24 and 32 px SVG variants;
- PNGs at 16–512 px;
- a multi-size ICO;
- a mockup sheet showing the icon in context (Windows taskbar, Start, desktop, Explorer, Ferro's title bar, tray, and every size on dark and light).

![Overview of the three concepts](overview.png)

The owner's three favourites remain. Everything else (Into the Sun, Lucky Iron, Misprint, Pressed, Folded, Velocity F, Crucible, and earlier Fe 26, Ingot Prime, Anvil Forge, Doorway and Orbit Core) is removed but still in the branch history (`e385a6a`, `009e1da`, `3f2dbfc`; Into the Sun and its Pixel Dawn variation until `2487f7b`).

The second round was guided by [HUMAN.md](https://www.human-md.ai/), Briana May's working manifesto: break a rule on purpose and say why; find the idea in a specific, odd place; "make 50 things, throw away 47, talk about the 3".

## Spark Core (`spark-core`)
A bevelled iron nut with a four-point star breaking out of it, in a blue glow. Iron is the hardware; the spark is the game starting.

**Colours.** The nut's six faces run from `#D6DDE8` to `#3A4558`. The star runs from `#C9D7FF` through `#5580FF` to `#3155C8` around a white core, with a soft blue glow behind it.

**At 16 px.** A two-tone hexagon with a four-point star and a white centre pixel.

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

The owner's shortlist: two pixel-art takes on Spark Core, three abstract concepts drawn from iron itself (Temper, Lattice and Damascus), and two more abstract ideas. Earlier variations are in the history at `90cb2bf`, `a6a2a69`, `db0076d`, `cbb7a9b` (Block F and Iron Helm), `bb57ac6` (flat, polished and line styles), `e36efae` (Bloom, Block, Voxel and Glow pixel takes) and `2487f7b` (paper cut, riso and stained glass takes, and Lattice in pixel art) `1419e91` (Sparks) and `bc005df` (Damascus riso, etched and linocut in blue on cream).

How the pixel ones are built:
- Every icon is a 29 × 29 grid of 8 px cells that fills the 232 px tile. It is clipped to the tile's rounded corners and drawn with `shape-rendering="crispEdges"`, so cells stay sharp at 256 and 512 px.
- Only flat colour per cell: no gradients, filters or images.
- Textures are original, seeded noise in block-game colours, not copied from any game.

All variations are 256 px masters with PNGs at 48, 256 and 512 px, with no filters or embedded images. The hand-tuned 16/24/32 versions and the `.ico` come once a design is picked.

![Shortlist](variations/overview.png)

- **Spark Core: Pixel Forged.** The nut as an item sprite on 2:1 pixel edges, in a nine-tone steel ramp (`#232A38` to `#EEF2F8`). Its bevels are heated blue (`#A9C0FF` mixed in) toward a glowing `#3155C8` bore. A four-point spark in a blue ramp (`#1C2F78` to `#FFFFFF`) sits in a dithered blue halo. Both have a `#07090E` outline.
- **Spark Core: Spark Ore.** The whole tile is a bevelled stone block face. The spark breaks out of the middle along dark cracks, with blue ore glints (`#9AB4FF` / `#5580FF` / `#233F9E`) set in the stone around it.
- **Temper: Pixel** (`variations/temper/pixel.svg`). When steel is heated, a thin oxide layer colours it straw, then bronze, purple and finally blue: Ferro's accent is the colour of tempered steel. A wavy heat line runs corner to corner across a brushed-steel plate (`#525E73` to `#EEF2F8`). Ragged bands of temper colour step out from it: pale blue `#C9D7FF`, Ferro blue `#5580FF`, dark blue `#2F4CC0`, purple `#5A3AA6`, brown-purple `#7C4566`, bronze `#A5683A`, straw `#C99B4C` and pale straw `#DCC58A`.
- **Lattice: Riso** (`variations/lattice/riso.svg`). Iron's crystal is body-centred cubic: a cube of atoms with one more atom at its centre. It is printed risograph-style in two halftone inks on cream paper (`#F3EEE2`). Dark slate `#2D3443` draws the cube's edges and the halftone-shaded corner atoms. Blue `#3A5CE0` draws the centre atom, its bonds to every corner and a halftone glow, slightly out of register. The front face is square-on with the back face up and to the right, so the centre atom sits clear of every corner.

**Damascus** (`variations/damascus/`)

Pattern-welded steel: layers of bright steel and blued steel, folded and forged together, then etched so the layers show. Here they flow in rings around a raindrop "eye" and out into waves. The vector styles are steel grey, with Ferro blue welling up in the layers around the eye; the pixel one alternates bright and blued steel throughout. Every style uses the same layer pattern. The vector ones trace it as contour lines (marching squares) and draw each blued layer as a stroke as wide as the layer.
- **Pixel.** Bright steel (`#8F9BB0` to `#D6DDE8`) and blued steel (`#1C2F78` to `#3155C8`) in the 29 × 29 grid.
- **Riso.** Steel grey: slate `#2D3443` halftone layers on grey stock (`#C3C8D0`), with fine slate lines on the layer boundaries. Around the eye the layers switch to blue `#3A5CE0` ink, slightly out of register.
- **Etched.** Finer layers, as real Damascus has. Dark steel layers (`#565E6D` to `#22262F`, lit from the top left) sit on a steel-grey plate (`#D4D9E1` to `#666F7E`). Around the eye they turn blued (`#4A72F0` to `#1C2F78`), with a faint blue glow, fading back to grey toward the edges. Bright highlights run down the steel layers, with a diagonal sheen and a soft vignette.
- **Linocut.** A block print on grey paper (`#C3C8D0`) in slate ink, with blue `#2B49C0` rolled in around the eye. The layers have slightly uneven carved edges, gouge nicks and stray ink flecks, inside a hand-inked border.

**More ideas** (`variations/ideas/`), as riso prints:
- **Field.** "Ferro" as in ferromagnetic: iron filings lining up between two magnetic poles. The filings are dark slate `#2D3443` dashes laid along traced dipole field lines, with loose filings scattered between. The two poles are blue `#3A5CE0` dots in halftone glows, slightly out of register.
- **Meteorite.** Iron that fell from the sky. A lumpy slice of iron meteorite, etched to show its Widmanstätten pattern: three families of crystal plates crossing at 60°, in slate over a blue halftone sheen. It casts a soft shadow on cream paper.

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
