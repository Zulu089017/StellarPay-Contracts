# Deployment records

This directory holds the **deployed** Stellar testnet addresses and the evidence
of the last deployment run.

| File                                 | Contents                                                           |
| ------------------------------------ | ------------------------------------------------------------------ |
| `manifest.json`                      | Contract IDs + network settings used by the SDK and the apps       |
| `../verification/testnet-e2e-*.json` | Full lifecycle run: transaction hashes and state read-backs        |
| `../verification/testnet-e2e-*.md`   | Human-readable summary of the same run                             |
| `../DEPLOYMENTS.md`                  | Address table, WASM hashes, verification status (copied from docs) |

`manifest.json` is written by `scripts/deploy-testnet.mjs`. Do not hand-edit it.
To publish new addresses to the SDK repository:

```bash
STELLAR_SDK_MANIFEST_PATH=../StellarPay-SDK/src/manifest.json \
FRONTEND_TOML_PATH=../StellarPay-Frontend/public/.well-known/stellar.toml \
  bash scripts/deploy-testnet.sh
```

The current deployment is the **2026-11-04 snapshot** (7 contracts, soroban-sdk
27.0.6). The tree now pins 29.0.1, so local build hashes differ and parity is
**not** claimed for the current source; see `../DEPLOYMENTS.md` and
`../verification/source-build.json`. The 2026-08-09 set is superseded and
preserved for history in `DEPLOYMENTS.md`.

`governance` and `rewards` are implemented and tested but **not deployed**.
