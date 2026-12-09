import * as os from "os";
import * as net from "net";
import { exec } from "child_process";
import { promisify } from "util";

const execAsync = promisify(exec);

export interface DiscoveredPrinter {
  ip: string;
  port: number;
  mac?: string | null;
  hostname?: string | null;
  responseTimeMs: number;
}

/**
 * Get active IPv4 local network subnets (excluding internal loopback)
 */
export function getLocalSubnets(): string[] {
  const interfaces = os.networkInterfaces();
  const subnets: string[] = [];

  for (const name of Object.keys(interfaces)) {
    const list = interfaces[name];
    if (!list) continue;
    for (const iface of list) {
      if (iface.family === "IPv4" && !iface.internal) {
        // e.g. 192.168.1.45 -> 192.168.1
        const parts = iface.address.split(".");
        if (parts.length === 4) {
          subnets.push(`${parts[0]}.${parts[1]}.${parts[2]}`);
        }
      }
    }
  }

  // Fallback to standard 192.168.1 if none detected
  return subnets.length > 0 ? Array.from(new Set(subnets)) : ["192.168.1"];
}

/**
 * Read local ARP cache to map IP -> MAC address
 */
export async function getArpTable(): Promise<Map<string, string>> {
  const map = new Map<string, string>();
  try {
    const { stdout } = await execAsync("arp -a");
    // Matches IP and MAC: 192.168.1.200    00-11-22-33-44-55 or 00:11:22:33:44:55
    const regex = /(\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3})\s+([0-9a-fA-F[:-]{17})/g;
    let match;
    while ((match = regex.exec(stdout)) !== null) {
      const ip = match[1];
      const mac = match[2].replace(/-/g, ":").toLowerCase();
      map.set(ip, mac);
    }
  } catch (err) {
    // ARP command may fail in constrained environments, safe to ignore
  }
  return map;
}

/**
 * Probe a single IP and port with a short timeout
 */
export function probePort(ip: string, port = 9100, timeoutMs = 350): Promise<{ open: boolean; responseTimeMs: number }> {
  return new Promise((resolve) => {
    const start = Date.now();
    const socket = new net.Socket();
    let isResolved = false;

    socket.setTimeout(timeoutMs);

    socket.on("connect", () => {
      if (!isResolved) {
        isResolved = true;
        const responseTimeMs = Date.now() - start;
        socket.destroy();
        resolve({ open: true, responseTimeMs });
      }
    });

    const onError = () => {
      if (!isResolved) {
        isResolved = true;
        socket.destroy();
        resolve({ open: false, responseTimeMs: Date.now() - start });
      }
    };

    socket.on("timeout", onError);
    socket.on("error", onError);

    try {
      socket.connect(port, ip);
    } catch {
      onError();
    }
  });
}

/**
 * Scan a /24 subnet for thermal printers on port 9100.
 * Concurrently checks 254 hosts in batches of 40 to complete in ~1.5s.
 */
export async function scanSubnetForPrinters(subnetPrefix?: string, port = 9100): Promise<DiscoveredPrinter[]> {
  const subnets = subnetPrefix ? [subnetPrefix] : getLocalSubnets();
  const discovered: DiscoveredPrinter[] = [];
  const arpTable = await getArpTable();

  for (const subnet of subnets) {
    const ips: string[] = [];
    for (let i = 1; i <= 254; i++) {
      ips.push(`${subnet}.${i}`);
    }

    const batchSize = 40;
    for (let i = 0; i < ips.length; i += batchSize) {
      const batch = ips.slice(i, i + batchSize);
      const results = await Promise.all(
        batch.map(async (ip) => {
          const res = await probePort(ip, port);
          if (res.open) {
            return {
              ip,
              port,
              mac: arpTable.get(ip) || null,
              responseTimeMs: res.responseTimeMs,
            };
          }
          return null;
        })
      );

      for (const r of results) {
        if (r) discovered.push(r);
      }
    }
  }

  return discovered;
}

/**
 * Find new IP address for a printer by its MAC address across local subnets.
 * Used for Option 4 Auto-Heal if the router reassigns DHCP IP.
 */
export async function findPrinterByMac(macAddress: string, port = 9100): Promise<string | null> {
  const targetMac = macAddress.replace(/-/g, ":").toLowerCase();
  const printers = await scanSubnetForPrinters(undefined, port);

  for (const p of printers) {
    if (p.mac && p.mac.toLowerCase() === targetMac) {
      return p.ip;
    }
  }

  // Also check fresh ARP table directly
  const arp = await getArpTable();
  for (const [ip, mac] of Array.from(arp.entries())) {
    if (mac === targetMac) {
      const check = await probePort(ip, port);
      if (check.open) return ip;
    }
  }

  return null;
}
