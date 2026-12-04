# Accounts and skins settings

Accounts lists offline and Microsoft accounts, switches the default account, adds offline accounts and removes accounts. Microsoft sign-in starts device-code login when configured; without an Azure app id or on demo data it fails immediately with a clear error instead of hanging. Skins is currently an informational placeholder.

## Sub-features

- `account-list`: each account row shows name/kind/default state, with Use for non-default accounts and Remove.
- `add-offline`: validates a nonempty name, adds it and clears the input.
- `set-default`: Use makes another account the default; the avatar in the top bar follows.
- `remove`: removes an account; removing the default promotes the next account.
- `microsoft`: Sign in surfaces a visible error when the launcher has no approved Azure app id (including demo data), and otherwise shows the device URI/code with an Open page button.
- `avatar-menu`: the top-right avatar menu switches accounts, jumps to Accounts/Skins or Settings, toggles Hide while playing and Animations, and opens the launcher folder.
- `skins`: informational placeholder only; not a functional skin manager yet.

## How to get to it (user POV)

Top bar -> Settings -> Accounts. The top-right avatar menu also links to Accounts and skins and exposes quick settings.

## Driving it with verify.ps1

Preconditions:

- `launch -Run $r -Demo`; doctor passes. Demo accounts are `DemoPlayer` (default), `Alex_Builds`, `x`, and `Sixteen_Chars_16`.
- **Open.** `-Click 700,32`, then Accounts around `-Click 90,306 -Shot 01-accounts` (screenshot first: the section list y positions depend on font/theme).
- **Microsoft error.** In ADD AN ACCOUNT click Sign in in the Microsoft row. Within a second an error toast must say sign-in isn't configured/available; the button must return from Waiting to Sign in. Screenshot the toast.
- **Add offline.** Click the offline input (around x=730,y=520 in the default layout), type `VerifyUser`, click Add. The new row appears and the input clears. `verify.ps1 cli -Run $r account list` is the second view.
- **Default.** Click Use on `Alex_Builds`; the row/default marker and top-right avatar initial change. `accounts.toml` has that uuid as `default`.
- **Remove.** Click Remove on the added `VerifyUser`; it disappears immediately. Then remove the current default only in a disposable run and confirm the next account becomes default in both UI and `accounts.toml`.
- **Avatar quick settings.** Open the avatar at x=1016,y=32. Click Hide while playing and Animations, screenshot the menu after each click, and compare `on_launch` and `animation_ms` in `config.toml`. Click Accounts and skins and confirm Settings/Accounts opens.

## Gotchas

- Microsoft sign-in cannot be completed in demo mode: real sign-in needs network, a browser and an Azure app id approved by Mojang. The required automated proof is the immediate clear error path.
- There is deliberately no confirmation for account removal; removing a Microsoft account discards its stored token.
- The avatar menu is anchored to the top-right. Worst-case themes/fonts make it taller, so screenshot before using fixed lower-row coordinates.
