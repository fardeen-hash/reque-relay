// Builds dist/ReQuePrint.exe: src/index.ts bundled by esbuild, wrapped as a Node Single Executable
// Application (SEA) with postject. Run on Windows (`pnpm build`); the exe is a copy of this node.exe.
import { build } from "esbuild";
import { execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";

if (process.platform !== "win32") throw new Error("Build ReQuePrint.exe on Windows (it copies this node.exe).");
const [major] = process.versions.node.split(".").map(Number);
if (major < 20) throw new Error(`Node ${process.versions.node} has no SEA support; use Node 20+.`);

const out = path.resolve("dist");
const bundle = path.join(out, "relay.cjs");
const blob = path.join(out, "relay.blob");
const config = path.join(out, "sea-config.json");
const exe = path.join(out, "ReQuePrint.exe");
mkdirSync(out, { recursive: true });

await build({
  entryPoints: ["src/index.ts"],
  bundle: true,
  platform: "node",
  format: "cjs",
  target: `node${major}`,
  outfile: bundle,
  // ws tries these optional native addons in a try/catch; the SEA can't load them anyway.
  external: ["bufferutil", "utf-8-validate"],
  logOverride: { "empty-import-meta": "silent" }, // only read when not packaged (src/index.ts)
});

writeFileSync(
  config,
  JSON.stringify({
    main: bundle,
    output: blob,
    disableExperimentalSEAWarning: true,
    assets: { "win-spooler.ps1": path.resolve("src/win-spooler.ps1") },
  }),
);
execFileSync(process.execPath, ["--experimental-sea-config", config], { stdio: "inherit" });

rmSync(exe, { force: true });
copyFileSync(process.execPath, exe);
const postject = createRequire(import.meta.url).resolve("postject/dist/cli.js");
execFileSync(
  process.execPath,
  [postject, exe, "NODE_SEA_BLOB", blob, "--sentinel-fuse", "NODE_SEA_FUSE_fce680ab2cc467b6e072b8b5df1996b2"],
  { stdio: "inherit" },
);
for (const f of [bundle, blob, config]) rmSync(f);
console.log(`Built ${exe}`);
