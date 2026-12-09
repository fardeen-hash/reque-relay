# ReQue Print

The relay that runs on a computer next to a restaurant's printers. It connects to the ReQue server over a socket and prints kitchen tickets to network (ESC/POS over TCP), USB and Windows-driver printers.

Moved out of `requeue-mvp/relay` on 2026-12-03. The server side (pairing codes, `/relay` socket) still lives in `requeue-mvp` (`server/relay-pairing.ts`, `server/socket.ts`).

## Run

```
pnpm install
pnpm relay --code=<6-digit code> --url=<your ReQue address>   # first run: pair (code from Kitchen printers → Pair a printer)
pnpm relay                                                    # after that: reconnects with the saved pairing
```

The pairing is saved to `.relay-pairing.json` (next to `src/` under tsx, next to the exe when packaged).

## Build the Windows app

```
pnpm build
```

Makes `dist/ReQuePrint.exe`: `src/index.ts` bundled by esbuild into a Node single executable (Windows, Node 20+). It is unsigned, so SmartScreen warns on first run. We hand it to clients ourselves; the ReQue server no longer offers it for download.
