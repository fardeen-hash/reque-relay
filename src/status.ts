// Printer health (ready / paper low / out of paper …) from the ESC/POS real-time status bytes.
import * as net from "net";

export type PrinterState = "ready" | "paper_low" | "paper_out" | "cover_open" | "error" | "offline" | "unknown";

/** Every real-time status byte has bits 1 and 4 set and bits 0 and 7 clear. */
const isStatusByte = (b: number) => (b & 0x93) === 0x12;

/**
 * Reads the replies to DLE EOT 1 (printer), 2 (offline cause) and 4 (paper roll sensor).
 * Anything that isn't three valid status bytes is "unknown" (the printer doesn't support them).
 */
export function parseStatus(bytes: number[]): PrinterState {
  if (bytes.length < 3 || !bytes.slice(0, 3).every(isStatusByte)) return "unknown";
  const [printer, offline, paper] = bytes;
  if (paper & 0x60 || offline & 0x20) return "paper_out";
  if (offline & 0x04) return "cover_open";
  if (offline & 0x40 || printer & 0x08) return "error";
  if (paper & 0x0c) return "paper_low";
  return "ready";
}

const STATUS_REQUEST = Buffer.from([0x10, 0x04, 0x01, 0x10, 0x04, 0x02, 0x10, 0x04, 0x04]);

/** Asks a network printer for its status. Not reachable → "offline"; reachable but silent → "unknown". */
export function queryStatusOverTcp(host: string, port = 9100, timeoutMs = 2500): Promise<PrinterState> {
  return new Promise((resolve) => {
    const socket = new net.Socket();
    const got: number[] = [];
    let connected = false;
    let done = false;
    const finish = (state: PrinterState) => {
      if (done) return;
      done = true;
      socket.destroy();
      resolve(state);
    };
    socket.setTimeout(timeoutMs);
    socket.connect(port, host, () => {
      connected = true;
      socket.write(STATUS_REQUEST);
    });
    socket.on("data", (d) => {
      got.push(...Array.from(d));
      if (got.length >= 3) finish(parseStatus(got));
    });
    socket.on("timeout", () => finish(connected ? parseStatus(got) : "offline"));
    socket.on("error", () => finish("offline"));
    socket.on("close", () => finish(connected ? parseStatus(got) : "offline"));
  });
}
