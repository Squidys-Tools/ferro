# Appearance and the theme editor

Appearance picks a launcher theme. The theme editor live-edits colours, fonts, spacing, slots, effects and images; editing the built-in theme creates a copy. Save writes the JSON theme, Pick from window selects the slot under a click in the real UI, and Import/Export copy theme JSON files.

## Sub-features

- `theme-picker`: built-in Ferro Dark plus demo `ink`, `neon`, `worst-case`, `photo` and intentionally malformed `broken`; readable themes apply and persist, while broken shows an error and keeps the current theme/config.
- `theme-reset`: Ctrl+Alt+A returns to the built-in theme and persists `ferro-dark`.
- `editor-base`: theme name, canvas and accent colours.
- `editor-fonts`: body/title/log font steppers, body/title sizes, radius and spacing.
- `editor-slots`: fill/border/text colour channels, opacity, border/radius, effect and image opacity.
- `pick-from-window`: click a part of the normal UI and the editor selects that slot.
- `save-import-export`: Save writes `<themes>/<id>.json`; Import validates and copies a JSON theme without overwriting an existing id; Export writes the current draft.

## How to get to it (user POV)

Top bar -> Settings -> Appearance. Click a theme card to use it, or Edit theme / Customise (copy) to open the editor. Ctrl+Alt+A works anywhere in the launcher.

## Driving it with verify.ps1

Preconditions:

- `launch -Run $r -Demo`; doctor passes. Open Settings with `-Click 700,32`, then Appearance around `-Click 90,195`. Screenshot before clicking because card rows depend on theme count.
- **Picker.** Theme cards begin near x=245/y=150 and x=620/y=150. Click `worst-case` and `photo`, screenshot each, and confirm the app stays readable. `data/config.toml` gets the clicked `theme` value.
- **Broken.** Click the `broken` card. The visible theme must not silently change to the broken file: an error toast says it couldn't be read and `config.toml` keeps the previous valid id.
- **Reset.** `-Key CtrlAltA -Wait 500 -Shot NN-reset`; `config.toml` contains `theme = "ferro-dark"`.
- **Editor.** The editor row is below the card grid; with the demo themes it is around y=455 and its primary button around x=825,y=475. Click it. Toolbar buttons are right-aligned near y=80: Pick from window x=820, Save x=910, Export x=975, Import x=1040, Close x=1125 (measure from the screenshot).
- **Base and fonts.** Change the name field (x=250,y=125), hex fields on Background & accent, one font stepper arrow, and sliders; the whole launcher changes immediately and the header says unsaved changes. Click Save and confirm `<data>/themes/<id>.json` and `theme = "<id>"` in config.toml.
- **Slots and picking.** Scroll the editor left list, choose a slot such as `content` or `card`, change fill opacity/colour/effect strength, then use Pick from window. In the one-shot picking mode click the target in Home; the editor returns with that slot selected.
- **Import/export.** Native file dialogs cannot be driven with this helper's window messages. Smoke-click Import/Export only if you can complete the dialog manually; otherwise verify their logic by copying a valid JSON theme into `data/themes` and by inspecting exported files when a dialog was completed. Record this limitation in evidence rather than pretending it was automated.

## Gotchas

- The editor mutates the live theme as you type; Close discards unsaved draft changes by reloading the saved theme.
- Font order comes from the OS font directory and is not alphabetical.
- The photo theme intentionally uses a background image. The broken JSON file is intentional demo coverage, not seed corruption.
- Image picking uses the same native dialog limitation as Import/Export; type a file name such as `demo-background.png` into the image field instead.
