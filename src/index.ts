import "dotenv/config";
import { io, Socket } from "socket.io-client";
import * as net from "net";
import * as fs from "fs";
import * as path from "path";
import * as os from "os";
import { exec } from "child_process";
import { promisify } from "util";
import * as readline from "node:readline/promises";
import { fileURLToPath } from "url";
import * as sea from "node:sea";
import { scanSubnetForPrinters, findPrinterByMac } from "./scanner";
import { normalizeAddress, normalizeCode, pairingFilePath } from "./setup";
import { queryStatusOverTcp, type PrinterState } from "./status";

const execAsync = promisify(exec);
// Inside ReQuePrint.exe (Node SEA, scripts/build.mjs) there is no source folder or import.meta.url.
const PACKAGED = sea.isSea();
const __dirname = PACKAGED ? path.dirname(process.execPath) : path.dirname(fileURLToPath(import.meta.url));

// Parse CLI or Environment variables
const VPS_URL = process.argv.find((a) => a.startsWith("--url="))?.split("=")[1] || process.env.VPS_URL || "http://localhost:3000";
const BRANCH_ID = process.argv.find((a) => a.startsWith("--branch="))?.split("=")[1] || process.env.BRANCH_ID || "";
const RELAY_SECRET =
  process.argv.find((a) => a.startsWith("--secret="))?.split("=")[1] ||
  process.env.RELAY_SECRET ||
  process.env.JWT_SECRET ||
  "";

// Pairing (API-16): `pnpm relay --code=123456 --url=https://…` swaps the owner's code for a relay token, saved
// next to the relay so later starts need no arguments.
const PAIRING_FILE = pairingFilePath(PACKAGED, process.execPath, __dirname);
const PAIR_CODE = process.argv.find((a) => a.startsWith("--code="))?.split("=")[1];
type Pairing = { url: string; branchId: string; token: string };
function readPairing(): Pairing | null {
  try {
    return JSON.parse(fs.readFileSync(PAIRING_FILE, "utf8"));
  } catch {
    return null;
  }
}
class UnreachableError extends Error {}
async function pair(url: string, code: string): Promise<Pairing> {
  let res: Response;
  try {
    res = await fetch(`${url}/api/trpc/station.redeemPairingCode`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ json: { code } }),
    });
  } catch {
    throw new UnreachableError(`Couldn't reach ${url}. Check the address and this computer's internet.`);
  }
  const body: any = await res.json().catch(() => null);
  if (!body) throw new UnreachableError(`${url} doesn't look like a ReQue address (${res.status}).`);
  if (!res.ok) throw new Error(body?.error?.json?.message || `Pairing failed (${res.status})`);
  const { branchId, token } = body.result.data.json;
  const p = { url, branchId, token };
  fs.writeFileSync(PAIRING_FILE, JSON.stringify(p), { mode: 0o600 });
  return p;
}

// First run with nothing saved: ask in the console, re-asking until pairing works.
async function askAndPair(): Promise<Pairing> {
  const rl = readline.createInterface({ input: process.stdin, output: process.stdout });
  try {
    console.log("\n First-time setup. In ReQue open Kitchen printers → Pair a printer to get a code.\n");
    for (;;) {
      const url = normalizeAddress(await rl.question("Your ReQue address (e.g. https://app.example.com): "));
      if (!url) {
        console.log("  That doesn't look like a web address. Copy it from your browser's address bar.");
        continue;
      }
      for (;;) {
        const code = normalizeCode(await rl.question("Pairing code from Kitchen printers → Pair a printer: "));
        if (!code) {
          console.log("  The code is 6 digits.");
          continue;
        }
        try {
          return await pair(url, code);
        } catch (e: any) {
          console.log(`  ${e.message}`);
          if (e instanceof UnreachableError) break; // re-ask the address
        }
      }
    }
  } finally {
    rl.close();
  }
}

function printNotPaired() {
  console.error("=================================================================");
  console.error(" [REQUEUE LOCAL PRINT RELAY ERROR]");
  console.error(" Not paired. In ReQue open Kitchen printers → Pair a printer, then run");
  console.error("   pnpm relay --code=<6-digit code> --url=<your ReQue address>");
  console.error(" (older setups: --branch=<branchId> with RELAY_SECRET)");
  console.error(" Example: npx tsx relay/index.ts --branch=your-branch-uuid --url=http://localhost:3000");
  console.error("=================================================================");
}

console.log("=================================================================");
console.log(" [REQUEUE LOCAL PRINT RELAY AGENT]");
console.log(` Host Platform    : ${os.platform()} (${os.arch()})`);
console.log("=================================================================");

export interface RelayPrintJob {
  jobId: string;
  orderId: string;
  branchId: string;
  stationId: string;
  stationName: string;
  connectionType: "network_ip" | "network_hostname" | "usb_driver" | "bluetooth_serial";
  targetAddress: string;
  port: number;
  macAddress?: string | null;
  paperWidth: "80mm" | "58mm";
  tableLabel: string;
  orderNotes?: string | null;
  items: Array<{ name: string; quantity: number; notes?: string | null }>;
  rawText: string;
  escposBase64: string;
  createdAt: string;
}

// In-memory cache for dynamic IP healing (MAC -> last known working IP)
const macIpCache = new Map<string, string>();
const target = (job: RelayPrintJob) => (job.macAddress && macIpCache.get(job.macAddress)) || job.targetAddress;

// Serialized FIFO queue per printer target to prevent TCP port collisions
const printerQueues = new Map<string, Array<() => Promise<void>>>();
const isProcessingQueue = new Map<string, boolean>();

function enqueueJob(targetKey: string, task: () => Promise<void>) {
  if (!printerQueues.has(targetKey)) {
    printerQueues.set(targetKey, []);
  }
  printerQueues.get(targetKey)!.push(task);
  processQueue(targetKey);
}

async function processQueue(targetKey: string) {
  if (isProcessingQueue.get(targetKey)) return;
  const queue = printerQueues.get(targetKey);
  if (!queue || queue.length === 0) return;

  isProcessingQueue.set(targetKey, true);

  while (queue.length > 0) {
    const task = queue.shift();
    if (task) {
      try {
        await task();
      } catch (err) {
        console.error(`[Relay] Task error in queue ${targetKey}:`, err);
      }
      // Small 120ms inter-job buffer to allow thermal printer to finish cutting
      await new Promise((r) => setTimeout(r, 120));
    }
  }

  isProcessingQueue.set(targetKey, false);
}

/**
 * Dispatch raw ESC/POS bytes over raw TCP socket
 */
export function sendEscposOverTcp(host: string, port = 9100, buffer: Buffer, timeoutMs = 3500): Promise<void> {
  return new Promise((resolve, reject) => {
    const socket = new net.Socket();
    let isFinished = false;

    socket.setTimeout(timeoutMs);

    socket.connect(port, host, () => {
      socket.write(buffer, () => {
        // Wait briefly for buffer to flush to printer memory
        setTimeout(() => {
          if (!isFinished) {
            isFinished = true;
            socket.destroy();
            resolve();
          }
        }, 150);
      });
    });

    const onError = (err: any) => {
      if (!isFinished) {
        isFinished = true;
        socket.destroy();
        reject(err);
      }
    };

    socket.on("timeout", () => onError(new Error(`Connection to ${host}:${port} timed out after ${timeoutMs}ms`)));
    socket.on("error", onError);
  });
}

// The exe carries win-spooler.ps1 as a SEA asset; PowerShell needs it as a real file.
function spoolerScriptPath(): string {
  if (!PACKAGED) return path.join(__dirname, "win-spooler.ps1");
  const file = path.join(os.tmpdir(), "requeue-win-spooler.ps1");
  fs.writeFileSync(file, sea.getAsset("win-spooler.ps1", "utf8"));
  return file;
}

/**
 * Dispatch print payload to local OS printer (USB / Driver / COM)
 */
export async function sendToOsPrinter(target: string, buffer: Buffer, isSerial = false): Promise<void> {
  const tempFile = path.join(os.tmpdir(), `requeue-kot-${Date.now()}-${Math.random().toString(36).slice(2, 6)}.bin`);
  await fs.promises.writeFile(tempFile, buffer);

  try {
    if (isSerial) {
      // Windows serial COM port copy or Linux raw device write
      if (os.platform() === "win32") {
        await execAsync(`cmd /c copy /b "${tempFile}" ${target}`);
      } else {
        await execAsync(`cat "${tempFile}" > ${target}`);
      }
    } else {
      // Windows / Mac / Linux OS print command
      if (os.platform() === "win32") {
        // Send raw ESC/POS bytes directly to Windows print spooler via winspool.drv
        const scriptPath = spoolerScriptPath();
        if (fs.existsSync(scriptPath)) {
          await execAsync(`powershell -ExecutionPolicy Bypass -File "${scriptPath}" -PrinterName "${target}" -FilePath "${tempFile}"`);
        } else {
          // Fallback to copy /b to shared printer
          await execAsync(`cmd /c copy /b "${tempFile}" "\\\\localhost\\${target}"`);
        }
      } else if (os.platform() === "darwin") {
        await execAsync(`lp -d "${target}" -o raw "${tempFile}"`);
      } else {
        // Linux CUPS
        await execAsync(`lpr -P "${target}" -l "${tempFile}"`);
      }
    }
  } finally {
    try {
      await fs.promises.unlink(tempFile);
    } catch {}
  }
}

/**
 * Dispatch a single KOT print job with Option 4 Auto-Healing
 */
export async function dispatchRelayJob(job: RelayPrintJob): Promise<{ success: boolean; error?: string }> {
  const buffer = Buffer.from(job.escposBase64, "base64");
  let target = job.targetAddress;

  // Check if target was previously auto-healed to a new IP
  if (job.macAddress && macIpCache.has(job.macAddress)) {
    target = macIpCache.get(job.macAddress)!;
  }

  console.log(`[Relay] Printing KOT #${job.orderId.slice(0, 8)} -> Station '${job.stationName}' (${job.connectionType}: ${target})`);

  try {
    if (job.connectionType === "network_ip" || job.connectionType === "network_hostname") {
      try {
        await sendEscposOverTcp(target, job.port || 9100, buffer);
      } catch (tcpErr: any) {
        // Option 4 Auto-Heal: If connection timed out and MAC address is known, scan for shifted IP!
        if (job.macAddress) {
          console.warn(`[Relay] Connection failed to ${target}. Running auto-discovery to heal IP for MAC ${job.macAddress}...`);
          const newIp = await findPrinterByMac(job.macAddress, job.port || 9100);
          if (newIp && newIp !== target) {
            console.log(`[Relay] Auto-healed printer to new IP: ${newIp}! Retrying print...`);
            macIpCache.set(job.macAddress, newIp);
            await sendEscposOverTcp(newIp, job.port || 9100, buffer);
            return { success: true };
          }
        }
        throw tcpErr;
      }
    } else if (job.connectionType === "usb_driver") {
      await sendToOsPrinter(target, buffer, false);
    } else if (job.connectionType === "bluetooth_serial") {
      await sendToOsPrinter(target, buffer, true);
    }

    console.log(`[Relay] Successfully printed KOT #${job.orderId.slice(0, 8)} on '${job.stationName}'`);
    return { success: true };
  } catch (err: any) {
    const errMsg = err?.message || String(err);
    console.error(`[Relay] Print failed on Station '${job.stationName}':`, errMsg);
    return { success: false, error: errMsg };
  }
}

/**
 * Launch Local Print Relay Connection
 */
/** A printer the server asks us to watch (printer health). */
type WatchedPrinter = { stationId: string; connectionType: RelayPrintJob["connectionType"]; targetAddress: string; port: number | null };

const HEALTH_EVERY_MS = 60_000;

/** Network printers answer status requests; USB / Bluetooth go through the OS spooler, so only print results tell us. */
async function checkPrinters(printers: WatchedPrinter[]): Promise<Array<{ stationId: string; state: PrinterState }>> {
  const networked = printers.filter((p) => p.connectionType === "network_ip" || p.connectionType === "network_hostname");
  return Promise.all(
    networked.map(
      (p) =>
        new Promise<{ stationId: string; state: PrinterState }>((resolve) => {
          const port = p.port || 9100;
          // Same queue as print jobs, so a status check never collides with a ticket on the printer's port.
          enqueueJob(`${p.connectionType}:${p.targetAddress}:${port}`, async () => {
            resolve({ stationId: p.stationId, state: await queryStatusOverTcp(p.targetAddress, port) });
          });
        }),
    ),
  );
}

export function startPrintRelay(vpsUrl = VPS_URL, branchId = BRANCH_ID, relaySecret = RELAY_SECRET, token?: string): Socket {
  console.log(`[Relay] Connecting to ${vpsUrl} for branch ${branchId || "(unassigned - test mode)"}...`);
  const socket = io(vpsUrl, {
    // A paired relay sends its token; the server checks its branch (server/socket.ts).
    auth: token ? { relayBranchId: branchId, token } : { relayBranchId: branchId, relaySecret },
    reconnection: true,
    reconnectionDelay: 1000,
    reconnectionAttempts: Infinity,
  });

  socket.on("connect", () => {
    console.log(`[Relay] Connected to Cloud VPS (${socket.id}). Ready for print jobs.`);
    if (branchId) {
      socket.emit("join-relay", { branchId });
    }
  });

  let watched: WatchedPrinter[] = [];
  const reportHealth = async () => {
    if (!socket.connected || watched.length === 0) return;
    const statuses = await checkPrinters(watched);
    if (statuses.length) socket.emit("printer-status", { statuses });
  };
  socket.on("printer-health-request", (printers: WatchedPrinter[]) => {
    watched = Array.isArray(printers) ? printers : [];
    reportHealth();
  });
  const healthTimer = setInterval(reportHealth, HEALTH_EVERY_MS);
  healthTimer.unref?.();

  socket.on("connect_error", (err) => {
    console.warn(`[Relay] VPS Connection waiting... (${err.message})`);
  });

  socket.on("print-kot-job", (jobs: RelayPrintJob[]) => {
    console.log(`[Relay] Received ${jobs.length} incoming KOT print job(s) from VPS.`);

    for (const job of jobs) {
      const queueKey = `${job.connectionType}:${job.targetAddress}:${job.port}`;
      enqueueJob(queueKey, async () => {
        const result = await dispatchRelayJob(job);
        socket.emit("print-job-ack", {
          jobId: job.jobId,
          stationId: job.stationId,
          status: result.success ? "success" : "failed",
          error: result.error,
        });
        // A finished ticket also tells us the printer's health (the only signal for USB / Bluetooth printers).
        if (job.connectionType === "network_ip" || job.connectionType === "network_hostname") {
          const state = result.success ? await queryStatusOverTcp(target(job), job.port || 9100) : "offline";
          socket.emit("printer-status", { statuses: [{ stationId: job.stationId, state }] });
        } else {
          socket.emit("printer-status", { statuses: [{ stationId: job.stationId, state: result.success ? "ready" : "error" }] });
        }
      });
    }
  });

  socket.on("scan-printers-request", async (data: { branchId: string }) => {
    console.log(`[Relay] Received subnet printer scan request for branch ${data.branchId}...`);
    try {
      const printers = await scanSubnetForPrinters();
      console.log(`[Relay] Discovered ${printers.length} thermal printer(s) on local network.`);
      socket.emit("scan-printers-response", {
        branchId: data.branchId,
        printers,
      });
    } catch (err: any) {
      console.error("[Relay] Printer scan error:", err);
      socket.emit("scan-printers-response", {
        branchId: data.branchId,
        printers: [],
      });
    }
  });

  socket.on("disconnect", (reason) => {
    console.warn(`[Relay] Disconnected from Cloud VPS: ${reason}. Auto-reconnecting...`);
  });

  return socket;
}

// Auto-run if executed directly as main script
if (process.env.NODE_ENV !== "test") {
  if (PAIR_CODE) {
    pair(VPS_URL, PAIR_CODE)
      .then((p) => {
        console.log(`[Relay] Paired with branch ${p.branchId}. Next time just run: ${PACKAGED ? "ReQuePrint.exe" : "pnpm relay"}`);
        startPrintRelay(p.url, p.branchId, undefined, p.token);
      })
      .catch((e) => {
        console.error(`[Relay] ${e.message}`);
        process.exit(1);
      });
  } else if (BRANCH_ID) {
    startPrintRelay(VPS_URL, BRANCH_ID, RELAY_SECRET);
  } else {
    const saved = readPairing();
    if (saved) startPrintRelay(saved.url, saved.branchId, undefined, saved.token);
    else if (!process.stdin.isTTY) printNotPaired();
    else
      askAndPair().then(
        (p) => {
          console.log(`[Relay] Paired with branch ${p.branchId}. Saved to ${PAIRING_FILE}; next start reconnects by itself.`);
          startPrintRelay(p.url, p.branchId, undefined, p.token);
        },
        () => process.exit(1), // readline closed (Ctrl+C / closed window)
      );
  }
}
