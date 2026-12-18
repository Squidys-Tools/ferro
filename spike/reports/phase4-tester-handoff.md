# macOS tester handoff — validating ferro on real hardware

Audience: the first person to run ferro on a physical Mac. Everything in this guide was validated in a virtual machine with significant limitations; your job is confirming the things a VM cannot prove, in priority order.

## Installing the nightly

1. Download `ferro-<version>-macos-arm64.zip` from the latest nightly prerelease on GitHub (`Squidys-Tools/ferro` releases) — NOT the `-windows-x64.zip` or `-setup.exe`.
2. Extract the zip. It contains `ferro.app`, `LICENSE`, `README.txt`, `licenses/`.
3. **Before opening the app the first time** (this matters): the build is unsigned/adhoc, so macOS quarantines it. Two working paths:
   - **Recommended:** move/copy `ferro.app` where you want it with `cp -R ferro.app /Applications/` (or any folder) in Terminal, then remove quarantine: `xattr -dr com.apple.quarantine /Applications/ferro.app`.
   - Or: extract, run `xattr -dr com.apple.quarantine` on the extracted `ferro.app` **before first open**, then move it in Finder.
   - If you skip this: Gatekeeper may run the app *translocated* (copied to a random read-only path). It still launches, but don't evaluate anything file-location-sensitive there, and copy it out properly afterward.
4. Open `ferro.app`. First launch of an unsigned app may need right-click → Open → Open.

## Test data safety

ferro stores data in `~/Library/Application Support/ferro` by default. To test without touching anything real, use a throwaway root: in Terminal, `FERRO_HOME=/tmp/ferro-test open -a ferro` (or `/tmp/ferro-test` any folder). Everything ferro writes stays inside that folder; delete it when done.

## Priority test list

### 1. Microsoft sign-in (highest value — never validated end to end)
Settings → Accounts → Sign in. The build uses the first-party Microsoft flow (temporary, until ferro has its own Azure app registration):
- A browser window opens with the Microsoft sign-in page.
- After signing in, the browser lands on a **blank or error-looking page at login.live.com** — that is expected. Copy the **full URL** from the address bar and paste it into the field in ferro's sign-in dialog.
- Expected: the account appears with your Minecraft username; launching uses it.
- **Report exactly**: any error text, whether the browser page was blank vs error, roughly how long each step took. If sign-in fails, the most valuable artifact is `~/Library/Application Support/ferro/` — do not delete it, note the error first.

### 2. The game actually rendering
- Create an instance (1.21.x or newer, vanilla or Fabric) and launch it.
- The VM could never prove the game renders (no accelerated GL). Confirm: the game window appears, reaches the main menu, a world loads. Report the exact Minecraft version and loader.
- While the game runs: quit ferro (Cmd+Q) — the game must keep running (it's a separate process).

### 3. Display and input feel (hardware-only behaviors)
- **Retina:** does text look crisp? Drag the window between two displays of different scaling if available — does it stay crisp?
- **Trackpad scrolling:** scroll instance lists and logs — is it smooth and correctly directed (not reversed)?
- **Mouse wheel** (if you have one): whole-line scrolling.
- **Resize:** drag corners — smooth live-resize, no flicker/artifacts.
- **Fullscreen / zoom** (green-button behavior is ferro's own Window menu → Zoom).

### 4. Window/system integration
- Cmd+Q quits cleanly. Cmd+, opens Settings. Cmd+M minimizes. Cmd+V pastes in text fields.
- File drag-and-drop onto the window (a `.mrpack` or `.zip` modpack, or mods into an instance's Mods tab).
- File/folder pickers (instance settings, java picker).
- With `on launch: hide` configured (default `keep open`): set the launcher to hide on game launch — the window should disappear and come back when the game exits; clicking the Dock icon should also restore it.

### 5. Everything else, lightly
Browse (Modrinth) install a few mods, check for updates, duplicate an instance, look at Logs/Screenshots/Worlds tabs, try a couple of themes (hot-reload), switch light/dark macOS appearance.

## Known limitations (don't report these)

- Minecraft **older than 1.19** refuses to launch on purpose ("can't run natively on this Mac") — Rosetta support is planned.
- In-app launcher self-update does nothing on macOS yet (update checks run, nothing installs) — nightlies are manual downloads for now.
- No x86_64/Intel build, no universal binary, macOS 14+ only.
- `.mrpack` files aren't associated with the app (no double-click-to-install); use drag-and-drop or the new-instance dialog.
- IME/complex text input is not implemented in text fields.

## How to report

For anything wrong: what you did, what happened, what you expected, macOS version (`sw_vers`), Mac model (chip), and whether you used a custom data root. If the app misbehaves badly, `~/Library/Application Support/ferro/` (or your FERRO_HOME folder) contains logs and state — zip it before deleting anything.
