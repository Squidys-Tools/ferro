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

## Pixel shortlist, Temper and Lattice

The owner's shortlist in the block-pixel style, plus two abstract concepts, Temper and Lattice, each in pixel art and three other styles. Earlier variations are in the history at `90cb2bf`, `a6a2a69`, `db0076d`, `cbb7a9b` (Block F and Iron Helm), `bb57ac6` (flat, polished and line styles) and `e36efae` (Bloom, Block, Voxel and Glow pixel takes).

How the pixel ones are built:
- Every icon is a 29 × 29 grid of 8 px cells that fills the 232 px tile. It is clipped to the tile's rounded corners and drawn with `shape-rendering="crispEdges"`, so cells stay sharp at 256 and 512 px.
- Only flat colour per cell: no gradients, filters or images.
- Textures are original, seeded noise in block-game colours, not copied from any game.

All variations are 256 px masters with PNGs at 48, 256 and 512 px, with no filters or embedded images. The hand-tuned 16/24/32 versions and the `.ico` come once a design is picked.

![Shortlist, Temper and Lattice](variations/overview.png)

**Shortlist**
- **Spark Core: Pixel Forged.** The nut as an item sprite on 2:1 pixel edges, in a nine-tone steel ramp (`#232A38` to `#EEF2F8`). Its bevels are heated blue (`#A9C0FF` mixed in) toward a glowing `#3155C8` bore. A four-point spark in a blue ramp (`#1C2F78` to `#FFFFFF`) sits in a dithered blue halo. Both have a `#07090E` outline.
- **Spark Core: Spark Ore.** The whole tile is a bevelled stone block face. The spark breaks out of the middle along dark cracks, with blue ore glints (`#9AB4FF` / `#5580FF` / `#233F9E`) set in the stone around it. It's the only light tile.
- **Into the Sun: Pixel Dawn.** The banded sky is dithered one row at a time, with a square sun and square rings of glow rising behind far hills. In front is a hillside of grass (`#6FAE3E`), dirt (`#8A5A3A`) and stone (`#7D7E86`), and the grass tops nearest the sun catch the light. The lens flare is square, in Ferro blue.

**Temper** (`variations/temper/`)

When steel is heated, a thin oxide layer colours it straw, then bronze, purple and finally blue: Ferro's accent is the colour of tempered steel. The temper colours, hottest first: pale blue `#C9D7FF`, Ferro blue `#5580FF`, dark blue `#2F4CC0`, purple `#5B3BA8`, brown-purple `#7F4568`, bronze `#A96A3C`, straw `#CFA257` and pale straw `#E3CF98`.
- **Pixel.** A wavy heat line runs corner to corner across a brushed-steel plate, with ragged bands of temper colour stepping out from it.
- **Paper cut.** A heat spot as nine stacked layers of cut paper, from pale straw out at the edge to a white centre. Each layer is a slightly wobbly round shape and casts a soft three-step shadow on the one below. The steel plate behind is `#C3CBD8` to `#8994A8`.
- **Riso.** A risograph print on cream paper (`#F3EEE2`) in three halftone inks: yellow `#FFD84A`, fluorescent pink `#F0609E` and blue `#3A5CE0`. Each ink has its own screen angle and is slightly out of register. Where the inks overprint (multiply), they mix into the temper colours: pink over yellow makes bronze, and blue over pink makes purple. The centre is bare paper, white-hot.
- **Stained glass.** A rose window: nine rings of glass in the temper colours, cut into more pieces toward the edge. Each piece is a slightly different shade, held in `#0C0F16` lead lines, with light falling from the top left.

**Lattice** (`variations/lattice/`)

Iron's crystal is body-centred cubic: a cube of atoms with one more atom at its centre. The corner atoms are steel; the centre atom is Ferro blue, joined to the corners by blue bonds. Except for the pixel version, the cube is drawn with its front face square-on and its back face up and to the right, so the centre atom sits clear of every corner.
- **Pixel.** The cube turned slightly toward the viewer: shaded steel spheres around a glowing blue sphere in a dithered blue glow.
- **Paper cut.** Layers of paper strips and discs, each with a soft shadow: two navy glow discs, the back frame, blue bond strips, the blue centre atom, then the pale front frame and its atoms on top.
- **Riso.** Two inks on cream paper. Dark slate `#2D3443` draws the edges and halftone-shaded atoms. Blue `#3A5CE0` draws the bonds, a halftone glow and the centre atom, slightly out of register.
- **Stained glass.** The cube as glass panes (a lit top, a shaded side, and four blue front panes split by the bonds), set in a navy sunburst. The atoms are domed jewels: steel `#FFFFFF` to `#3E4859`, and blue `#EEF3FF` to `#1C2F78` at the centre.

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
