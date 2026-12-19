# Phase 4 — first-party Microsoft sign-in ("the Modrinth trick")

Branch: `first-party-auth` (created from local `macos-port` at `83a7da2`). The implementation is one
commit, `4bf5cc759a7de0da3193b826c6654410fb969cec` ("auth: first-party Microsoft sign-in with device-key
proof of possession"); this report is a documentation commit directly on top of it. Nothing was pushed;
no PR was opened, per instructions.

## What was built

Microsoft account sign-in now works in stock ferro builds with **no Azure app registration**. When no
client id is configured (the stock case), sign-in uses the chain the official Minecraft Launcher itself
uses, keyed by Microsoft's own first-party client id `00000000402b5328` — not any third-party launcher's
id. When a client id *is* configured (`FERRO_MSA_CLIENT_ID` at build time, env var, or `msa_client_id` in
`config.toml`), the existing v2 browser+PKCE/device-code race is completely unchanged.

## The first-party chain

All in `crates/core/src/first_party.rs` (~1060 lines including tests):

1. A per-root P-256 device key + random UUID is generated once and persisted in `<root>/xbox-device.dat`,
   encrypted with `sys::protect` — exactly the same protection as `accounts.dat` (on macOS: AES-256-GCM,
   key in the login keychain). Corruption or cache-loss is treated as absent (a fresh key is made); the
   file is self-describing through the same blob versioning as accounts.
2. `POST device.xboxlive.com/device/authenticate` — signed, carries the device's public key as a JWK
   (x/y affine coordinates, braced uppercase UUID as the device id).
3. Browser: the user is sent to `login.live.com/oauth20_authorize.srf?client_id=00000000402b5328&…`
   with a random `state`. Because the first-party redirect target is Microsoft's fixed
   `oauth20_desktop.srf` page (not a loopback we control), the user copies the final browser page's
   address back into the launcher — this is the paste-back UX, see below.
4. `POST login.live.com/oauth20_token.srf` — legacy (v1) token endpoint, form-encoded
   `grant_type=authorization_code`, `redirect_uri=https://login.live.com/oauth20_desktop.srf`.
5. `POST sisu.xboxlive.com/authorize` — signed, again carries the device JWK, relies on the device token.
   The mock (and the real service) echoes the OAuth `state` into `MsaOAuthRedirect`, which ferro never
   needs because the paste carries the code — but the field is parsed.
6. `POST xsts.xboxlive.com/xsts/authorize` — signed, then the chain joins the existing shared tail
   (`auth::minecraft_session_from_xtoken`): Minecraft `/launcher/login` → entitlement check → Java
   profile. The XSTS user hash must match, as in the v2 chain.

### Signature scheme (proof-of-possession)

Every device/sisu/xsts request carries a `Signature` header proving possession of the device key:

```
buffer   = u32be(1) ‖ 0x00 ‖ u64be(windows_time) ‖ 0x00 ‖ "POST" ‖ 0x00 ‖ url_path ‖ 0x00 ‖ auth_header(empty) ‖ 0x00 ‖ exact_body ‖ 0x00
header   = base64_std( i32be(1) ‖ u64be(windows_time) ‖ sig )
sig      = ES256 (ECDSA P-256 SHA-256) over the SHA-256… — see below — 64 bytes r‖s
windows_time = (unix_seconds + 11644473600) * 10_000_000   (NT FILETIME)
```

The `p256` crate's `Signer` implementation hashes the buffer with SHA-256 internally, so `sign(body)` is
one call producing deterministic RFC-6979 signatures. `x-xbl-contract-version: 1` is sent on **every**
signed request *except* `sisu.xboxlive.com/authorize` — a deliberate oddity of the official client,
replicated faithfully. Server time is threaded from HTTP `Date` response headers so a skewed clock still
produces signatures the server accepts. The exact body bytes that are signed are the bytes sent
(serde_json's deterministic key order makes this trivially true — there is no re-serialization drift).

Key generation uses rejection sampling into the P-256 field range with `getrandom::fill` directly (no
`rand_core` dependency); persistence is PKCS#8 PEM inside the encrypted blob. `p256` is
`0.14.0` with `default-features=false, features=["ecdsa","pkcs8","pem","alloc"]` — released 2026-07-03,
old enough per the repo's pinning convention, and versions line up with the already-locked RustCrypto
crates.

### Refresh dispatch

Accounts record the `client_id` they were created with. Refresh keys off it:

- `00000000402b5328` → first-party refresh: `POST login.live.com/oauth20_token.srf`
  (`grant_type=refresh_token`) then `sisu/authorize` with a **null** SessionId (a fresh session each
  time), then the same xsts/tail. The device token is reused from cache while
  `not_after − 30 s > now`; otherwise re-authenticated.
- Anything else → the existing v2 chain, untouched.
- Legacy accounts (written before ids were recorded) can no longer dead-end: they are marked
  `needs_reauth` and sign-in is always available to upgrade them — previously, with nothing configured,
  they hit a hard "sign-in unavailable" bail. As a bonus, `client_id.or(ms.client_id)` dispatch means an
  account's own stored id can refresh it even on builds that configure none.

## The paste-back UX

`parse_login_paste` is deliberately lenient but state-checked:

- Accepts the full URL, a bare query string (`code=…&state=…`), or a bare code pasted without its
  address.
- State mismatch → a specific error telling the user the paste belongs to a different sign-in attempt.
- A redirect carrying `error=access_denied` (the user declined in the browser) ends the wait with a typed
  `SignInDeclined` error instead of hanging for the 10-minute timeout.
- The whole flow is cancelable (`cancel_login`) and bounded by a 10-minute timeout, same as the v2 flow.

Wire protocol additions (`api.rs`): `Command::LoginPaste { target, text }` and `Event::LoginUrl
{ request, url }`. The `login` command's prompt callback is now a `LoginPrompt` enum:
`Device(DeviceCode)` for the configured-id flow (unchanged rendering) or `Url { url }` for first-party.

**UI**: the sign-in dialog grows a first-party variant (taller, 400·s) — intro text, the URL in a mono
read-only bar with Copy/Open buttons, a paste field that is auto-focused when `login_url` arrives, inline
danger-colored paste errors (state mismatch / no code found), Confirm/Cancel. Paste errors are routed
before the generic error toast so they land in the dialog, not the corner. The dead "Unavailable" branch
in Settings → Accounts is gone: sign-in is always available now.

**CLI** (`ferro account login`): prints the URL and reads paste lines from stdin. Bad pastes print the
specific rejection reason and keep waiting; a valid paste prints `finishing sign-in...` then
`signed in as <name>`. One non-obvious fix: the command exits via `std::process::exit` with an explicit
stdout flush, because the blocking stdin reader thread can never finish (the pipe stays open) and tokio's
runtime shutdown waits on blocking tasks forever — the process would hang after a *successful* sign-in.

**Charset note**: the UI font atlas is Latin-1 only (chars 32–255). Em-dashes render as `?`, so all new
user-facing strings use ASCII punctuation. (Two pre-existing em-dash strings in `diagnostics.odin` were
left as-is — out of scope.)

## Test evidence

Automated, all passing on `aarch64-apple-darwin`:

- `cargo test -p ferro-core --lib`: **430 passed, 0 failed**, 5 ignored (32 s). Includes:
  - `first_party::tests::full_chain_signs_every_step_and_produces_a_first_party_account` — mock server
    verifies every `Signature` header independently (reconstructs the exact buffer server-side and checks
    ECDSA against the JWK in the device/auth body, decoupled from `sign_request` itself), asserts the
    contract-version oddity per endpoint, the braced uppercase device id, and the exact form/body bytes.
  - `signature_buffer_layout_is_exact`, `windows_time_is_filetime`, `iso8601_timestamps_parse`,
    `paste_parsing_is_lenient_but_state_checked` (full URL / bare query / bare code / junk / wrong state /
    declined), `a_cached_device_token_is_reused_until_not_after`,
    `refresh_uses_null_session_and_the_same_device_binding`, `invalid_grant_on_the_legacy_endpoint_is_typed`,
    XErr mapping, `signed_header_frames_version_timestamp_and_verifiable_es256` — 13 tests in the module.
  - Core-level: `first_party_login_paste_flow_signs_in_end_to_end`,
    `first_party_accounts_refresh_through_the_device_key_chain`,
    `first_party_invalid_grant_marks_reauth`,
    `legacy_accounts_without_a_client_id_need_reauth_when_nothing_is_configured`.
- `cargo test` for `ferro-ffi`, `ferro-cli`, `ferro-sign` on the macOS target: green.
- `cargo clippy -p ferro-core -p ferro-ffi -p ferro-cli -p ferro-sign`: clean on **both**
  `aarch64-apple-darwin` **and** `x86_64-pc-windows-gnu`.
- `odin check ui` and `odin check ui -target:windows_amd64`: both pass (the Windows check needs the usual
  dummy HLSL blobs since `ferro-shaderc` can't run here; removed after).
- One test-harness deadlock found and fixed during development, worth recording: the full-chain test
  awaited the paste state before ever polling the pinned sign-in future — a guaranteed deadlock on
  `#[tokio::test]`'s current-thread runtime. Fixed with `tokio::select!` racing the state receive against
  the sign-in future. Lesson: never await something that depends on a pinned-but-unpolled future.

End-to-end against a Python mock of every endpoint (`FERRO_AUTH_TEST_BASE` retargets
`AuthEndpoints::default()` at a loopback base; debug builds only):

- **CLI happy path**: URL printed → paste → `signed in as SmokePlayer`, process exits on its own.
- **CLI junk paste**: rejected with the specific reason, keeps waiting.
- **CLI declined paste** (`error=access_denied&state=<correct>`): exits with
  `error: Microsoft sign-in: the browser sign-in was declined or interrupted: access_denied (The user declined)`.
- **UI happy path** (control-socket driven, isolated `FERRO_HOME`): dialog renders correctly, wrong-state
  paste shows the inline red error, cancel shows `Microsoft sign-in cancelled`, correct paste → dialog
  closes, toast `Added account SmokePlayer`; `accounts.dat` and `xbox-device.dat` both on disk with the
  `ferro-mac-secret-v1\0` keyed-blob magic (encrypted, not plaintext).

## What still needs human validation

- **Real `login.live.com` end-to-end has never been run.** Every byte of validation above is against
  mocks that encode the documented/observed behavior of Microsoft's endpoints. The first real sign-in
  should be watched closely: possible failure points are the exact signature buffer layout (a wrong byte
  yields `401` from sisu/xsts), the contract-version oddity, the relying-party values, and server-time
  threading. The chain is structured so each step's error names the step.
- Real-hardware paste UX: the flow was driven through the control socket; an actual copy-from-browser,
  paste-into-dialog pass on hardware (and on Windows) is worth one manual run.
- **Pre-existing discovery, unrelated to this work**: `ferro-ui` ignores `--root` entirely — only
  `FERRO_HOME` is honored (`core_open` is passed nil). Early smoke testing accidentally wrote
  `accounts.dat`/`xbox-device.dat` into the real default root; they were removed (the root held no prior
  accounts). Worth a separate fix.
- Demo mode is unchanged: demo sign-in still uses `LoginPrompt::Device` with the `FERRO-DEMO` code, so
  the paste-back dialog variant is not exercised by `ferro demo` — first-party testing needs either a
  mock or real endpoints.
