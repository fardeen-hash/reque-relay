// Fake ESC/POS network printers for local testing: each one listens on a TCP port like a real printer on 9100,
// answers the status query ReQue Print sends (DLE EOT 1/2/4), and prints every ticket it receives as plain text.
// Usage: node tools/fake-printer.cjs [port[:name[:state]][@host] ...]     default: 9100:Kitchen
//   state: ready (default), paper-low, paper-out, cover-open, error, silent (never answers -> "Unknown")
// Example: node tools/fake-printer.cjs 9100:Kitchen 9101:Bar:paper-low
// Listens on 127.0.0.1 unless you add @host (e.g. 9100:Kitchen@192.168.1.200 after adding that address to your adapter, so
// "Find it for me" can see it). Only bind a LAN address while testing. See docs/fake-printers.md.
const net = require("net");

const OK = 0x12; // a status byte with nothing wrong (bits 1 and 4 set)
// Replies to DLE EOT 1 (printer), 2 (offline cause), 4 (paper sensor); mirrors app/src/engine/status.rs.
const STATES = {
  "ready": { 1: OK, 2: OK, 4: OK },
  "paper-low": { 1: OK, 2: OK, 4: OK | 0x0c },
  "paper-out": { 1: OK, 2: OK | 0x20, 4: OK | 0x60 },
  "cover-open": { 1: OK | 0x08, 2: OK | 0x04, 4: OK },
  "error": { 1: OK, 2: OK | 0x40, 4: OK },
  "silent": null,
};

// Turns ESC/POS bytes into readable text: keeps printable characters and line breaks, skips commands and images.
function ticketText(buf) {
  let out = "";
  for (let i = 0; i < buf.length; ) {
    const b = buf[i];
    if (b === 0x1b) { // ESC
      const c = String.fromCharCode(buf[i + 1]);
      i += c === "@" ? 2 : "!EaMdtJ-G{3".includes(c) ? 3 : 2;
    } else if (b === 0x1d) { // GS
      const c = String.fromCharCode(buf[i + 1]);
      if (c === "V") i += buf[i + 2] >= 65 ? 4 : 3; // cut
      else if (c === "v") i += 8 + (buf[i + 4] + buf[i + 5] * 256) * (buf[i + 6] + buf[i + 7] * 256); // raster image
      else if (c === "(") i += 5 + buf[i + 3] + buf[i + 4] * 256; // QR code and other GS ( functions
      else if (c === "k") { i += 3; while (i < buf.length && buf[i] !== 0) i++; i++; } // barcode (NUL-ended form)
      else i += 3;
    } else if (b === 0x10 && buf[i + 1] === 0x04) i += 3; // DLE EOT n
    else {
      if (b === 0x0a) out += "\n";
      else if (b >= 0x20 && b !== 0x7f) out += String.fromCharCode(b);
      i++;
    }
  }
  return out.replace(/\n{3,}/g, "\n\n").trimEnd();
}

function start(port, name, state, host) {
  const reply = STATES[state];
  const srv = net.createServer((sock) => {
    const chunks = [];
    sock.on("data", (d) => {
      chunks.push(d);
      if (!reply) return;
      for (let i = 0; i + 2 < d.length; i++) {
        if (d[i] === 0x10 && d[i + 1] === 0x04 && reply[d[i + 2]] !== undefined) sock.write(Buffer.from([reply[d[i + 2]]]));
      }
    });
    sock.on("error", () => {});
    sock.on("close", () => {
      const text = ticketText(Buffer.concat(chunks));
      const time = new Date().toLocaleTimeString();
      if (!text) return console.log(`[${name} :${port}] ${time} status check -> ${state}`);
      console.log(`\n[${name} :${port}] ${time} ticket received`);
      console.log("-".repeat(42) + "\n" + text + "\n" + "-".repeat(42) + "\n");
    });
  });
  srv.on("error", (e) => {
    console.error(`[${name}] can't listen on ${host}:${port}: ${e.code === "EADDRINUSE" ? "port already in use" : e.message}`);
    process.exitCode = 1;
  });
  srv.listen(port, host, () => console.log(`[${name}] fake printer on ${host}:${port} (${state})`));
}

const specs = process.argv.slice(2);
for (const spec of specs.length ? specs : ["9100:Kitchen"]) {
  const [main, host = "127.0.0.1"] = spec.split("@");
  const [p, name = `Printer ${p}`, state = "ready"] = main.split(":");
  const port = Number(p);
  if (!Number.isInteger(port) || port < 1 || port > 65535) throw new Error(`bad port in "${spec}"`);
  if (!(state in STATES)) throw new Error(`unknown state "${state}" in "${spec}"; use ${Object.keys(STATES).join(", ")}`);
  start(port, name, state, host);
}
