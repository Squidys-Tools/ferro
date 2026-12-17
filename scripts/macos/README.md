# macOS build/packaging helpers

Read `spike/reports/phase1-build-macos.md` first — it documents what's validated,
the distribution-format decision (ferro.app zip only, adhoc-signed, unsigned)
and the open items.

| file | role |
|---|---|
| `Info.plist.in` | bundle plist template; `@VERSION@` substituted by `bundle.sh` |
| `bundle.sh` | assembles + adhoc-signs `ferro.app` from the three binaries; also `--emit-plist` |
| `zip_release.py` | deterministic zip writer used for the release artifact |
| `make_icns.sh` | regenerates `ferro.icns` from `scripts/generate_icon.py` geometry (needs Pillow + resvg-py) |
| `ferro.icns` | committed app icon — regenerate only when the icon geometry changes |

Entry points live at the repo root / scripts root, mirroring the Windows files:

- `build-macos.sh` ↔ `build.ps1`
- `scripts/release-macos.sh` ↔ `scripts/release.ps1`

CI is `.github/workflows/macos-ci.yml` (additive; `ci.yml` stays Windows-only).
