# NeoForge and Forge instances

A user can pick NeoForge or Forge in the New instance loader row and in instance Settings. Instances show the loader name and version in subtitles/details, cards carry a loader-colour strip, and launching NeoForge/Forge uses the loader installer rather than a simple meta profile.

## Sub-features

- `loader-create` creates a NeoForge or Forge instance from the scratch form.
- `loader-settings` shows the selected loader and its versions in the instance Settings tab.
- `loader-demo-data` includes offline NeoForge/Forge versions and pre-made instances so every flow works without network.
- `loader-install-launch` downloads the installer, runs its processors once, caches the result, and launches the patched game.

## How to get to it (user POV)

- Instances -> New instance -> Start from scratch -> Mod loader.
- Instance page -> Settings -> Mod loader / Loader version.

## Driving it with verify.ps1

Preconditions:

- `launch -Run $r -Demo`; doctor passes. Demo data includes `NeoForge Adventures` (1.21.1) and `Forge Classics` (1.20.1).

- **Open the form.** Instances (547,32), New instance (752,96), Next (938,620). The loader row is Vanilla 545,433 / Fabric 648,433 / Quilt 754,433 / NeoForge 850,433 / Forge 954,433.
- **Create NeoForge.** Click the Name field (755,249), type a name, click NeoForge (850,433), shoot the filled form, then Create (938,620). The instance page opens with a subtitle such as `26.3 - NeoForge 21.1.268` and a creation toast.
- **Settings.** Click Settings (581,205). NeoForge is selected in the five-part loader row and Loader version shows `21.1.268`.
- **Second view.** `verify.ps1 cli -Run $r list` shows `neoforge 21.1.268`; `data/instances/<id>/instance.toml` has `[loader] kind = "neoforge"`.
- **Real install/launch.** On a real `-Seed` run, create a NeoForge 1.21.1 instance, launch it, and inspect `logs/game-output.log` for `NeoForge <version>` plus the game window title `Minecraft NeoForge* 1.21.1`. Purge the run afterwards.

## Gotchas

- Real first launches download Java, the client, loader installer/libraries and assets (about 1 GB), then run installer processors; later instances with the same loader version reuse the cache in `meta/loaders/*.install.json`.
- Demo mode does not exercise installer processors or the real JVM.
- Verified 2026-12-04 at scale 1.0 on demo data (UI creation/settings) and on a real network run (NeoForge 21.1.268 for Minecraft 1.21.1 reached the main-menu accessibility screen).
