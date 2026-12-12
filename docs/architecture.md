# ReQue Print: how it works

ReQue Print is a Windows tray app that runs on a computer next to the shop's printers. It connects **out** to a ReQue server (cloud or the shop's own), receives finished kitchen tickets, and sends them to the printers. No ports are opened on the shop network. The server side is described in `requeue-mvp/docs/print-relay.md`.

```
Web app (staff/owner) ──tRPC / socket──► ReQue server ◄──socket.io (relay token)── ReQue Print ──► printers
                                         builds ESC/POS                              (this repo)     TCP 9100 / USB / Bluetooth
```

- The **server builds the ticket bytes** (ESC/POS, `shared/kot.ts` in requeue-mvp) and sends them in each job as base64. The app never lays out a ticket; it only sends bytes. A layout change ships with a server deploy, not an app update.
- The app is the only thing that can see the shop network, so it also finds printers, checks their status and heals changed IPs.

## Code map (`app/src`)

| Path | What it does |
|---|---|
| `core/address.rs` | Validates the ReQue address. `https://` anywhere; `http://` only for localhost and private LAN addresses. |
| `core/api.rs` | tRPC-over-HTTP client (superjson envelope `{"json": …}`): login, branches, issue relay token, station list/update/create/test print. |
| `core/store.rs` | Saves the relay config to `%LOCALAPPDATA%\ReQue Print\relay.json`; the token is encrypted with Windows DPAPI (per user). |
| `core/relay.rs` | socket.io client: connect, join, print jobs, acks, health checks, scans, replace/sign-out handling, reconnect with backoff. |
| `core/controller.rs` | What the UI calls: sign in, choose branch, resume, unlock, assign printer, find printers, test print, sign out. |
| `engine/` | Printing and checking: `net_print` (TCP), `winprint` (Windows spooler RAW, Bluetooth COM), `status` (ESC/POS status bytes), `scanner` (subnet scan, ARP), `dispatch` (print one job, per-printer queue, MAC heal). |
| `vm.rs`, `ui/app.slint`, `main.rs` | Screens, text/colour mapping, tray, single instance, start at login. |
| `updater.rs` | Signed self-update from GitHub Releases. |
| `platform.rs` | Windows helpers (autostart, instance mutex). |

## First run and sign-in

1. The user types the ReQue address and signs in (`auth.login`, owner or manager account; staff accounts cannot).
2. An owner picks a branch; a manager goes straight to their own. The app names this computer (default: its computer name).
3. The app calls `station.issueRelayToken({ branchId, deviceName })` and receives `{ relayId, token }`. The login is then **dropped**; only the relay token is saved (encrypted). This relay token can only act as the printer relay for that branch.
4. The app connects the socket and starts printing. On later starts it reconnects with the saved token; no sign-in.

Changing a printer or sending a test print needs a fresh sign-in (the app asks for the password and holds it in memory for 15 idle minutes), because the server rejects relay tokens on `station.list`, `station.update` and `station.testPrint`. Viewing needs no sign-in: the Home station list (name, address, state chip) comes from the latest `printer-health-request`, which lists every active station, so it is live after a restart. While someone is signed in, Home uses the list fetched from the server instead (it also knows inactive stations; those stay hidden). Only Printer (edit), Test print and refreshing from the server ask for the password. Until the first request arrives Home says it is waiting for the server.

**One relay per branch: the newest wins.** If another computer signs in for the same branch, this one receives `relay-replaced`, shows "Replaced by another computer" and stops reconnecting. Signing out (Settings) emits `relay-sign-out`, which revokes the relay on the server.

## Socket events

Connection: `auth: { relayBranchId, token }`, default path `/socket.io`.

| Direction | Event | Payload |
|---|---|---|
| app → server | `join-relay` | `{ branchId }` (sent on connect) |
| server → app | `print-kot-job` | array of jobs: `jobId, stationId, stationName, connectionType, targetAddress, port, macAddress, paperWidth, escposBase64, …` |
| app → server | `print-job-ack` | `{ jobId, status: 'success' \| 'failed', error? }` |
| app → server | `printer-status` | `{ statuses: [{ stationId, state }] }` after every job and every 60 s |
| server → app | `printer-health-request` | every active station: `stationId, name, paperWidth, isDefault, connectionType, targetAddress, port, macAddress`; the app health-checks them and shows them on Home; sent on connect, on station changes and every minute |
| server → app | `scan-printers-request` | `{ branchId }` (web "Find printers") |
| app → server | `scan-printers-response` | `{ branchId, printers: [{ ip, port, mac, responseTimeMs }] }` |
| app → server | `printer-moved` | `{ stationId, ip }` after a healed IP |
| server → app | `relay-replaced` | another computer took over |
| app → server | `relay-sign-out` | revoke this relay |

Printer states: `ready`, `paper_low`, `paper_out`, `cover_open`, `error`, `offline` (can't reach), `unknown` (answers but doesn't report status).

## Printers and changing IPs

- **Network (`network_ip`, `network_hostname`)**: raw bytes to `ip:port` (default 9100), 3.5 s timeout.
- **USB / Windows driver (`usb_driver`)**: RAW job through the Windows spooler to the named printer.
- **Bluetooth (`bluetooth_serial`)**: write to the COM port (9600 baud).
- Jobs for one printer run strictly in order (120 ms gap); different printers run in parallel.
- **Healing**: the best fix is a reserved IP on the router. As a backup, when a network printer with a saved MAC stops answering (at a health check or a failed print), the app scans the subnet and the ARP table for that MAC, retries at the new IP, remembers it, and sends `printer-moved` so the server updates the station. The server accepts only private IPv4 addresses (10/8, 172.16/12, 192.168/16) for stations in the relay's own branch.

## Updates

A daily background check (and Settings → Check for updates) reads `https://github.com/fardeen-hash/reque-relay/releases/latest/download/latest.json`, verifies the signature against the public key compiled into the app (`PUBLIC_KEY` in `updater.rs`), runs the new per-user setup silently and restarts. If GitHub can't be reached it just tries again later; printing is never affected. Release steps are in the README.

## Local mode

The app only needs a ReQue address, so a web app installed on the shop's own machine works the same (`http://192.168.1.10:3000`). Tokens belong to the server that issued them: switching between cloud and local means signing in again.

## Security notes

- Public repo: no secrets, keys, `.env` files or client addresses in it. The update-signing private key lives only outside the repo and in the GitHub Actions secrets `UPDATER_PRIVATE_KEY` / `UPDATER_KEY_PASSWORD`.
- A relay token can't act as a user, and a user login token can't act as a relay (the server only gives the relay room to `PrintRelay` tokens that are still on the server's list).
- The login token is kept in memory only and dropped after the relay token is issued.

## Not yet built

Printing bills, reprints and reports through the app (they still use the browser print dialog); the Android app as a relay; finding a local server automatically; an idle check before auto-updating; Windows code signing. See `desktop-app-plan.md`.
