import * as path from "path";

export const PAIRING_FILENAME = ".relay-pairing.json";

/** Inside ReQuePrint.exe the pairing file sits next to the exe; under tsx, next to the relay source. */
export function pairingFilePath(packaged: boolean, execPath: string, sourceDir: string): string {
  return path.join(packaged ? path.dirname(execPath) : sourceDir, PAIRING_FILENAME);
}

/** Turns what an owner types ("app.example.com/", "https://x.com/#/admin") into an origin, or null. */
export function normalizeAddress(input: string): string | null {
  let s = input.trim();
  if (!s) return null;
  if (!/^https?:\/\//i.test(s)) s = `https://${s}`;
  try {
    const u = new URL(s);
    return u.hostname.includes(".") || u.hostname === "localhost" ? u.origin : null;
  } catch {
    return null;
  }
}

/** Pairing codes are 6 digits; spaces/dashes people type are dropped. */
export function normalizeCode(input: string): string | null {
  const s = input.replace(/[\s-]/g, "");
  return /^\d{6}$/.test(s) ? s : null;
}
