# Contributing to StellarPay Contracts

## Setup

```bash
git clone https://github.com/Zulu089017/StellarPay-Contracts.git
cd StellarPay-Contracts
rustup toolchain install 1.91.0 --target wasm32v1-none
npm ci
```

## Before you open a pull request

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
npx hardhat compile && npx hardhat test
```

Every check must pass. Do not remove a test or weaken an assertion.

## Contract rules

- Every state transition keeps the invariants in the documentation repository
  (`docs/invariants.md`). Add a test for each invariant you touch.
- Do not change a deployed contract's semantics without a new deployment plan:
  the SDK, backend and frontend pin the current addresses.
- No secrets in code, tests or fixtures. Attester keys live only in `.env`.
- Keep `Cargo.lock` committed and build with `--locked`.

## Commit messages

Conventional Commits, for example `fix(liquidation): price seizure in USD`.
