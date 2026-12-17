# Phase 4 report — macOS zip in the nightly release pipeline

Stream: nightly pipeline extension. Date: 2026-12-17.
Branch `nightly-macos` off `macos-port` (83a7da2). Changed files:
`.github/workflows/nightly.yml` (restructured), `AGENTS.md` (two sentences
updated to match). No push, no PR.

**Status: implemented and statically validated (YAML parse + actionlint clean,
stamping tested on real BSD sed). The workflow cannot be test-run from here —
the first live run is the real validation; risks are listed at the bottom.**

---

## Job graph

Before:

```
resolve ──> build (windows-2025) ──> publish
              ├─ require signing key          (fail closed)
              ├─ clippy, tests, release.ps1, odin tests
              ├─ stamp nightly version
              ├─ Checksums + Sign SHA256SUMS  (Windows-only files)
              └─ upload artifact "nightly"
```

After:

```
resolve ──┬──> build-windows (windows-2025) ──┐
          │     clippy/tests/release.ps1/odin   │
          │     tests, stamp, upload            │
          │     "nightly-windows" (zip+setup)   ├──> sign (windows-2025) ──> publish
          └──> build-macos (macos-15)           │     ├─ require key (fail closed, 1st step)
                MACOS_PACKAGES clippy/tests,    │     ├─ download both platform artifacts
                stamp, release-macos.sh, odin   │     ├─ Checksums over ALL files
                tests, upload "nightly-macos" ──┘     ├─ cargo run -p ferro-sign -- sign
                                                      └─ upload artifact "nightly" (everything)
```

`resolve` is byte-identical (MIN_GAP_MINUTES, PAUSE_NIGHTLY, force input,
version arithmetic, previous-nightly lookup). `publish` is byte-identical
except `needs: [resolve, build]` → `needs: [resolve, sign]`; it attaches
`dist/*` as before, which now contains both zips, setup.exe, SHA256SUMS and
SHA256SUMS.sig. Draft-then-publish, keep-30 pruning, cron, concurrency group
and permissions untouched.

## Format decisions

- **One SHA256SUMS over everything.** The Checksums step is byte-for-byte the
  same PowerShell that ran in the old build job (and still runs in release.yml):
  `"{hash-lower}  {name}"` per line, joined with `\n` plus trailing newline,
  UTF-8 no BOM. `self_update::parse_sums` splits on the first whitespace run
  and accepts exactly this; ordering of lines is irrelevant to it. The step now
  additionally fails with a clear message if any of the three expected files
  (`ferro-<v>-windows-x64.zip`, `ferro-<v>-macos-arm64.zip`, `ferro-<v>-setup.exe`,
  version from `needs.resolve.outputs.version`) is missing, so a broken
  artifact pipeline can never produce a signed-but-incomplete SHA256SUMS.
- **The sign job runs on windows-2025, not ubuntu-latest.** The brief allowed
  ubuntu because "ferro-sign is pure Rust" — but ferro-sign *links ferro-core*
  (for `update_key::RELEASE_KEYS` and the self-verification), and ferro-core
  does not compile on Linux: `sys/mod.rs` only re-exports the platform symbols
  (`open_url`, `os_version`, `physical_memory_mb`, …) under `cfg(windows)` /
  `cfg(target_os = "macos")`, while `core.rs`, `rules.rs` and others use them
  unconditionally. Windows is also the strongest guarantee of byte-format
  identicalness for SHA256SUMS, since the checksum step is a verbatim copy of
  what produced every signed sums file to date. Signing itself fails closed in
  three independent places, as before: the dedicated first step refuses a
  missing `UPDATE_SIGNING_KEY`; `ferro-sign sign` itself refuses a missing key
  or a key whose public half isn't in `RELEASE_KEYS`; the step throws if the
  exit code is non-zero.
- **Version stamping is replicated, not shared.** Each platform job stamps the
  identical `needs.resolve.outputs.version` into Cargo.toml (Windows: the
  original PowerShell regex step, verbatim; macOS: a sed using the same
  `/\[workspace\.package\]/,/^\[/` range `scripts/release-macos.sh` already
  uses to *read* the version, verified afterwards by re-reading and comparing).
  Tested locally against the real Cargo.toml with BSD sed (same as the
  macos-15 runner): exactly the `[workspace.package]` version line changes.
  Because both jobs derive the name from the same resolve output, the zips
  always carry the identical version — `release.ps1` and `release-macos.sh`
  both name their artifacts `ferro-<workspace-version>-<platform>` from the
  stamped Cargo.toml.
- **build-macos mirrors macos-ci.yml exactly**: macos-15, rustup
  stable-aarch64-apple-darwin with clippy, the tarball Odin install
  (`odin-macos-arm64-*.tar.gz`, find + chmod + GITHUB_PATH), clippy/tests with
  `MACOS_PACKAGES`/`MACOS_TARGET` (now workflow-level env in nightly.yml,
  copied verbatim from macos-ci.yml), `scripts/release-macos.sh` with the same
  CURSEFORGE_API_KEY / FERRO_MSA_CLIENT_ID secret wiring, then the Odin UI
  tests (copied, including the comment explaining they must run after the
  release build because `ui/.generated` shaders are needed). The macos-ci
  CLI-smoke step was not copied — the brief enumerates the job content and
  doesn't include it; `release-macos.sh` itself already hard-fails if any of
  the three binaries is missing.
- **Artifact choreography.** build-windows uploads `dist/*.zip` +
  `dist/*-setup.exe` as `nightly-windows`; build-macos uploads `dist/*.zip` as
  `nightly-macos`; both `if-no-files-found: error`, 1-day retention. The sign
  job downloads both flat into `dist/` (download-artifact merges into one
  directory; the leaf names are disjoint by construction). Nothing outside
  nightly.yml referenced the old intermediate artifact names — publish's
  contract is still the single artifact `nightly`, unchanged.
- **rust-cache keys.** build-windows keeps `shared-key: nightly`;
  build-macos uses the same shared key (caches are scoped by host triple —
  no collision). The sign job gets its own `shared-key: nightly-sign`: it
  compiles ferro-sign in debug while build-windows compiles the workspace in
  release, and both restore by the same Cargo.lock hash — sharing the key
  would have them overwrite each other's cache every run. First run of the
  sign job is cold either way (~10-20 min compile of ferro-core's dependency
  tree in the worst case; timeout is 45 min).
- **Shell types**: unchanged from the copied originals — `shell: pwsh` where
  the original had it (all multi-line Windows steps), implicit default shell
  for the trivial one-line `run` steps exactly as in all four existing
  workflow files. Multi-line bash steps on ubuntu/macos runners run under the
  bash default, matching macos-ci.yml byte for byte.

## Validation done

- `ruby -ryaml` parse: OK; job graph extracted from the parsed YAML shows
  `sign.needs = [resolve, build-windows, build-macos]`,
  `publish.needs = [resolve, sign]`, both builds `needs: resolve` +
  `if: needs.resolve.outputs.due == 'true'`. The no-op path (PAUSE_NIGHTLY,
  quiet main, no force) resolves exactly as before: resolve runs and reports
  `due=false`, both builds skip, sign and publish skip through needs
  propagation — same observable behavior as today's `build` skip.
- `actionlint` v1.7.7 (downloaded binary, darwin/arm64): **clean** on the new
  nightly.yml, and clean on the three untouched workflows as a baseline. It
  type-checks the `${{ }}` expressions, needs chains, action refs and shell
  usage beyond a plain YAML parse.
- macOS sed stamping: exercised against a copy of the real Cargo.toml — the
  substitution hits exactly the `[workspace.package]` version line, the
  verification re-read matches, other version lines untouched.
- Skipped-cause analysis (manual): a failing or cancelled platform build
  propagates as skipped to sign and publish — a partial nightly (e.g. Windows
  zip only) is impossible to publish; retrying with re-run-failed-jobs
  rebuilds only the failed leg, matching the old pipeline's semantics.
- diff audit of the original file: resolve and publish jobs byte-identical
  except the one `needs` line; build-windows differs from the old build job
  only by the removed key/checksum/sign steps and the renamed artifact upload.
- Requirement-7 sweep: nothing outside `.github/workflows/nightly.yml`
  references the artifact name `nightly`. Asset names are contractual in
  `crates/core/src/self_update.rs` (`zip_name()` hardcodes
  `ferro-<v>-windows-x64.zip` today; the macOS name is the documented future
  contract), already correct in README.md (`ferro-<version>-macos-arm64.zip`
  documented as a shipping artifact). `release.yml` is untouched — extending
  the stable release pipeline to macOS is a separate decision. AGENTS.md's
  nightly description updated to the new graph; the signing paragraph now
  describes the fail-closed step as living in the signing job.

## Risks for the first live run

1. **Cold caches.** First build-macos run compiles everything from scratch
   (macos-ci's cache won't be shared: different workflow/job key). Both
   release-mode builds plus clippy+tests must fit in 90 min — macos-ci proves
   this shape fits today (it does the same work minus stamping). The sign
   job's first run is also cold (mitigated by its own cache afterwards).
2. **`macos-15` queue times.** macOS runners are the scarce resource; the
   nightly's wall time becomes max(windows, macos) + sign + publish. Nothing
   correctness-relevant, but the publish happens later than the old pipeline's.
3. **Stamped Cargo.lock divergence.** Stamping rewrites the workspace version,
   which rewrites the workspace-package entries in Cargo.lock on first cargo
   invocation; this is exactly what today's Windows job already does and is
   inert (version-only change, no dependency changes).
4. **Untestable-in-advance GitHub behaviors**: artifact download merging into
   one `dist/` (v4/v8 semantics — leaf-disjoint by design), macOS runner
   image drift (Xcode/metal availability is relied on exactly as macos-ci
   does), and the `foreach` expected-file guard in the sign job (PowerShell
   syntax verified by inspection; `${env:VERSION}` brace form used to avoid
   any variable-name ambiguity).
5. **The workflow was not test-run** — there is no way to execute GitHub
   Actions workflows locally from this worktree, and pushing to the mirror is
   outside this task's scope. The first scheduled or forced run on the mirror
   is the real validation; watch it with `gh run list --repo
   Squidys-Tools/ferro --workflow nightly.yml`.

## Branch

- branch: `nightly-macos` (created from local `macos-port` @ 83a7da2, its tip at the time)
- head: the tip of `nightly-macos` — single commit, no push, no PR.
- note: `macos-port` gained one unrelated commit (`e4b0053`, spike-archive cleanup) after the branch point; zero file overlap, merges cleanly.
