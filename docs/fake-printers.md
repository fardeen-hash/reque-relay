# Testing with fake printers

`app/tools/fake-printer.cjs` pretends to be one or more ESC/POS network printers on this computer, so you can test ReQue Print end to end without real hardware. Each fake printer:

- listens on `127.0.0.1:<port>`, or on a LAN address you choose with `@host` (see below), like a real network printer on port 9100;
- answers the status check ReQue Print sends, so the station shows **Ready** (or a problem state you pick);
- prints every ticket it receives as plain text in its terminal.

It needs only Node.js (no packages to install).

## Start them

From the `app` folder:

```powershell
node tools/fake-printer.cjs 9100:Kitchen 9101:Bar
```

Each argument is `port:name:state`. The name is only for the terminal output; state is optional:

| State | The station shows |
|---|---|
| `ready` (default) | Ready |
| `paper-low` | Paper low |
| `paper-out` | Out of paper |
| `cover-open` | Cover open |
| `error` | Error |
| `silent` | Unknown (the printer never answers the status check) |

Example with a problem printer: `node tools/fake-printer.cjs 9100:Kitchen 9101:Bar:paper-low`.

You should see one line per printer:

```
[Kitchen] fake printer on 127.0.0.1:9100 (ready)
[Bar] fake printer on 127.0.0.1:9101 (ready)
```

Stop them with Ctrl+C. "port already in use" means another fake printer (or a real print service) already has that port: pick another port or stop the other one.

## Point stations at them

You need the local stack running first: MySQL (Laragon, **Start All**) and the requeue-mvp dev server (`pnpm dev`, on `http://localhost:3000`).

1. Run ReQue Print (`cargo run` in `app`) and sign in with `http://localhost:3000` as the ReQue address.
2. On Home, press **Printer** on a station (for example Kitchen).
3. Choose **Network**, type `127.0.0.1` as the IP address and the fake printer's port (`9100`), choose the paper width, and press **Save printer**.
4. Do the same for a second station with port `9101`.
5. Press **Test print** on each station. The ticket appears in the fake printer's terminal, and the station's chip shows the printer's state once the app next checks it (after a print, on reconnect, or when the web app asks).

To test real kitchen tickets, place an order in the web app for items that go to those stations; each ticket prints in the matching fake printer's terminal.

## What it does not cover

- **Find printers** will not list the fake printers: they listen on `127.0.0.1` only (so nothing on your network can reach them), and the search looks at other devices on the network. Type the address instead.
- The text view drops formatting (bold, sizes, alignment), images, QR codes and cuts. It shows what was printed, not how it looks on paper.
- USB/Windows and Bluetooth printers are not faked. Test those with real hardware.

## Make them show up in "Find it for me" (addresses like 192.168.1.200)

The scan looks at the PC's own network (`192.168.1.1` to `.254`), so a fake printer must answer on a LAN address. Add two extra addresses to your adapter once, in an **administrator** PowerShell (use your adapter's name from `Get-NetIPAddress`; here `Wi-Fi 2`), then bind one fake printer to each:

    New-NetIPAddress -InterfaceAlias "Wi-Fi 2" -IPAddress 192.168.1.200 -PrefixLength 24
    New-NetIPAddress -InterfaceAlias "Wi-Fi 2" -IPAddress 192.168.1.201 -PrefixLength 24

    node tools/fake-printer.cjs 9100:Kitchen@192.168.1.200 9100:Bar:paper-low@192.168.1.201

Remove the addresses when you are done:

    Remove-NetIPAddress -InterfaceAlias "Wi-Fi 2" -IPAddress 192.168.1.200 -Confirm:$false
    Remove-NetIPAddress -InterfaceAlias "Wi-Fi 2" -IPAddress 192.168.1.201 -Confirm:$false

Pick addresses your router will not hand to a real device (outside its DHCP range, or reserved). They show no MAC address in the scan because they belong to this PC.
