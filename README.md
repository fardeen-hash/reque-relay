# ReQue Print

Prints ReQue kitchen tickets on the printers next to a shop computer.

The program lives in `app/`:

- **`app/`: the Rust + Slint Windows app.** Tray app with sign-in, branch and printer set-up, test print, status, self-update. How it works: `docs/architecture.md`. Plan and status: `docs/desktop-app-plan.md`. Server side: `requeue-mvp/docs/print-relay.md`.

This is a **public** repository and the app updates itself from its GitHub Releases: never put secrets, `.env` files, keys or client server addresses in it.

## The desktop app

Windows 10/11, no admin rights needed. Install `ReQuePrint-setup-<version>.exe` from the latest GitHub release, open **ReQue Print**, sign in with the owner or manager account, pick the branch, then give each kitchen station its printer (find it on the network, type its IP, pick a Windows/USB printer, or a Bluetooth COM port) and press **Test print**. Closing the window hides it to the tray and printing continues; it starts with Windows.

### Build and run

Needs Rust (stable, MSVC) and the Windows SDK (Visual Studio Build Tools).

    cd app
    cargo run                      # debug build, window opens
    cargo run -- --background      # as Windows starts it: tray only when already set up
    cargo build --release          # small exe: target\release\reque-print.exe
    cargo test
    cargo clippy --all-targets -- -D warnings

No printer at hand? `node tools/fake-printer.cjs 9100:Kitchen 9101:Bar` (in `app`) starts two fake network printers that print tickets in the terminal; see `docs/fake-printers.md`. To look at the screens without a server, a debug build shows sample data with `$env:REQUE_PRINT_DEMO = "home"` (or `editor`, `settings`, `branch`, `signin`, `unlock`) and `$env:REQUE_PRINT_DEMO_THEME = "light"` or `"dark"`.

Where things are: `app/src/core` (sign-in, server calls, saved token, socket relay), `app/src/engine` (printing, status, scanner), `app/src/vm.rs` (what the screens say), `app/src/updater.rs`, `app/src/platform.rs`, `app/src/main.rs` (window + tray wiring), `app/ui/app.slint` (the screens).

### Local mode

The app only needs a ReQue address. Type the address of a ReQue server on the shop's own network (for example `http://192.168.1.10:3000`) instead of `reque.cloud`. Plain `http://` is accepted only for this computer and private network addresses; anything on the internet must be `https://`. Switching between cloud and local means signing in again.

### Release

1. Bump `version` in `app/Cargo.toml`, commit.
2. `git tag v1.2.0 && git push --tags`. The **Release** workflow tests, builds, makes the per-user NSIS setup with `cargo packager`, signs it, writes `latest.json` and publishes both on the GitHub release.
3. Running apps pick it up within a day (or **Settings > Check for updates**), verify the signature against the public key compiled into the app (`PUBLIC_KEY` in `app/src/updater.rs`), run the setup silently and restart.

One-time set-up: create the updater key pair with `cargo install cargo-packager --locked` then `cargo packager signer generate --path updater.key --password <password>` **outside this repo**. Put the `.pub` text into `PUBLIC_KEY`, and add two repository secrets: `UPDATER_PRIVATE_KEY` (the contents of `updater.key`) and `UPDATER_KEY_PASSWORD`. Losing the key means every installed app must be reinstalled by hand, so back it up somewhere private.

Local installer (no signing): `cd app; cargo packager --release` -> `app/target/packager/`.

---
