# Ferro app icon concepts

This folder is design exploration only. Nothing here is wired into the launcher build.

Each concept has:
- a hand-built 256×256 SVG master;
- hand-tuned 16, 24 and 32 px SVG variants (most are drawn pixel by pixel);
- PNGs at 16–512 px;
- a multi-size ICO;
- a mockup sheet showing the icon in context (Windows taskbar, Start, desktop, Explorer, Ferro's title bar, tray, and every size on dark and light).

![Overview of all concepts](overview.png)

## How this round was made

The second round follows [HUMAN.md](https://www.human-md.ai/), Briana May's working manifesto. The full text is on the page itself, under "read". Four lines from it shaped the work:
- **"Make 50 things. Throw away 47. Talk about the 3."** Only three concepts are put forward. The rest stay in the folder as experiments, because the manifesto also says to "show people the in-between, mess, experiments".
- **"Symmetry is a rule. Break it… If you can't say why you broke it, you didn't break it, you just missed."** Every concept below names the rule it breaks and why.
- **"Find the thing in the weird place."** Each idea comes from a specific object or fact, not from image-search launcher icons.
- **"I'd rather be specifically wrong than vaguely correct."**

The owner turned down Fe 26, Ingot Prime, Anvil Forge and Doorway, and they have been removed. Misprint, Into the Sun, Pressed and Folded replace them. Orbit Core was retired in the previous round. All five are still in the branch history (`e385a6a`, `009e1da`).

## Shortlist: the three worth talking about

### Lucky Iron (`lucky-iron`) — recommended
A horseshoe is the iron object people keep for luck, which suits a launcher: you're about to go somewhere.

**Colours.** The left leg has just come out of the forge, and its heat runs through the real temper colours of steel: white-hot `#FFF4DC`, orange `#FF7A2F`, straw `#D9A35A`, bronze-purple `#9A5A8C`, then temper blue `#5580FF`, cooling into steel (`#7F8EA8` → `#B7C1D1`). The right leg has already cooled and shows only the last bands. Ferro's accent blue is in the icon because heated steel really turns that colour, not because it was added for branding.

**Rules broken.**
- *The brand colour.* It leads with orange, so it's the only warm icon in a blue Windows taskbar.
- *Symmetry.* Only one leg is hot, so the shape tells a moment in time: someone was holding it a second ago.

**At 16 px.** A 3 px U with one row per temper band, a nail hole in each leg, and a hotter left leg.

### Ferrofluid (`ferrofluid`)
"Ferro" is also the first half of *ferrofluid*: liquid iron that grows a crown of spikes near a magnet. It's iron, but alive, and no other launcher could use it.

**Shapes.** A glossy black dome sits in its own pool. Its spikes are concave curves, and each catches one sliver of light on its flank.

**Rules broken.**
- *Symmetry.* The spikes are uneven and lean toward a magnet just outside the top-right corner of the tile. You can't see the magnet; the fluid tells you where it is.
- *The dark tile.* Every other icon here is a light mark on a dark tile. This one is ink (`#232A3A` → `#05070B`) on a blue tile (`#86A3FF` → `#4F77F2` → `#2C49B4`).

**At 16 px.** Drawn pixel by pixel: rising spikes that lean right, over a solid pool with one sheen line.

### Misprint (`misprint`)
This one takes HUMAN.md's first "weird place" literally: a misprinted ticket. It is a two-colour ticket for the next session, and the blue plate missed. The F is printed in ink `#1A1F2B` on warm paper (`#F6F1E5` → `#DDD4C0`), and the blue `#5580FF` plate landed 9 px right and 7 px up.

**Shapes.**
- Notched sides and a perforated stub (`#B9AE95`).
- A punched hole, cut out of the path so the tile shows through.
- A few printed lines and a barcode.
- The ticket is tilted 7° and has a real drop shadow.

**Rule broken: registration.** In print, the plates must line up. Here they don't, on purpose. It is "the photograph that's almost in focus", and it makes the F look printed by a person rather than generated. The offset goes up and to the right, the opposite of a drop shadow, so it can't be read as one.

**At 16 px.** Cream ticket, notches, an ink F with a 1 px blue ghost up and to the right, a punched hole, and stub lines. It's the clearest shape on the light taskbar.

## Experiments: kept to show the in-between

### Into the Sun (`into-the-sun`)
"'Don't shoot into the sun' is a rule. Break it." This is a sunrise photographed straight into the sun, and every new world starts at dawn.

**Colours and details.**
- Sky `#121829` → `#2A2A45` → `#6B4256`, with a bloom of `#FFF3DC` / `#FFD08A` / `#FF8A4A`.
- The sun `#FFFAF0` sits on a dark ridge (`#151A26` → `#07090D`) with an orange rim light `#FFC27A`. Uneven diffraction rays come off it.
- The flare is photographically accurate: hexagonal aperture ghosts lie on the line from the sun through the frame's centre, plus one faint ring (`#C48CFF`).
- An anamorphic streak (`#8EACFF`) runs across the frame. Ferro's blue appears because lens coatings really do tint flare blue.

**Why it isn't on the shortlist.** It's the most atmospheric at 256 px, but it's a picture, not a mark. At 16 px it becomes a warm smudge with a blue line through it.

### Pressed (`pressed`)
HUMAN.md's "make someone laugh out loud on a train". This is the wrong kind of iron: a clothes iron, ironing wrinkled striped fabric flat.

**Details.**
- In front of the iron, the stripes (`#5580FF`) are still wavy. Behind it, they are ruler-straight.
- The soleplate is Ferro blue (`#DFE8FF` → `#7D9DFF` → `#4A72F2`). The body is `#EEF2F8` → `#6C798F`, and the fabric is `#EEF2F8` → `#C3CDDC`.

The joke fits the product: Ferro smooths out the mess of mods and versions.

**Why it isn't on the shortlist.** It's funny once, and at 16 px it reads as "appliance". The 16 px version still has a soleplate and two wavy-to-straight stripes.

### Folded (`folded`)
"The way your grandfather folded a napkin": one strip of iron folded into an F.

**Details.**
- The top bar shows the bright face (`#F4F6FA` → `#B3BDCD`).
- A 45° crease turns the strip down into the stem, which shows the blued back (`#9BB4FF` → `#5580FF` → `#2F4FC0`).
- The strip folds back behind the stem and turns out again as the middle bar, tucked into the stem's shadow.

Every colour change is where a real strip would flip over.

**Why it isn't on the shortlist.** It's well made but close to the other F marks, and the fold only shows at 48 px and up. At 16 px it's an F with a diagonal crease pixel line.

## Refined first round

These four come from the first round and now share one tile: a `#1C2332` → `#0C0F15` gradient with a lit rim. Their 16/24/32 px versions are redrawn on the pixel grid.

- **Velocity F** (`velocity-f`). A solid italic F with a rounded shoulder, sheared 12° (`#BCCDFF` → `#5A84FF` → `#3256CC`). The 16 px version is upright, because a sheared F smears at that size. This is the safe, product-first option.
- **Spark Core** (`spark-core`). A bevelled iron nut (`#D6DDE8` … `#3A4558`) with a long four-point star breaking out of it, in a blue glow.
- **Strata** (`strata`). Three sheared plates: pale steel, accent blue and dark steel. The small sizes shear by exact pixel steps.
- **Crucible** (`crucible`). A forked flame with a pale core (`#E4ECFF`), a vessel with a pouring lip, and a heat halo.

Ideas sketched and dropped before drawing:
- a rust bloom (decay is the wrong emotion);
- a lodestone compass (too generic);
- a zoetrope cat (it doesn't survive 16 px);
- a pure pixel-art F (it reads as a Minecraft imitation).

## Recommendation

**Ship Lucky Iron.** It's the most memorable mark, the only warm icon in a blue taskbar, and a recognisable U at 16 px. Its one true detail, temper colours, ties Ferro's blue to iron.

**Ferrofluid** is the bolder alternative: a mark entirely Ferro's own. **Misprint** is the most human and the clearest at small sizes, but its warm paper makes it look less like an app and more like a ticket.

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
