# Privacy

Last updated: 2026-12-13

ferro is local-first. It has no telemetry, analytics, advertising, or automatic crash-upload system, and it does not send diagnostics anywhere in the background. Network requests are made for the launcher features described below. As with any network traffic, the contacted service can see your IP address and when the request was made.

## What is stored locally

ferro stores its data in `%APPDATA%\ferro` by default. A portable install with `portable.txt` next to the executables uses a `data` folder beside them instead, and `FERRO_HOME` or the CLI's `--root` can point anywhere else.

That data root can contain:

- `accounts.dat`: Minecraft account names and UUIDs, plus the Microsoft refresh token and Minecraft services access token for Microsoft accounts. The file is encrypted with Windows DPAPI so it is intended to be readable only by your Windows user account. Offline accounts have no tokens.
- `config.toml`: launcher settings in plain text, including a custom Microsoft application (client) ID or CurseForge API key only if you choose to add one.
- `instances/`: instance settings, play statistics, content manifests, launch plans, logs and crash reports, screenshots, worlds, server lists, and the Minecraft game directory for each instance.
- Shared caches and downloaded content: Minecraft metadata, libraries, assets, client jars, Java runtimes, mod/resource-pack/shader files, project icons, themes and skins.
- Launcher update state.

Downloaded and staged launcher updates live in the install folder's `.ferro-update` directory, not in the data root (except for demo data). ferro does not write account tokens into launch plans. Launcher errors kept for diagnostics are an in-memory recent-error list, not a hidden persistent telemetry log.

## What ferro contacts

Ordinary downloads identify themselves with a `ferro-launcher/<version>` user agent; update checks use `ferro/<version> (in-app update)`.

| Feature | Hosts that may be contacted | What is sent, and why |
|---|---|---|
| Microsoft sign-in and token refresh | `login.microsoftonline.com`, `user.auth.xboxlive.com`, `xsts.auth.xboxlive.com`, `api.minecraftservices.com` | Microsoft sign-in and token refresh use the `XboxLive.signin XboxLive.offline_access` scope, Xbox Live and XSTS authentication, Minecraft `/launcher/login` (with a `/authentication/login_with_xbox` fallback), `/entitlements/license` and the Minecraft profile endpoint. Starting sign-in automatically opens Microsoft's authorization page in your browser; it returns to a temporary loopback listener on 127.0.0.1. ferro also shows a device code, and Open page opens Microsoft's device-link page; whichever sign-in finishes first is used. |
| Minecraft metadata, game files and Java runtimes | `piston-meta.mojang.com`, `piston-data.mojang.com`, `launcher.mojang.com`, `launchermeta.mojang.com`, `libraries.minecraft.net`, `resources.download.minecraft.net` | Version manifests and metadata, client jars, libraries, assets, logging configurations and Mojang-published Java runtimes. Account tokens are not sent to these download hosts by ferro. |
| Mod loaders | `meta.fabricmc.net`, `maven.fabricmc.net`, `meta.quiltmc.org`, `maven.quiltmc.org`, `maven.neoforged.net`, `maven.minecraftforge.net`, `files.minecraftforge.net` | Loader version metadata, installer jars, libraries and installer processor dependencies needed to prepare an instance. |
| Modrinth | `api.modrinth.com` | Search text and filters, project/version requests, and update checks. To identify or update installed files, ferro sends their SHA-1 hashes. Downloads and icons use the HTTPS file or image URLs supplied by Modrinth, commonly `cdn.modrinth.com`. Modrinth-format packs can also download files from `github.com`, `raw.githubusercontent.com` and `gitlab.com` when the pack says to. |
| CurseForge | `api.curseforge.com` | Search text and filters, project/file requests and update checks, authenticated with a CurseForge API key: official builds include the maintainers' key compiled into the executable, and a key you add to `config.toml` overrides it. To identify local or imported files, ferro can send their CurseForge Murmur2 fingerprints; update checks use project and file IDs. Downloads and icons use CurseForge or forgecdn.net hosts; the key is sent only as `x-api-key` over HTTPS to those hosts and is redacted from diagnostics. Files whose authors disallow third-party downloads are never fetched by ferro; if you choose to download one, your browser contacts CurseForge instead. |
| Multiplayer server status | whatever host and port is saved in an instance's `servers.dat` | A Minecraft Server List Ping handshake, used to show whether that server is online when its Servers tab is loaded or refreshed. No account token is included. |
| Launcher updates | `git.cafe`; release assets can come from `github.com`, `objects.githubusercontent.com` or `release-assets.githubusercontent.com` | A release-list request; the checksums, signature and release zip are downloaded. No account or instance data is sent. Automatic checks and background downloads can be turned off in Settings; installation is never silent and requires the explicit restart action or update command. |

Some metadata can point to additional HTTPS download or icon URLs, so the exact file host can vary by Minecraft version, loader, project or modpack. Opening a project page, release page or issue link also makes your browser contact that site; that browser traffic is outside ferro.

Minecraft itself is a separate program. Once ferro starts it, the game may contact Mojang/Microsoft services, multiplayer servers, Realms, server-supplied resource-pack hosts and other services according to how you use it.

## Diagnostics and problem reports

"Report a problem" collects diagnostics locally and shows a preview before anything leaves the computer. Depending on the instance selected, the report can include the launcher version, operating system, CPU, memory and GPU information, Java installations, instance settings, installed content, recent launcher errors, and redacted game logs or crash reports.

The collector never reads `accounts.dat` or authentication state. Its redactor is designed to remove secrets, tokens, passwords, usernames and server addresses before the preview, markdown or zip bundle is produced. Review the preview carefully anyway, especially before publishing anything.

Nothing is sent automatically. Saving a bundle writes a zip file only where you choose. Copying markdown only uses your clipboard. "Open issue on GitCafe" copies the report markdown and opens a prefilled `git.cafe` issue URL in your browser; because report details are encoded in that URL, opening it is a request to GitCafe even before you decide whether to edit, attach the zip, or submit the issue. Issues in the public ferro tracker are public once submitted.

## Deleting your data

Uninstalling ferro normally removes program files and shortcuts but keeps the data root. To delete it too, tick the uninstaller's delete-data option, or run `"%LOCALAPPDATA%\Programs\Ferro\uninstall.exe" /uninstall /S /delete-data` for a silent uninstall that removes the data root (`%APPDATA%\ferro`, or `FERRO_HOME` if it is set). You can also delete `%APPDATA%\ferro`, a portable install's `data` folder, or your custom `FERRO_HOME`/`--root` folder manually. Deleting the data root removes accounts, instances, worlds, logs, screenshots, skins, themes, caches and downloaded content stored there.

## Contact

Privacy questions and corrections can be reported on the GitCafe issue tracker: <https://git.cafe/squidllee/ferro/issues>
