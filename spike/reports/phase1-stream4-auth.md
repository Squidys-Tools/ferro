# Phase 1 report — Stream 4: auth & secrets (macOS port)

Scope per `spike/reports/phase0-core-scan.md` §8 and the Wave-1 punch-list: real macOS secret storage,
browser opening for sign-in, auth.rs wiring verification. Date: 2026-12-16.
Machine: macOS 26.x arm64 VM, rustc 1.99.0 (`aarch64-apple-darwin`), cross-checked `x86_64-pc-windows-gnu`.

**Status: complete.** `accounts.dat` is AES-256-GCM encrypted at rest with a random 256-bit key held in the
user's login keychain; the keychain is driven through `/usr/bin/security` (not the direct SecItem API) for
empirical reasons detailed below — that investigation is the most important part of this report. The
compile-time dev backend (`dev_secrets_override`, `FERRO_DEV_SECRETS`, the XOR blob) is gone entirely.
Demo roots use a deterministic compile-time demo key scoped to `.ferro-demo` roots on the write side.
`cargo test -p ferro-core` green (383 passed), clippy clean, Windows parity green (check *and* full build).

---

## 1. The keychain-vs-adhoc investigation (the evidence that decided the design)

The scan (§8) says: "on unsigned/adhoc builds, Keychain access works fine unsigned (no entitlements needed
for generic-password items in the login keychain), though macOS may prompt on first access — acceptable."
The first half is true; **the "acceptable" half is wrong for this app**, and the details are subtle enough
that they are worth recording permanently. All experiments below were run on this VM (macOS 26.x arm64,
GUI console session logged in but no usable window server interaction — `screencapture` fails with
"could not create image from display", i.e. effectively headless).

### 1.1 What the direct SecItem API does for adhoc-signed binaries

Test harness: a small Rust binary calling `set/get/delete_generic_password` from the `security-framework`
crate (the same crate already in the tree via native-tls).

| experiment | result |
|---|---|
| binary writes an item, same binary reads it | **silent**, ~ms, no prompt |
| *rebuilt* binary (same source +1 token, same path, adhoc re-sign → **different cdhash**) reads the item | **blocks forever** — no error, no timeout; a `SecurityAgent` process appears (the consent dialog "X wants to access keychain item…") |
| the stuck SecurityAgent process, headless | cannot be dismissed (no way to click); `kill -9` does not reap it — it sits in uninterruptible kernel sleep. A new SecurityAgent spawns for each subsequent prompting operation |
| `/usr/bin/security` reading the SecItem-created item | also prompts (it is a different identity) — i.e. cross-identity access *always* consents, regardless of direction |

Why: keychain items created through the SecItem API get an access-control list bound to the creating app's
code-signing identity. A properly signed app's ACL is anchored to its *designated requirement* (certificate
identity), which survives rebuilds and updates. An adhoc-signed binary has no designated requirement, so the
binding effectively lands on the **cdhash — which changes with every single build**. Consequences, had this
design been adopted:

- every developer rebuild prompts (or hangs headless) on first account access;
- ferro-cli and ferro-ui are *different binaries* with different cdhashes — the CLI signing in and the UI
  reading the store would prompt *every time either is rebuilt*;
- even for end users, every update replaces the binaries → first launch after every update prompts;
- a user clicking "Deny" once strands the key permanently;
- there is **no supported API** to create an item whose ACL binds to nothing or to a path (`SecAccessCreate`
  custom ACLs are deprecated; the SecItem API has no "no ACL" path).

Verdict: direct SecItem is correct only for properly signed (Developer ID) builds. It is wrong for the
unsigned/adhoc distribution model of this port. If ferro is ever signed, swapping the key-fetch layer to
direct SecItem is a small, self-describing-format-safe change (see §3).

### 1.2 What `/usr/bin/security` does

| experiment | result |
|---|---|
| add (`-w <value>` in argv) / find / delete round trip | **silent**, ~20 ms per op, no prompt — repeatedly, across reboot |
| parallel adds, different services | all silent, all succeed |
| parallel adds, *same* service | exactly one wins; losers exit rc 45 with "already exists" on stderr — a clean first-writer-wins race with no wedging |
| `-U` upsert with argv | silent create *and* silent update (not used — see below) |
| interactive stdin form (`-w` without a value: "password data / retype password" prompts) | works sequentially, **deadlocks when several processes use it concurrently** — never use it |
| locked keychain (tested on a scratch keychain) | operations **block**, they do not error — hence the timeout wrapper |
| deleting an item created by a SecItem binary | silent (deletes do not consent) |

The security argument for the indirection: items created by `/usr/bin/security` are owned by *its* identity —
a stable Apple-signed system binary that never changes across ferro builds, updates, or binary pairs. Access
control is therefore uniform and prompt-free forever. The cost: the key passes through the tool's argv for
the single creation call (millisecond-scale exposure to `ps` racing the process); reads carry no secrets.
This is strictly better than the unsigned-build alternative (a key file at rest, exposed permanently to every
user process) and achieves DPAPI parity (see §4). `-U`/rotation is deliberately unused: the key is created
once, never updated — fewer write paths, no update semantics to get wrong, and a re-created key *is* a
rotation event whose failure mode (old blobs undecryptable) is the desired one.

### 1.3 The daemon-wedging incident (must-record operational fact)

During experimentation, `securityd` (root, `/usr/sbin/securityd -i`) deadlocked hard: `sample` showed its main
thread permanently stuck in `__psynch_mutexwait` while handling `encodeKey`, and **all keychain writes
(login keychain only; scratch-keychain writes still worked) blocked forever across the whole system** —
including unrelated processes (`security find-generic-password` for Claude Code's own credentials was among
the stuck). Killing securityd, secd and SecurityAgent did not recover it (each new write re-wedged the
respawned daemon); only a reboot restored writes.

What caused it is not fully determined. Sequence: parallel adds using the **interactive stdin password form**
deadlocked first; the wedging appeared in the same window. The prime suspect is the interactive
(`/dev/tty`-consent) path exercised concurrently, possibly in combination with the unanswered ACL-consent
SecurityAgent dialogs stuck in kernel sleep. On the rebuilt system, parallel **argv-mode** writes (same or
different services) were hammered repeatedly without incident, so parallel writes alone are not sufficient.

Defensive consequences baked into the implementation:

1. ferro *never* uses the interactive stdin form — argv only.
2. Every `security` invocation is a synchronous subprocess with a hard 10 s wall-clock timeout: even if the
   daemon wedges or the keychain locks, ferro surfaces an error ("the login keychain may be locked… or the
   system keychain service may be stuck") instead of hanging forever. This is the decisive robustness argument
   for the CLI indirection over direct FFI: **the keychain subsystem is fragile in practice, and a separate
   killable process is the only interface that can be time-bounded.** The direct SecItem API is synchronous
   in-process — a wedged daemon would hang the launcher itself with no recourse.
3. Key creation is additionally serialized across ferro processes with a flock file
   (`<root>/accounts-key.lock`).

## 2. What was built (`crates/core/src/sys/macos/secrets.rs`)

**Format** — blobs are self-describing, dispatch on prefix at open time:

- `ferro-mac-secret-v1\0` ‖ 12-byte random nonce ‖ AES-256-GCM ciphertext+tag — real roots. Key: random
  256-bit, stored hex-encoded as a generic-password item (service `dev.ferro.launcher accounts key`, account
  `accounts-key-v1` — deliberately *not* `accounts.dat` scoped: one keychain is per-user, and DPAPI is
  per-user too; one key serves every root the user owns, so roots stay movable/copyable *on the same
  machine*, matching Windows).
- `ferro-demo-secret-v1\0` ‖ ciphertext — demo roots: fixed key and nonce compiled into the binary.
- anything else → **foreign blob error**: "written in a format this Mac can't read (for example a data
  folder copied from Windows…); delete accounts.dat … and sign in again". The DPAPI test from the punch-list
  exists: `tampered_or_foreign_blobs_fail_clearly` covers unknown/garbage blobs (a DPAPI blob has no magic —
  unknown-prefix is the correct detection), truncation, and bit-flip tampering (GCM tag verification).

**Write path** (`protect(data, root)`): demo iff `<root>/.ferro-demo` exists — mirroring `Core`'s marker
check, a property of the root itself, so no config context is needed and policy stays consistent. Real roots
seal with the keychain key under a fresh random nonce each time.

**Read path** (`unprotect(data, root)`): prefix dispatch. Demo blobs open without any keychain access
(harmless in a real root — the write side is what's root-scoped; demo tokens are fake). Keyed blobs read the
keychain item; a missing item produces the exact recovery instruction (the *specific* path of the
`accounts.dat` to delete before signing in again — see §5 why that matters).

**Key creation race**: read → miss → flock `<root>/accounts-key.lock` → re-read → generate →
`add-generic-password` → on duplicate, re-read the winner's key. Exactly one key ever exists per user
keychain; mixed-key splits are impossible even across ferro processes sharing no root lock (the keychain's
own duplicate rejection is the backstop, verified empirically).

**Dependencies added**: `aes-gcm = "=0.11.1"` (pinned like sha2/ed25519; pure-Rust RustCrypto, AES-NI fast
path) as a macOS-only target dependency. No `security-framework`/`keyring` crates — the whole keychain
interface is the CLI driver. `hex` was already a dependency.

`sys/macos.rs` became `sys/macos/mod.rs` with `secrets.rs` as a submodule; the facade surface is unchanged
except `protect`/`unprotect` now take the data root (Windows ignores it — DPAPI is root-independent).

## 3. Demo roots: offline decryptability preserved

The punch-list constraint: demo accounts must stay decryptable offline (they're fake data) while real roots
never use the weak backend. Design: the demo key is a **compile-time constant**, so:

- `ferro demo` regeneration is deterministic (fixed nonce too — nonce reuse is safe for worthless data and
  required for determinism; documented in the code as deliberate, not a bug);
- any build (debug *or release*) on any machine decrypts any demo root — an improvement over the old dev
  backend, which silently **failed** to decrypt demo stores in release builds;
- real roots can never produce demo blobs because the write side checks the marker — and per AGENTS.md's own
  threat model (the offline-account gate), a user crafting `.ferro-demo` in a hand-made root is a policy
  bypass they can only apply to themselves, exposing only fake tokens.

Verified on disk: a generated demo root's `accounts.dat` starts with `ferro-demo-secret-v1\0`, and
`ferro demo … && ferro --root … account list` decrypts all four offline accounts through the new backend.

## 4. Security posture comparison (the honest version)

| threat | Windows DPAPI (baseline) | this design |
|---|---|---|
| `accounts.dat` stolen/copied to another machine or user | useless (user-keyed) | useless (keychain-keyed) |
| offline theft of the whole disk/home dir | DPAPI key protected by login password | keychain encrypted with login password — same |
| process running as the user | can `CryptUnprotectData` anything | can run `security find-generic-password` — same |
| malware-file-write tampering | integrity weak (DPAPI has no auth) | GCM tag: tamper detected, clear error |
| keychain item deleted | n/a | accounts unrecoverable — error names the file to delete, sign-in recreates everything |
| key file in the data root (rejected alternative) | — | permanent exposure to every user process — strictly worse |

So: parity with Windows on every axis, plus tamper detection. The one regression vs a hypothetical
perfectly-signed app is the per-app ACL isolation (any user process can ask `security` for the item) — but
that is exactly what Windows already accepts, and there is no way to have it unsigned.

## 5. UX failure-mode audit (done because the first implementation had a trap)

The stranded-key case is nastier than it first looks: `update_accounts` *loads* the store before saving, so
**every** account mutation — including the very sign-in the error tells you to perform — fails while
`accounts.dat` is undecryptable. The only recovery is deleting the file, so all permanent-failure errors now
say exactly that, with the concrete path. Verified end-to-end:

```
delete keychain item → account list: Error: these accounts can't be decrypted because the keychain item
  "dev.ferro.launcher accounts key" is missing or was deleted; the accounts can't be recovered.
  Delete "…/accounts.dat" and sign in again
rm accounts.dat → account offline Beta: added → account list: Beta ✓ (new key auto-created)
```

Note the write path's key auto-recreation is only exercised in this delete-and-recreate flow; it is correct
but effectively unreachable while a stranded blob exists, which is fine.

## 6. auth.rs wiring verification

No logic changes were needed — Wave 1's flock integration was already correct and the flow is
platform-neutral. Verified green on macOS with the real backend in the loop:

- `account_store_lock_excludes_a_second_writer` — flock serialization across acquisitions;
- `rotated_refresh_token_is_persisted_before_the_minecraft_chain` — refresh-token rotation persistence
  (through real keychain encryption now);
- `invalid_grant_marks_reauth_and_a_valid_token_can_still_launch` — re-auth marking;
- `pkce_loopback_success_redeems_code_with_verifier_and_closes_listener` and the other loopback browser-flow
  tests (cancellation, wrong-state recovery, garbage input) — the sign-in round trip against the loopback
  test server;
- new: `store_survives_a_process_restart` — writes a store, then reads it back in a **fresh subprocess** of
  the test binary (acceptance: store+reload across a process restart on this machine). Also verified at the
  product level: `ferro account offline` in one CLI invocation, `ferro account list` in a separate one.

**Browser opening**: `sys::open_url` (Wave 1, `/usr/bin/open`) verified end-to-end — valid URL opens without
error even in this headless session (LaunchServices accepts the request), garbage input yields the
"couldn't open the browser (`open` exited with …)" error path. The sign-in flow's opener injection point
(`Core::browser_opener` → `Arc::new(crate::sys::open_url)`) is already wired; the loopback listener flow is
unchanged and covered by the tests above.

## 7. Acceptance matrix

| acceptance item | command | result |
|---|---|---|
| core tests | `cargo test -p ferro-core` | **383 passed, 0 failed, 3 ignored** (up from 376: +7 secrets tests) |
| clippy | `cargo clippy --workspace` | **0 warnings** |
| Windows parity, typecheck+tests | `cargo check --workspace --target x86_64-pc-windows-gnu` | 0 errors, 0 warnings |
| Windows parity, full build | `cargo build --workspace --target x86_64-pc-windows-gnu` | 0 errors |
| DPAPI-foreign blob errors clearly | `tampered_or_foreign_blobs_fail_clearly` + product-level garbage-file test | clear "…copied from Windows…; delete accounts.dat and sign in again" |
| store+reload survives process restart | `store_survives_a_process_restart` (subprocess probe) + two separate CLI invocations | both pass |
| loopback sign-in round trip | `auth::` suite (24 tests) | all pass |
| demo offline decryptability | `ferro demo … && ferro --root … account list`; blob starts `ferro-demo-secret-v1\0` | 4/4 accounts decrypt |
| cold keychain parallel first-use | race test with item deleted, 6 threads | one key, no prompts, ~0.25 s |
| keychain daemon health after all tests | write/delete probe; zero SecurityAgent processes | healthy — the implementation never prompts |

One unresolved flake note: the *first* full-suite run after implementation had a single test failure whose
name was lost to output truncation; the suite was then run four more times (including once with the keychain
item deleted, forcing cold parallel first-use) — all 383-pass green. No evidence ties it to this stream, but
it is recorded honestly here; if it recurs, the keychain cold-start races are the first place to look.

## 8. Notes for later streams

- **UI stream**: sign-in errors now include recovery instructions in their text; nothing UI-specific needed.
  If the UI ever shows keychain errors, the "delete accounts.dat" instruction is already in the message.
- **Distribution/signing decision**: if ferro is ever Developer-ID-signed, direct SecItem becomes the better
  backend (no subprocesses, per-app ACL that survives updates). The blob format is backend-independent
  (`ferro-mac-secret-v1`), so this is a localized swap of `read/write_keychain_key` only. Documented in
  `secrets.rs`.
- **CI**: macOS CI runners are headless — this design is the only keychain answer that works there at all.
  The daemon-wedging incident (§1.3) is a reminder to keep all keychain access time-bounded.
- `accounts-key.lock` files will appear in data roots next to `accounts.lock` — expected, not debris.
