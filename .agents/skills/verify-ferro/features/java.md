# Java management

Settings > Java lists the Mojang runtimes Ferro has installed (component, Java version, size and instances using it) with Repair and Remove actions, plus Java installations detected on the PC. An instance's Settings tab has a Java picker with Automatic, detected installations and a custom executable option; it warns when the chosen major version differs from the Minecraft version's requirement.

## Sub-features

- `java-list` shows installed Mojang runtimes and detected system Java installations.
- `java-repair` re-verifies/re-downloads a runtime; in demo mode it deterministically regenerates missing or changed runtime files.
- `java-remove` removes an unused runtime and refuses one referenced by an instance.
- `java-picker` chooses Automatic, a detected Java, or a custom executable for an instance.
- `java-warning` warns when the chosen Java major version does not match the Minecraft version.

## How to get to it (user POV)

- Top bar Settings, then Java in the Launcher section list.
- Instance page Settings tab, then the Java field.

## Driving it with verify.ps1

Preconditions:

- `launch -Run $r -Demo`; doctor passes. Demo mode writes six fake Mojang runtimes and five system-style Java installs under the run's data root. `& $v cli -Run $r java list` is the non-UI view.

- **Open Java.** `& $v act -Run $r -Click 705,32`, then `-Click 72,255 -Wait 1200 -Shot 01-java`. Runtime rows start near y=250 and are 88 px apart; Repair is near x=988 and Remove near x=1096 in a row.
- **Repair.** Before opening, delete `data/runtimes/java-runtime-alpha/bin/javaw.exe` as fixture damage. Click Repair in the alpha row. The toast says it was repaired and the file exists again.
- **Remove.** Click Remove in an unused runtime row (`java-runtime-beta` in demo data). The row disappears and `java list` no longer shows the component. A used runtime has no Remove button.
- **Instance picker.** Search Instances for `Custom Java`, open it, then Settings. Scroll the form until the Java field is visible, click it (field near 337,535 after five wheel-down notches), and choose a detected Java. In the proven run Azul Zulu 21 was at 347,711; choosing it for Minecraft 26.3 shows the Java 25 warning. Scroll four more notches and click Save (97,717); `data/instances/custom-java/instance.toml` contains the chosen path.

## Gotchas

- The first scan can take a second even in demo mode; wait before trusting the rows.
- The runtime rows and instance form scroll. Screenshot before clicking rather than reusing coordinates blindly.
- Demo mode intentionally refuses custom Java paths outside the demo root; use the detected demo installations for picker proof.
- Coordinates were proven on demo data on 2026-12-04 at the default window size.
