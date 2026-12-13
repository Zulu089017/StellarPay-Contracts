# Security Policy

> **Testnet-stage and unaudited. Do not deposit real assets.**

## Reporting a vulnerability

Do **not** open a public issue or a pull request containing exploit details.

**Preferred:** GitHub private vulnerability reporting:

<https://github.com/Zulu089017/StellarPay-Contracts/security/advisories/new>

**Fallback:** the central policy in
[`StellarPay-Documentation/SECURITY.md`](https://github.com/Zulu089017/StellarPay-Documentation/blob/main/SECURITY.md).

Include the affected contract or script, a minimal reproduction or proof of
concept, impact, and the commit you tested. Never include admin or attester
secret keys. We acknowledge reports within **3 business days**, target a
critical fix within **30 days**, and follow a **90-day coordinated disclosure**
window.

## Scope and status

- Testnet only. There is no mainnet deployment.
- The deployed Testnet WASM predates the current source; source-build hashes
  describe the working tree, not the live deployment.
- The EVM bridge is compiled and tested but **not deployed**.
- No external security audit has been performed. Nothing in this repository is
  an audit result.
- Good-faith research against testnet deployments is authorized under a safe
  harbor. Do not disrupt other users, exfiltrate data, or destroy state.

See the central [security policy](https://github.com/Zulu089017/StellarPay-Documentation/blob/main/SECURITY.md),
[invariant catalogue](https://github.com/Zulu089017/StellarPay-Documentation/blob/main/invariants.md),
and [audit checklist](https://github.com/Zulu089017/StellarPay-Documentation/blob/main/audit-checklist.md).
