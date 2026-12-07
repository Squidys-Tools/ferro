# Keyboard operation

The launcher can be driven without a mouse. Tab and Shift+Tab move a visible focus ring through interactive controls in draw order, Enter and Space activate the focused control, arrows move inside menus and tab/segmented rows and adjust focused sliders, and Escape still closes menus and dialogs. Dialogs trap focus until they close. Ctrl+1..4 switch Home, Instances, Browse and Settings; Ctrl+F focuses the search field on Instances, Browse and the Logs tab; F5 refreshes Logs, Screenshots or Worlds when that tab is open. The ring uses the themeable `focus` slot and appears only after keyboard use, like `:focus-visible`.

## Sub-features

- `keyboard-focus`: Tab / Shift+Tab traversal, wrapping in the active layer; mouse clicks hide the ring but keep text-field focus.
- `keyboard-activation`: Enter and Space press the focused button, link, toggle, tab or menu row; the ring is themeable as `focus`.
- `keyboard-arrows`: Up/Down/Left/Right move in open menus and across tab or segmented rows; Left/Right adjust focused sliders.
- `keyboard-shortcuts`: Ctrl+1..4 top-level pages, Ctrl+F page search, F5 contextual refresh, Escape close.
- `keyboard-modal`: menus and dialogs own the arrow/Tab order while open; the page order resumes when they close.

## How to get to it (user POV)

- Every page: the keyboard is active as soon as the window is open; press Tab to reveal the focus ring.
- Menus and dialogs open through their normal buttons, then arrow/Tab and Enter/Space operate inside them.

## Driving it with verify.ps1

Preconditions: `launch -Run <id> -Demo` and `doctor` passes. `act -Key` accepts `Enter`, `Escape`, `Backspace`, `Tab`, `Shift+Tab`, `Left`, `Right`, `Up`, `Down`, `Space`, `F5`, single letters/digits and `Ctrl+<key>`; `-Repeat` repeats the action. Evidence run `keyboard-1` used this exact path.

- **Page shortcut and search.** `-Key Ctrl+2 -Shot 01` opens Instances and focuses its nav item. `-Key Ctrl+F -Shot 02` rings the search field; `-Type "crash" -Shot 03` leaves only Crash Test.
- **Keyboard-only create.** Click the passive details panel at 850,500 to clear focus, then `-Key Tab -Repeat 9 -Shot`: New instance is focused. `-Key Space` opens the dialog. `-Key Tab -Repeat 5` focuses Next (one more lands on Cancel; `Shift+Tab` goes back), `-Key Enter` opens the scratch form. `-Key Tab -Repeat 2`, `-Type "Keys"`, `-Key Tab -Repeat 6`, then `-Key Enter` creates it. Second view: `cli -Run <id> list` includes `keys`; the UI opens the Keys instance page with the "Created Keys" toast.
- **Tab-row arrows.** On the instance page click Overview (53,205) once to focus it, then `-Key Right -Shot`: Logs is focused while Overview is still selected. `-Key Enter -Shot` opens Logs.
- **Menu arrows.** Ctrl+3 opens Browse. Click the target picker (170,171), then `-Key Down -Repeat 2 -Shot` moves the ring to Crash Test and `-Key Enter -Shot` selects it.
- **F5 refresh.** Open Crash Test's Screenshots tab (double-click its Instances card at 360,240, then tab 193,205). Copy any existing PNG in `data/instances/crash-test/minecraft/screenshots/` to a new name as an external file change, then `-Key F5 -Shot`: the count and grid gain the new screenshot. Save a directory listing as the file view.
- **Escape.** Open New instance and `-Key Escape`: the dialog closes. The same applies to menus.

## Gotchas

- A ring on an accent-filled primary button is easiest to judge in a full-size screenshot or crop; it is only 2 px wide by default. Themes can widen or recolour it through the `focus` slot.
- `SendMessage` doesn't update `GetKeyState`, so the helper sends Ctrl/Shift as their own key messages and the UI tracks their state itself. Enter, Backspace and Space also send matching `WM_CHAR` messages for text fields.
- The first Tab count includes the centred nav, window buttons and account button before page controls. If a mouse click focused something first, the count starts there instead.
- Proven on demo data 2026-12-04 (evidence run `keyboard-1`). Not driven yet: every slider and keyboard use in the theme editor.
