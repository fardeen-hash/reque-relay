# ReQue Print desktop app (Rust + Slint): plan

Status: planned 2026-12-09, UI/tray/updater/packaging built 2026-12-09 (see Status at the end). Replaces the console relay (`src/`, Node) with a small Windows tray app.

## What it does

Sign in with a ReQue account (owner or manager) → pick the branch → see that branch's stations → assign a printer to each station (find on the network, type an IP, or pick a USB/driver or Bluetooth printer) → test print. Then it sits in the tray and prints kitchen tickets.

## Decisions (asked and answered 2026-12-09)

| # | Decision | Chosen |
|---|---|---|
| 1 | Stack | Pure Rust, **Slint** UI (Rune rejected: pre-release). Target installer ~5–10 MB |
| 2 | Where stations get their printers | **Both**: desktop app leads (find + assign + test), web keeps today's editing. Same server API |
| 3 | Where ESC/POS is built | **Server**, as today (`shared/kot.ts` `buildEscposBuffer`). App only sends bytes |
| 4 | Bills / reprints / reports via relay | **Later phase** (Phase 4) |
| 5 | Who signs in | **Owner + Manager** (manager: own branch only) |
| 6 | Session | **Login swapped for a relay token**, login dropped. Changing printers asks to sign in again |
| 7 | IP changes | Reserve IPs on the router **plus** MAC healing that **saves the new IP to the server** |
| 8 | Two relays on one branch | **Newest wins**: the old one is disconnected and told why |
| 9 | Run mode | **Tray app, starts at Windows login**; closing the window keeps printing |
| 10 | Pairing code | **Sign-in only**: remove pairing codes once the Rust app ships |
| 11 | Node relay | **Removed 2026-12-09** (was never in production); history keeps it (commit 3d57833) |
| 12 | Code location | `reque-relay/app` (Cargo project) |
| 13 | Updates | **Self-update from GitHub Releases** (no load on reque.cloud) |
| 14 | Code signing | **Not needed** (we install it ourselves) |
| 15 | Installer | **Per-user setup exe** (NSIS) into `%LOCALAPPDATA%\Programs\ReQue Print`: no admin, silent self-update |
| 16 | Slint licence | Royalty-free desktop licence, **"Made with Slint" in About** |
| 17 | Local mode (web app installed on the shop's own PC/server) | **Supported now**: the app works with any ReQue address, cloud or local |

## How it fits (unchanged parts)

Server builds ticket bytes and sends `print-kot-job` to room `branch-relay:<branchId>`; relay replies `print-job-ack` and `printer-status`; server asks `printer-health-request` (on station changes + every minute) and `scan-printers-request` (web Find printers). The Rust app speaks exactly these events, so the web app needs no change for printing itself.

## Phase 0: server (requeue-mvp)

1. **Relay auth: checked 2026-12-09, no hole.** Any `auth.token` takes the logged-in-user path in `server/socket.ts` and keeps the role inside the token, so staff/admin logins never join `branch-relay:` and `join-relay` refuses non-`PrintRelay` sockets; guarded by tests in `server/socket.integration.test.ts`. The JWT check inside the `relayBranchId` branch is unreachable (it only runs without `auth.token`); delete it with the `RELAY_SECRET` path in Phase 2.
2. **`print_relays` table**: `id, branchId, deviceName, createdBy (user id), createdAt, lastSeenAt, revokedAt`. Relay JWT carries `relayId`; the socket checks it isn't revoked. Gives revocation (today's tokens never expire) and "newest wins".
3. **`station.issueRelayToken({ branchId, deviceName })`**: signed-in owner/manager (`canManage` + `assertBranchAccess`). Revokes the branch's earlier relays, returns `{ relayId, token }`.
4. **Newest wins on the socket**: when a relay connects, disconnect any other socket in `branch-relay:<branchId>` with a `relay-replaced` event first.
5. **Managers can configure printers**: `create`, `update`, `delete`, `setRoute`, `testPrint`, `scanLocalPrinters` move from `restaurantAdminProcedure` to a `canManage` check + `assertBranchAccess` (manager stays in own branch). Web Kitchen printers page follows automatically.
6. **`printer-moved { stationId, ip }`** socket event from the relay: server checks the station is in the relay's branch, updates `targetAddress`, re-sends `printer-health-request`, tells staff screens. Validate the IP (IPv4, private range).
7. Tests: relay auth rejects a staff JWT; manager can't touch another branch's stations; newest-wins disconnects the old socket; `printer-moved` refuses another branch's station.

## Phase 1: Rust app (`reque-relay/app`)

Crates (all mature): `slint` (UI), `tokio`, `rust_socketio` (async, Engine.IO v4) for the socket, `reqwest` for tRPC calls (note: server uses the **superjson** transformer, so bodies are `{"json": …}`), `tray-icon`, `auto-launch` (start at login), `windows` (spooler, ARP table, DPAPI), `serialport` (Bluetooth COM), `cargo-packager` (builds the NSIS setup exe) and `cargo-packager-updater` (signed self-update from a JSON feed; minisign-style keys).

**Screens**
1. Sign in: ReQue address (default reque.cloud; a local server like `http://192.168.1.10:3000` works the same, see Local mode), email/phone + password → `auth.login` → bearer token held in memory only.
2. Branch: owner picks from their branches; manager goes straight to their own. → `station.issueRelayToken` → token saved with Windows DPAPI (not plain JSON like `.relay-pairing.json`), login token discarded.
3. Home: connection state, last ticket, each station with its printer, status (Ready / Paper low / Out of paper / Cover open / Can't reach) and Test print.
4. Station → printer: Find printers (local scan, shows MAC), type IP (+ port), USB/driver printer list, Bluetooth COM port; paper width. Saving needs a fresh sign-in (decision 6) and calls `station.update` with IP **and MAC**.
5. Settings / About: ReQue address, start at login (on by default), check for updates, version, "Made with Slint", sign out (revokes this relay).

**Engine (ports of `src/`, test for test)**
- Socket client: same auth (`relayBranchId`, token) and events as `src/index.ts`; handle `relay-replaced` → show "Replaced by another computer" and stop reconnecting.
- Network print: raw bytes to `ip:port`, 3.5 s timeout (from `sendEscposOverTcp`).
- USB/driver: Windows spooler RAW job via `OpenPrinterW`/`StartDocPrinterW` (replaces `win-spooler.ps1`, no PowerShell).
- Bluetooth: COM port via `serialport`.
- Status: DLE EOT parse, port of `status.ts` + `status.test.ts`.
- Scanner: subnet probe on 9100 + ARP via `GetIpNetTable2`, port of `scanner.ts`.
- MAC healing (decision 7): at startup, on the 1-minute health check and on a failed print, if a station with a MAC doesn't answer, find the MAC's current IP, retry, send `printer-moved`.
- Tray + single instance; window close hides to tray.

**Self-update**: daily check of `latest.json`; download, verify the **signature with our public key built into the app**, then run the new setup silently and restart. Not optional even without code signing: an unverified updater lets anyone who controls that URL run code on every shop PC. If GitHub can't be reached (offline shop, local mode), it just tries again tomorrow; printing is unaffected.

**Releases (GitHub)**
- Feed: `https://github.com/<owner>/<repo>/releases/latest/download/latest.json`; installer `ReQuePrint-setup-<version>.exe` attached to the same release. The first install is also downloaded from the release page by us.
- **`reque-relay` is a public GitHub repo** (decided 2026-12-09): code and releases together; the app can't carry a GitHub token, so releases must be public. Consequence: nothing secret ever goes in this repo (no `.env`, server URLs of clients, keys); the updater private key lives only in Actions secrets.
- GitHub Actions on a `v*` tag, `windows-latest` runner: `cargo test` → `cargo packager --release` → sign the setup with the updater private key (Actions secret) → write `latest.json` → create the release. A release is just `git tag v1.2.0 && git push --tags`.

**Installer**: per-user NSIS setup (no admin prompt, installs to `%LOCALAPPDATA%\Programs\ReQue Print`, Start menu entry, uninstaller, start-at-login on). Self-update replaces it in place with no UAC. MSI would need admin on every update; add an MSI target later only if a client's IT demands one (same `cargo-packager` config).

**Local mode** (decision 17): the app only needs a ReQue address, so a web app installed on the shop's own machine works with no extra code:
- Address accepts `https://` anywhere, and `http://` only for `localhost` and private LAN IPs (10.x, 172.16–31.x, 192.168.x), so a password never goes over plain HTTP on the internet.
- Tokens come from whichever server signed in; switching between cloud and local means signing in again (different `JWT_SECRET`).
- Nothing else changes: same socket events, ESC/POS still built by that server, updates still from GitHub when online.
- Not now: finding the local server automatically on the LAN, and failing over between cloud and local.

## Phase 2: parity, then retire Node

- Parity checklist: network, USB/driver and Bluetooth printing; status; scans from the web; MAC healing; reconnect after network loss/sleep; Rust tests for everything `src/*.test.ts` covers.
- Node relay already deleted (2026-12-09). Still to do on the server: remove `createPairingCode`/`redeemPairingCode` and the `RELAY_SECRET` socket path; change the web Kitchen printers offline callout to "Open ReQue Print on the computer next to your printers and sign in".
- Manual test steps go into `requeue-mvp/docs/redesign/redesign-debts.md`.

## Phase 3: Android app as a relay (`RawBt-and-ESCPOS-coffee`)

Because pairing codes go away (decision 10), the Android app needs the same sign-in → branch → `issueRelayToken` flow. Then a foreground service with the Java socket.io client that sends `escposBase64` through the existing `TcpTransport`/`BluetoothTransport`. Newest wins keeps PC + phone from double printing. Network printers need reserved IPs (Android can't read the ARP table, so no MAC healing).

## Phase 4: bills and reprints through the relay

Server builds bill / reprint ESC/POS (new builder beside `buildEscposBuffer`), a "bill printer" setting per branch, and the billing screen sends to the relay instead of `iframe.print()` when it's online (falls back to the print dialog when not).

## Open questions (ask when we get there)

None open. New ones get asked as they come up.

## Status (2026-12-09)

Built in `reque-relay/app` (all compile; `cargo test` and `cargo clippy -D warnings` green):
- [x] Core, controller, relay, engine (B1/B2a).
- [x] Slint UI: sign in, branch, home (relay status, last ticket, stations with state chips, Test print), printer editor (find, IP/port, Windows printer, Bluetooth COM, 80/58 mm), settings/about (address, start at login, check for updates, "Made with Slint", sign out). Password dialog for changes (`controller.unlock`).
- [x] Tray (Open / Check for updates / Quit), close hides to tray, single instance (named mutex + show event), `--background`, start at login (HKCU Run via `auto-launch`, on after first set-up).
- [x] Updater: own small implementation (`app/src/updater.rs`, `minisign-verify` + the app's `reqwest`) reading a cargo-packager-style `latest.json`; public key compiled in; daily silent check plus manual. Used instead of `cargo-packager-updater` to avoid a second HTTP/TLS stack in a small exe.
- [x] Packaging config (`[package.metadata.packager]`, per-user NSIS) and GitHub workflows `ci.yml`, `release.yml`.
- [x] Unit tests: view-model mapping, editor validation, feed parsing, version compare, signature verify (real signed fixture), args.

Sizes (2026-12-09, local build): release exe 10.3 MB (software renderer, no webview); NSIS setup built by `cargo packager --release` 6.0 MB.

Not verified (needs a person or real infrastructure):
- [ ] Sign-in against a real server, choosing a branch, a real relay token.
- [ ] Printing on a real printer; Test print; printer editor Save against the server.
- [ ] Clicking through every screen by hand (keyboard/Tab order, window resize, layout at 100% and 150% scaling).
- [ ] Silent update from the installer on a second machine, and the app restarting afterwards.
- [ ] A real GitHub release run (secrets `UPDATER_PRIVATE_KEY`, `UPDATER_KEY_PASSWORD` must be added first).
- [ ] Tray menu, second-launch focusing, start-at-login after a Windows restart.
- Known gap: the NSIS default install folder is `%LOCALAPPDATA%\ReQue Print` (not `...\Programs\ReQue Print`); it shares the folder with the saved sign-in, which the uninstaller leaves alone.
