# ReQue Print (desktop app)

Core (no UI): `src/core` (address, tRPC api, DPAPI store, socket relay, controller). Printing engine: `src/engine`.

## Checks

    cargo build && cargo test && cargo clippy --all-targets -- -D warnings

## Live socket check (ignored tests)

rust_socketio against a socket.io v4 server. Quick version, no database:

    node tools/mock-socket-server.cjs C:\path\to\requeue-mvp     # serves on :3999
    $env:REQUE_URL="http://127.0.0.1:3999"; $env:REQUE_BRANCH_ID="branch-1"; $env:REQUE_RELAY_TOKEN="test-relay-token"
    cargo test --lib live_ -- --ignored --nocapture

Against the real server: start requeue-mvp (`pnpm dev`), sign in as an owner in the web app, issue a relay token
(`station.issueRelayToken`), then set `REQUE_URL`, `REQUE_BRANCH_ID`, `REQUE_RELAY_TOKEN` and run
`cargo test --lib live_connects_to_real_server -- --ignored` and `live_refused_token_reports_signed_out`
(skip `live_mock_*`, it only works with the mock).
