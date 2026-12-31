#!/usr/bin/env node
// ──────────────────────────────────────────────────────────────────────────────
// Build the Soroban workspace WASMs reproducibly.
//
//   node scripts/build-wasm.mjs
//
// soroban-sdk panic locations embed the absolute path of the crate registry
// (e.g. /home/<user>/.cargo/registry/src/.../soroban-sdk-29.0.1/src/env.rs) in
// the WASM binary. Without remapping, hashes differ between machines/CI even
// with the same sources and toolchain. Remapping those prefixes to stable
// virtual paths makes the output byte-identical everywhere.
//
// Always use this script (instead of a bare `cargo build`) before running
// scripts/check-source-build.mjs, including when regenerating hashes with
// `--write`.
// ──────────────────────────────────────────────────────────────────────────────
import { spawnSync } from "child_process";
import os from "os";
import path from "path";
import { fileURLToPath } from "url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const cargoHome = path.resolve(process.env.CARGO_HOME || path.join(os.homedir(), ".cargo"));
const remaps = [
  `--remap-path-prefix=${path.join(cargoHome, "registry", "src")}=/cargo/registry/src`,
  `--remap-path-prefix=${ROOT}=/workspace`,
];
const existing = (process.env.RUSTFLAGS || "").trim();
const rustflags = [existing, ...remaps].filter(Boolean).join(" ");

const result = spawnSync(
  "cargo",
  [
    "build",
    "--workspace",
    "--locked",
    "--target",
    "wasm32v1-none",
    "--release",
    ...process.argv.slice(2),
  ],
  {
    cwd: ROOT,
    stdio: "inherit",
    env: {
      ...process.env,
      RUSTFLAGS: rustflags,
      SOROBAN_SDK_BUILD_SYSTEM_SUPPORTS_SPEC_SHAKING_V2: "1",
    },
  },
);

if (result.error) {
  console.error(result.error.message);
  process.exit(1);
}
process.exit(result.status ?? 1);
