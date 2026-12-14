# Accounts and skins settings

Accounts lists offline and Microsoft accounts, switches the default account, adds offline accounts and removes accounts. Microsoft sign-in races browser/PKCE with device-code login when configured; demo data uses a deterministic fake sign-in so the dialog and cancellation can be proven without network. Without an Azure app id the Microsoft row is unavailable. Skins is a local skin library.

## Sub-features

- `account-list`: each account row shows name/kind/default state, with Use for non-default accounts and Remove.
- `add-offline`: validates a nonempty name, adds it and clears the input.
- `offline-gate`: outside demo/dev builds, offline accounts are hidden behind a "Sign in required" explanation until a Microsoft account with verified Minecraft ownership is stored.
- `set-default`: Use makes another account the default; the avatar in the top bar follows.
- `remove`: removes an account; removing the default promotes the next account.
- `microsoft`: Sign in opens a dialog with the device code, Copy, Open page and Cancel. Cancel stops both the browser/PKCE and device-code paths. Without a Microsoft application id the row says sign-in is unavailable in this build.
- `avatar-menu`: the top-right avatar menu switches accounts, jumps to Accounts/Skins or Settings, toggles Hide while playing and Animations, and opens the launcher folder.
- `skins`: the local skin library; use `features/skins.md` for its proof steps.

## How to get to it (user POV)

Top bar -> Settings -> Accounts. The top-right avatar menu also links to Accounts and skins and exposes quick settings.

## Driving it with verify.ps1

Preconditions:

- `launch -Run $r -Demo`; doctor passes. Demo accounts are `DemoPlayer` (default), `Alex_Builds`, `x`, and `Sixteen_Chars_16`.
- **Open.** `-Click 700,32`, then Accounts around `-Click 90,306 -Shot 01-accounts` (screenshot first: the section list y positions depend on font/theme).
- **Microsoft dialog and cancel.** In ADD AN ACCOUNT click `button:microsoft-signin`. The dialog must show `FERRO-DEMO` plus `button:signin-copy`, `button:signin-open` and `button:signin-cancel`; screenshot it. Click Copy and screenshot the "Copied sign-in code" toast if visible. Click Cancel; the dialog must close and the Microsoft row must return to Sign in. `verify.ps1 ui -Run $r state` is the second view.
- **Offline gate on an empty real root.** For a non-demo run, open Settings > Accounts before adding any account: the Offline account row must say a Microsoft account that owns Minecraft is required and must not show the player-name input. `verify.ps1 cli -Run $r account offline VerifyUser` must fail with the same explanation.
- **Add offline.** Click the offline input (around x=730,y=520 in the default layout), type `VerifyUser`, click Add. The new row appears and the input clears. `verify.ps1 cli -Run $r account list` is the second view.
- **Default.** Click Use on `Alex_Builds`; the row/default marker and top-right avatar initial change. `accounts.dat` changes (it is encrypted, so use CLI `account list` rather than reading tokens).
- **Remove.** Click Remove on the added `VerifyUser`; it disappears immediately. Then remove the current default only in a disposable run and confirm the next account becomes default in both UI and CLI `account list`.
- **Avatar quick settings.** Open the avatar at x=1016,y=32. Click Hide while playing and Animations, screenshot the menu after each click, and compare `on_launch` and `animation_ms` in `config.toml`. Click Accounts and skins and confirm Settings/Accounts opens.

## Gotchas

- Microsoft sign-in cannot be completed against live services in automated proof: real sign-in needs network, a browser and an Azure app id approved by Mojang. Demo mode proves the real dialog/event/cancel path with a fake core sign-in only.
- There is deliberately no confirmation for account removal; removing a Microsoft account discards its stored token.
- The avatar menu is anchored to the top-right. Worst-case themes/fonts make it taller, so screenshot before using fixed lower-row coordinates.
