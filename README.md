# StellarPay Contracts

The on-chain core of StellarPay: a Soroban (Rust) lending protocol on Stellar
plus the Solidity `Bridge` used on the EVM source chains.

- Repository: `StellarPay-Contracts`
- License: Apache-2.0
- Network: Stellar Testnet (`Test SDF Network ; September 2015`)

> **Status: testnet, pre-audit.** No external audit has been performed. Do not
> deposit real assets. The EVM `Bridge` is not deployed, and the live Testnet
> WASM predates the current source (parity **0/6**). Known defects and the
> deployment record are in [`DEPLOYMENTS.md`](DEPLOYMENTS.md); see also the
> [verification status](https://github.com/Zulu089017/StellarPay-Documentation/blob/main/verification-status.md)
> and
> [`release-checklist.md`](https://github.com/Zulu089017/StellarPay-Documentation/blob/main/release-checklist.md).

## Contracts

| Contract             | Path                  | Purpose                                                                                   |
| -------------------- | --------------------- | ----------------------------------------------------------------------------------------- |
| `wrapped_asset`      | `lending/…`           | Wrapped token (wETH/wUSDC); mint is controller-gated                                      |
| `oracle`             | `oracle/soroban`      | Publisher allow-list, median-of-≥2 aggregation, heartbeat staleness                       |
| `collateral_vault`   | `collateral/soroban`  | Per-asset collateral positions                                                            |
| `lending_pool`       | `lending/soroban`     | Supply, borrow, repay, withdraw; kinked interest curve                                    |
| `liquidation`        | `liquidation/soroban` | Permissionless liquidation (close factor, bonus, fee)                                     |
| `lending_controller` | `lending/controller`  | Orchestrator + cross-chain `wrap`/`unwrap` entry points                                   |
| `governance`         | `governance/soroban`  | Timelocked admin/bridge updates — implemented, **not deployed**                           |
| `rewards`            | `rewards/soroban`     | Reward accounting — implemented, **not deployed**                                         |
| `Bridge`             | `lending/evm`         | Solidity: `lock`/`burn` on EVM, EIP-712 `release` — compiled and tested, **not deployed** |

`integration-tests/` holds cross-contract and property tests.

## Deployed addresses (preserved, do not change)

Current deployment: **2026-11-04 snapshot** (7 contracts, built with
soroban-sdk 27.0.6). The current tree pins **soroban-sdk 30.1.0**, so its build
hashes differ from what is live; parity is **not** claimed for the current
source until an authorized redeploy is independently verified. Full table, WASM
hashes and transaction hashes: [`DEPLOYMENTS.md`](DEPLOYMENTS.md) and
[`deployments/manifest.json`](deployments/manifest.json).

```
wrapped_asset (wETH)  CBEU47GCJ2IK3RBR2Y7Z5XVYXFIEFAKPWIO5B4IQEIZOICYM4BW6MJYC
wrapped_usdc         CA6IYLXTUJ57X2EAZYMYN6D4EM6TE62MA72NSBHVDFVWSVWQULPO2NSO
oracle               CBXHLNCRHAO6JPKEBKKKRCQUN6FQ4PAYB7FJH7BEMGANELPVBEAN34WU
collateral_vault     CC5Z2WNZD2VSAC6R2HGIHJIZY5LKSGT74SQ5SLBCHGPUS4N4G56USOXH
lending_pool         CCPTC2QKVXFA25CJRRQD7NZZ5WSA27EBWWJH4MFFKSM27SKNKB3H5JQL
liquidation          CDG34DGA3GSYVGDIEAUJVLTX2XOD2UDAEPFBH2FGG3VUEFEQVFQR5RX7
lending_controller   CDEVH2BOD4SMPNEORPO33A47PWN6A2IBAUETSF6U4XJ6FZ7IMMVMYZUI
```

Read-only check that these IDs still resolve on-chain:

```bash
npm ci
npm run verify                                   # deployments/manifest.json
npm run verify -- --wasm-dir target/wasm32v1-none/release --strict
```

## Prerequisites

| Tool        | Version                   | Why                                                                          |
| ----------- | ------------------------- | ---------------------------------------------------------------------------- |
| Rust        | 1.101.0 + `wasm32v1-none` | soroban-sdk 30.1.0 toolchain; see [`BUILD_ENV_NOTES.md`](BUILD_ENV_NOTES.md) |
| stellar-cli | 30.1.0 (x86_64 Linux)     | Required for `soroban-sdk 30` WASM builds (`stellar contract build`)         |
| Node.js     | >= 22 (CI pins 22)        | Hardhat 3 config, deploy and verify scripts                                  |
| Python 3    | any 3.9+                  | `scripts/validate-sep1.py` (optional)                                        |

## Build and test

```bash
# Soroban
node scripts/build-wasm.mjs   # pinned toolchain + path remapping for reproducible hashes
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked

# EVM
npm ci
npx hardhat compile
npx hardhat test

# Shortcuts (npm scripts)
npm run build          # soroban wasm + hardhat compile
npm test               # cargo test + hardhat test
npm run lint           # cargo fmt --check + clippy -D warnings
```

The Rust suite is the primary gate: **130 tests** passed on 2026-12-31 with
Rust 1.101.0 and soroban-sdk 30.1.0 across 9 test binaries. The Hardhat suite has
**22 passing** tests. Source-build hashes for all 8 WASM artifacts are recorded
in [`verification/source-build.json`](verification/source-build.json) and
checked by `node scripts/build-wasm.mjs && node scripts/check-source-build.mjs`
(path-remapped build; see [`BUILD_ENV_NOTES.md`](BUILD_ENV_NOTES.md)).

## Deploy

Do **not** redeploy to change nothing: addresses are referenced by the SDK, the
backend and the frontend. A redeploy creates new contract IDs and requires
updating all three repositories.

```bash
cp .env.example .env      # secrets are generated + funded on first run
bash scripts/deploy-testnet.sh
```

The script builds the WASMs, funds a fresh admin through friendbot, uploads,
creates (deterministic salts → resumable), initializes in dependency order,
verifies every instance has non-empty storage, and writes
`deployments/manifest.json` + `stellar.toml`. To also update a sibling checkout:

```bash
STELLAR_SDK_MANIFEST_PATH=../StellarPay-SDK/src/manifest.json \
FRONTEND_TOML_PATH=../StellarPay-Frontend/public/.well-known/stellar.toml \
  bash scripts/deploy-testnet.sh
```

A live lifecycle run (supply → borrow → interest → repay → withdraw → pause →
liquidate) lives in `scripts/e2e-testnet.mjs`; its output is written to
`verification/`.

## Layout

```
lending/        soroban pool + controller + evm Bridge.sol
collateral/     soroban vault
oracle/         soroban price feed adapter
liquidation/    soroban liquidation engine
treasury/       soroban + evm treasury
governance/     soroban governance (not deployed)
rewards/        soroban rewards (not deployed)
integration-tests/  cross-contract + property tests
scripts/        deploy, e2e, verify, SEP-1 validation
deployments/    manifest + deployment record
verification/   testnet lifecycle evidence
```

## CI and security

- CI runs `cargo fmt`, strict Clippy, `cargo test`, the reproducible WASM build
  and source-build hash check, then Hardhat compile/test and Slither on every
  push and pull request.
- A separate `cargo audit` job scans RustSec advisories. A local run on
  2026-12-15 exited 0 with 15 allowed warnings; two host-only advisories are
  ignored with rationale in `.cargo/audit.toml`.
- `npm audit --audit-level=high` is blocking for the EVM toolchain: 0
  high/critical as of 2026-12-31, with `axios ^1.23.0`, `ws ^8.23.4`, `lodash`,
  `serialize-javascript`, `tmp` and `zod` overridden. The EVM toolchain is on
  Hardhat 3 (`hardhat-toolbox-mocha-ethers`), so no high/critical findings
  remain; the 11 remaining low/moderate findings are dev-only (minimatch/glob,
  mocha and elliptic via OpenZeppelin upgrades-core).
- CodeQL analyzes Rust and TypeScript; Dependabot tracks Cargo, npm and GitHub
  Actions. Branch protection (`main`), secret scanning, push protection,
  Dependabot alerts and read-only default workflow permissions are enabled and
  verified. `CODEOWNERS` assigns review to `@ZuLu0890`; actions are pinned to
  commit SHAs.
- The unverified `spg.xyz` email/Twitter values were removed from
  `stellar.toml`; the SEP-1 validator rejects unowned email domains.
- Redeployment to fix the 0/6 WASM parity is tracked in
  [issue #14](https://github.com/Zulu089017/StellarPay-Contracts/issues/14)
  and needs maintainer signing keys. See the
  [2026-12-31 remediation record](https://github.com/Zulu089017/StellarPay-Documentation/blob/main/security-remediation-2026-12-31.md).
- Report vulnerabilities through [`SECURITY.md`](SECURITY.md), not public
  issues. Community participation follows [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md).

## Secrets

`.env` is gitignored; only `.env.example` is committed. The high-value secrets
are `STELLAR_ADMIN_SECRET` and the three attester secrets. The attester
**public** keys are published in `DEPLOYMENTS.md`; the secret keys are never
committed.

## License

Apache-2.0 — see [`LICENSE`](LICENSE).
