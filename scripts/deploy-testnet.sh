#!/usr/bin/env bash
# ──────────────────────────────────────────────────────────────────────────────
# Deploy all StellarPay Soroban contracts to Stellar testnet.
#
# Thin wrapper around deploy-testnet.mjs (stellar-sdk v16, no stellar CLI
# required). Builds the WASMs for wasm32v1-none first, then runs the JS
# deployer which handles friendbot funding, upload, create, initialize,
# on-chain verification and writes deployments/manifest.json + stellar.toml.
# Set FRONTEND_TOML_PATH to also refresh the SEP-1 copy the frontend serves.
#
#   bash scripts/deploy-testnet.sh
#
# Requires:
#   • Rust toolchain with the wasm32v1-none target installed
#   • stellar-cli v30.1.0 on PATH (soroban-sdk 30 requires CLI v30+)
#     (see BUILD_ENV_NOTES.md)
#   • `npm ci` in this repository (@stellar/stellar-sdk v17)
#   • Secrets in .env (gitignored; auto-generated if absent)
# ──────────────────────────────────────────────────────────────────────────────
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

echo "▶ Building WASMs (wasm32v1-none, release)..."
node "${REPO_ROOT}/scripts/build-wasm.mjs"

echo "▶ Deploying to testnet via stellar-sdk v16..."
node "${REPO_ROOT}/scripts/deploy-testnet.mjs"

echo "✔ Done. Artifacts written:"
echo "  • ${STELLAR_SDK_MANIFEST_PATH:-${REPO_ROOT}/deployments/manifest.json}"
echo "  • ${STELLAR_TOML_PATH:-${REPO_ROOT}/stellar.toml}"
if [[ -n "${FRONTEND_TOML_PATH:-}" ]]; then
  echo "  • ${FRONTEND_TOML_PATH} (SEP-1 hosted copy)"
fi
