#!/usr/bin/env node
// ──────────────────────────────────────────────────────────────────────────────
// Verify that a local Soroban WASM build matches verification/source-build.json.
//
//   node scripts/check-source-build.mjs [--wasm-dir <dir>] [--write]
//
// This proves *source-build reproducibility* for the pinned toolchain. It does
// NOT check the on-chain deployment: the live testnet contracts were built with
// a different SDK/CLI pair, so their hashes legitimately differ. Use
// scripts/verify-deployments.mjs for network state.
//
// --write re-records the manifest after an intentional contract change.
// ──────────────────────────────────────────────────────────────────────────────
import { createHash } from "crypto";
import { readFileSync, writeFileSync, existsSync, statSync } from "fs";
import path from "path";
import { fileURLToPath } from "url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(__dirname, "..");
const MANIFEST = path.join(ROOT, "verification", "source-build.json");
const args = process.argv.slice(2);
const write = args.includes("--write");
const dirIdx = args.indexOf("--wasm-dir");
const wasmDir = path.resolve(ROOT, dirIdx !== -1 ? args[dirIdx + 1] : "target/wasm32v1-none/release");

const manifest = JSON.parse(readFileSync(MANIFEST, "utf8"));
const sha256 = (buf) => createHash("sha256").update(buf).digest("hex");

let failed = 0;
for (const [name, entry] of Object.entries(manifest.contracts)) {
  const file = path.join(wasmDir, entry.wasm);
  if (!existsSync(file)) {
    console.error(`✗ ${name}: missing ${path.relative(ROOT, file)}`);
    failed++;
    continue;
  }
  const buf = readFileSync(file);
  const hash = sha256(buf);
  if (write) {
    entry.sha256 = hash;
    entry.bytes = buf.length;
    console.log(`✎ ${name}: ${hash} (${buf.length} B)`);
  } else if (hash !== entry.sha256 || buf.length !== entry.bytes) {
    console.error(
      `✗ ${name}: expected ${entry.sha256} (${entry.bytes} B), got ${hash} (${buf.length} B)`,
    );
    failed++;
  } else {
    console.log(`✓ ${name}: ${hash}`);
  }
}

if (write) {
  writeFileSync(MANIFEST, JSON.stringify(manifest, null, 2) + "\n");
  console.log(`\nManifest updated: ${path.relative(ROOT, MANIFEST)}`);
} else if (failed > 0) {
  console.error(`\n${failed} contract(s) do not match the recorded source build.`);
  process.exit(1);
} else {
  console.log(
    `\nAll ${Object.keys(manifest.contracts).length} contracts match the recorded source build. ` +
      "This does not imply parity with the live deployment (see deployments/manifest.json).",
  );
}
