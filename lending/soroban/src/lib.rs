//! # Lending Pool
//!
//! Supply/borrow/repay/withdraw for each supported asset. Suppliers receive
//! interest-bearing shares (lTKN accounting); the interest rate is a kinked
//! linear model: rate = base + slope * utilization, with a steeper slope past
//! the kink (k=80%).
//!
//! ## Custody
//!
//! Every state-changing entry point moves real tokens:
//!
//! * `supply` transfers `amount` from the supplier to this contract.
//! * `withdraw` transfers the pro-rata redemption value from this contract to
//!   the supplier, limited by the contract's actual token balance.
//! * `borrow` transfers the borrowed amount from this contract to the borrower.
//! * `repay` transfers the repaid amount from the payer to this contract.
//! * `supply_collateral` / `withdraw_collateral` route through the collateral
//!   vault, which is the single source of truth for posted collateral.
//!
//! Soroban rolls back all storage writes and token transfers when a call
//! panics, so every operation is atomic. There is no "skip transfers" switch:
//! the contract either moves assets or fails.
//!
//! ## Accounting
//!
//! `TotalDeposit(asset)` is the suppliers' claim on the pool (principal plus
//! accrued supplier interest, net of reserves). `TotalBorrow(asset)` is the
//! borrowers' outstanding debt including accrued interest. The borrow index is
//! 1e18-scaled and monotonically non-decreasing. Interest accrual increases
//! both figures; the reserve cut is tracked separately in `Reserve(asset)`.
//!
//! Collateral is *not* stored here. It is held by the `collateral_vault`
//! contract, which the pool reads through cross-contract calls. This keeps
//! supply shares (a claim on lent assets) strictly separate from collateral (a
//! security deposit), which was a critical double-counting defect in earlier
//! revisions.

#![no_std]

mod pause;
use pause::{is_paused, require_not_paused, set_paused};

use soroban_sdk::{
    contract, contractevent, contractimpl, contracttype, token, Address, Env, IntoVal, Symbol, Val,
    Vec,
};

/// Virtual shares / assets offset used by the share-price math. One unit is
/// enough to make the first share price well-defined and defeats the classic
/// first-depositor donation attack (donations are not credited to
/// `TotalDeposit`, so they cannot inflate the share price).
const VIRTUAL_SHARES: i128 = 1;
const VIRTUAL_DEPOSIT: i128 = 1;

/// Fixed-point scale for the borrow index.
const INDEX_SCALE: i128 = 1_000_000_000_000_000_000;
/// Basis-point denominator.
const BPS_DENOM: i128 = 10_000;
/// Protocol-wide ceiling on borrow LTV (75%), mirroring the controller cap.
const MAX_LTV_BPS: u32 = 7_500;
/// Ledger close time used for interest accrual (~5 seconds).
const LEDGER_SECS: i128 = 5;
/// Seconds per year (365 days).
const YEAR_SECS: i128 = 31_536_000;

#[contracttype]
#[derive(Clone)]
pub enum DataKey {
    Admin,
    /// address authorized to operate on behalf (borrow_raw, repay_on_behalf)
    Operator(Address),
    /// asset => `AssetConfig`
    AssetConfig(Symbol),
    /// asset => suppliers' claim (principal + net interest)
    TotalDeposit(Symbol),
    /// asset => borrowers' outstanding debt (principal + interest)
    TotalBorrow(Symbol),
    /// asset => last accumulated index (1e18)
    BorrowIndex(Symbol),
    /// (user, asset) => supply shares
    DepositShares(Address, Symbol),
    /// (user, asset) => `BorrowerSnapshot { principal, index }`
    Borrower(Address, Symbol),
    /// asset => last ledger sequence that interest was accrued
    LastAccrual(Symbol),
    /// asset => total supply shares
    TotalDepositShares(Symbol),
    /// asset => protocol reserves (cash, not part of suppliers' claim)
    Reserve(Symbol),
    /// ordered list of configured assets (for cross-asset risk aggregation)
    Assets,
}

#[contracttype]
#[derive(Clone)]
pub struct AssetConfig {
    pub asset: Symbol,
    pub collateral_vault: Address,
    pub oracle: Address,
    pub ltoken: Address,        // share-token contract (accounting only today)
    pub token_address: Address, // underlying asset token contract (SAC)
    pub base_rate_bps: u32,
    pub slope1_bps: u32,
    pub slope2_bps: u32,
    pub kink_bps: u32, // utilization kink in bps
    pub reserve_factor_bps: u32,
    pub ltv_bps: u32, // max LTV for this asset as collateral
}

#[contracttype]
#[derive(Clone)]
pub struct BorrowerSnapshot {
    pub principal: i128, // debt in units of the index recorded below
    pub index: i128,     // 1e18
}

/// Aggregate risk figures for a borrower, valued in the oracle's 1e7-scaled
/// USD units. `weighted_collateral` applies each asset's liquidation threshold.
#[contracttype]
#[derive(Clone)]
pub struct PositionValue {
    pub collateral_value: i128,
    pub weighted_collateral_value: i128,
    pub debt_value: i128,
}

// ──────────────────────── Events ────────────────────────

#[contractevent(data_format = "vec")]
pub struct PauseToggled {
    paused: bool,
}

#[contractevent(data_format = "vec")]
pub struct Supplied {
    user: Address,
    asset: Symbol,
    amount: i128,
    shares: i128,
}

#[contractevent(data_format = "vec")]
pub struct Withdrawn {
    user: Address,
    asset: Symbol,
    amount: i128,
    shares: i128,
}

#[contractevent(data_format = "vec")]
pub struct Borrowed {
    user: Address,
    asset: Symbol,
    amount: i128,
}

#[contractevent(data_format = "vec")]
pub struct Repaid {
    payer: Address,
    borrower: Address,
    asset: Symbol,
    amount: i128,
}

#[contractevent(data_format = "vec")]
pub struct CollateralDeposited {
    user: Address,
    asset: Symbol,
    amount: i128,
}

#[contractevent(data_format = "vec")]
pub struct CollateralWithdrawn {
    user: Address,
    asset: Symbol,
    amount: i128,
}

#[contractevent(data_format = "vec")]
pub struct ReserveWithdrawn {
    asset: Symbol,
    to: Address,
    amount: i128,
}

#[contractevent(data_format = "vec")]
pub struct InterestAccrued {
    asset: Symbol,
    interest: i128,
    reserve: i128,
    borrow_index: i128,
}

#[contract]
pub struct LendingPool;

#[contractimpl]
impl LendingPool {
    pub fn initialize(env: Env, admin: Address) {
        if env.storage().instance().has(&DataKey::Admin) {
            panic!("already initialized");
        }
        admin.require_auth();
        env.storage().instance().set(&DataKey::Admin, &admin);
    }

    /// Register an asset. Re-adding an existing asset updates its
    /// configuration **without resetting accounting**. Resetting totals on a
    /// config update would silently erase every supplier's claim.
    pub fn add_asset(env: Env, cfg: AssetConfig) {
        Self::require_admin(&env);
        Self::validate_asset_config(&cfg);
        let cfg_key = DataKey::AssetConfig(cfg.asset.clone());
        let is_new = !env.storage().persistent().has(&cfg_key);

        let mut assets: Vec<Symbol> = env
            .storage()
            .persistent()
            .get(&DataKey::Assets)
            .unwrap_or(Vec::new(&env));
        let mut known = false;
        for i in 0u32..assets.len() {
            if assets.get(i).unwrap() == cfg.asset {
                known = true;
            }
        }
        if !known {
            assets.push_back(cfg.asset.clone());
            env.storage().persistent().set(&DataKey::Assets, &assets);
        }

        env.storage().persistent().set(&cfg_key, &cfg);

        if is_new {
            env.storage()
                .persistent()
                .set(&DataKey::TotalDeposit(cfg.asset.clone()), &0i128);
            env.storage()
                .persistent()
                .set(&DataKey::TotalBorrow(cfg.asset.clone()), &0i128);
            env.storage()
                .persistent()
                .set(&DataKey::TotalDepositShares(cfg.asset.clone()), &0i128);
            env.storage()
                .persistent()
                .set(&DataKey::Reserve(cfg.asset.clone()), &0i128);
            env.storage()
                .persistent()
                .set(&DataKey::BorrowIndex(cfg.asset.clone()), &INDEX_SCALE);
            // Seed the accrual clock so the first accrual measures elapsed
            // ledgers rather than time since genesis.
            env.storage().persistent().set(
                &DataKey::LastAccrual(cfg.asset.clone()),
                &env.ledger().sequence(),
            );
        }
    }

    fn validate_asset_config(cfg: &AssetConfig) {
        if cfg.kink_bps == 0 || cfg.kink_bps >= 10_000 {
            panic!("kink_bps out of range");
        }
        if cfg.ltv_bps > 10_000 {
            panic!("ltv_bps out of range");
        }
        if cfg.reserve_factor_bps > 10_000 {
            panic!("reserve_factor_bps out of range");
        }
    }

    // ──────────────────────── SUPPLY / WITHDRAW ────────────────────────

    /// Set the pause state. Admin-only.
    pub fn set_paused(env: Env, paused: bool) {
        Self::require_admin(&env);
        set_paused(&env, paused);
    }

    /// Check whether the pool is currently paused.
    pub fn is_paused(env: Env) -> bool {
        is_paused(&env)
    }

    /// Authorize an operator (e.g. the lending controller or the liquidation
    /// contract) to call gated functions like `borrow_raw` and
    /// `repay_on_behalf`.
    pub fn add_operator(env: Env, op: Address) {
        Self::require_admin(&env);
        env.storage()
            .persistent()
            .set(&DataKey::Operator(op), &true);
    }

    /// Remove an operator. Admin-only.
    pub fn remove_operator(env: Env, op: Address) {
        Self::require_admin(&env);
        env.storage().persistent().remove(&DataKey::Operator(op));
    }

    /// Supply `amount` of `asset`. Transfers the tokens into this contract and
    /// mints proportional shares. Returns the shares minted.
    pub fn supply(env: Env, user: Address, asset: Symbol, amount: i128) -> i128 {
        user.require_auth();
        require_not_paused(&env);
        if amount <= 0 {
            panic!("amount must be positive");
        }
        Self::accrue_interest(&env, &asset);

        let cfg = Self::asset_config(&env, &asset);
        let token_client = token::Client::new(&env, &cfg.token_address);
        token_client.transfer(&user, env.current_contract_address(), &amount);

        let total_d = Self::total_deposit(&env, &asset);
        let total_shares = Self::deposit_shares_total(&env, &asset);

        let minted_shares = amount
            .checked_mul(total_shares.checked_add(VIRTUAL_SHARES).expect("overflow"))
            .expect("overflow")
            / total_d.checked_add(VIRTUAL_DEPOSIT).expect("overflow");

        let key = DataKey::DepositShares(user.clone(), asset.clone());
        let cur = env.storage().persistent().get(&key).unwrap_or(0i128);
        env.storage()
            .persistent()
            .set(&key, &cur.checked_add(minted_shares).expect("overflow"));
        env.storage().persistent().set(
            &DataKey::TotalDepositShares(asset.clone()),
            &total_shares.checked_add(minted_shares).expect("overflow"),
        );
        env.storage().persistent().set(
            &DataKey::TotalDeposit(asset.clone()),
            &total_d.checked_add(amount).expect("overflow"),
        );

        Supplied {
            user,
            asset,
            amount,
            shares: minted_shares,
        }
        .publish(&env);

        minted_shares
    }

    /// Burn `shares` and transfer the pro-rata redemption value to `user`.
    /// Reverts if the pool does not hold enough liquid tokens — a supplier can
    /// never withdraw assets that are currently borrowed out.
    pub fn withdraw(env: Env, user: Address, asset: Symbol, shares: i128) -> i128 {
        user.require_auth();
        require_not_paused(&env);
        if shares <= 0 {
            panic!("shares must be positive");
        }
        Self::accrue_interest(&env, &asset);

        let key = DataKey::DepositShares(user.clone(), asset.clone());
        let cur: i128 = env.storage().persistent().get(&key).unwrap_or(0i128);
        if cur < shares {
            panic!("insufficient shares");
        }

        let total_d = Self::total_deposit(&env, &asset);
        let total_shares = Self::deposit_shares_total(&env, &asset);
        let amount = shares
            .checked_mul(total_d.checked_add(VIRTUAL_DEPOSIT).expect("overflow"))
            .expect("overflow")
            / total_shares.checked_add(VIRTUAL_SHARES).expect("overflow");

        let cfg = Self::asset_config(&env, &asset);
        let token_client = token::Client::new(&env, &cfg.token_address);
        let cash = token_client.balance(&env.current_contract_address());
        if cash < amount {
            panic!("insufficient liquidity");
        }
        token_client.transfer(&env.current_contract_address(), &user, &amount);

        env.storage()
            .persistent()
            .set(&key, &cur.checked_sub(shares).expect("overflow"));
        env.storage().persistent().set(
            &DataKey::TotalDepositShares(asset.clone()),
            &total_shares.checked_sub(shares).expect("overflow"),
        );
        env.storage().persistent().set(
            &DataKey::TotalDeposit(asset.clone()),
            &total_d.checked_sub(amount).expect("overflow"),
        );

        Withdrawn {
            user,
            asset,
            amount,
            shares,
        }
        .publish(&env);

        amount
    }

    /// Admin-only: move accumulated protocol reserves out of the pool.
    pub fn withdraw_reserve(env: Env, asset: Symbol, to: Address, amount: i128) {
        Self::require_admin(&env);
        if amount <= 0 {
            panic!("amount must be positive");
        }
        let reserve = Self::reserve(&env, &asset);
        if reserve < amount {
            panic!("insufficient reserves");
        }
        let cfg = Self::asset_config(&env, &asset);
        let token_client = token::Client::new(&env, &cfg.token_address);
        let cash = token_client.balance(&env.current_contract_address());
        if cash < amount {
            panic!("insufficient liquidity");
        }
        token_client.transfer(&env.current_contract_address(), &to, &amount);
        env.storage()
            .persistent()
            .set(&DataKey::Reserve(asset.clone()), &(reserve - amount));
        ReserveWithdrawn { asset, to, amount }.publish(&env);
    }

    // ──────────────────── COLLATERAL (VAULT-BACKED) ────────────────────

    /// Deposit `amount` of `asset` as collateral. The tokens are transferred
    /// into the collateral vault; the pool stores no duplicate balance.
    /// This contract must be registered as a vault operator.
    pub fn supply_collateral(env: Env, user: Address, asset: Symbol, amount: i128) {
        user.require_auth();
        require_not_paused(&env);
        if amount <= 0 {
            panic!("amount must be positive");
        }
        let cfg = Self::asset_config(&env, &asset);
        let pool = env.current_contract_address();
        let fn_deposit = Symbol::new(&env, "deposit");
        let args: Vec<Val> = soroban_sdk::vec![
            &env,
            pool.into_val(&env),
            user.clone().into_val(&env),
            asset.clone().into_val(&env),
            amount.into_val(&env),
        ];
        let _: () = env.invoke_contract(&cfg.collateral_vault, &fn_deposit, args);

        CollateralDeposited {
            user,
            asset,
            amount,
        }
        .publish(&env);
    }

    /// Withdraw collateral. Enforces that the remaining collateral still
    /// covers this asset's debt at the configured LTV.
    pub fn withdraw_collateral(env: Env, user: Address, asset: Symbol, amount: i128) -> i128 {
        user.require_auth();
        require_not_paused(&env);
        if amount <= 0 {
            panic!("amount must be positive");
        }
        let cfg = Self::asset_config(&env, &asset);

        let existing = Self::vault_position(&env, &cfg.collateral_vault, &user, &asset);
        if existing < amount {
            panic!("insufficient collateral");
        }
        let remaining = existing.checked_sub(amount).expect("overflow");

        // Aggregate across every configured asset: blocking withdrawal only
        // against same-asset debt would let a user post collateral in asset B
        // to borrow asset A, then withdraw asset B's backing while leaving
        // asset A's debt unbacked.
        let total_debt_value = Self::total_debt_value_internal(&env, &user);
        if total_debt_value > 0 {
            // Compare against aggregate borrowing power *after* the removal so
            // healthy multi-asset portfolios are not blocked by collateral in
            // other assets that still backs the debt.
            let existing_value = Self::oracle_value(&env, &cfg.oracle, &asset, existing);
            let remaining_value = Self::oracle_value(&env, &cfg.oracle, &asset, remaining);
            let removed_value = existing_value
                .checked_sub(remaining_value)
                .expect("overflow");
            let effective_ltv = cfg.ltv_bps.min(MAX_LTV_BPS) as i128;
            let reduced_power = removed_value.checked_mul(effective_ltv).expect("overflow");
            let power_after = Self::borrow_power_internal(&env, &user)
                .checked_sub(reduced_power)
                .expect("overflow");
            if total_debt_value.checked_mul(BPS_DENOM).expect("overflow") > power_after {
                panic!("health factor too low");
            }
        }

        let pool = env.current_contract_address();
        let fn_withdraw = Symbol::new(&env, "withdraw");
        let args: Vec<Val> = soroban_sdk::vec![
            &env,
            pool.into_val(&env),
            user.clone().into_val(&env),
            asset.clone().into_val(&env),
            amount.into_val(&env),
        ];
        let _: () = env.invoke_contract(&cfg.collateral_vault, &fn_withdraw, args);

        CollateralWithdrawn {
            user,
            asset,
            amount,
        }
        .publish(&env);

        amount
    }

    /// Collateral balance held by the vault for `user`.
    pub fn collateral_of(env: Env, user: Address, asset: Symbol) -> i128 {
        let cfg = Self::asset_config(&env, &asset);
        Self::vault_position(&env, &cfg.collateral_vault, &user, &asset)
    }

    // ──────────────────────── BORROW / REPAY ────────────────────────

    /// Borrow `amount` of `asset` against vault collateral. The single-asset
    /// LTV check uses oracle prices; the controller performs the multi-asset
    /// check and uses `borrow_raw`.
    pub fn borrow(env: Env, user: Address, asset: Symbol, amount: i128) {
        user.require_auth();
        Self::borrow_internal(&env, &user, &asset, amount, true)
    }

    /// Record a borrow without the single-asset LTV check. Caller must be a
    /// registered operator (the lending controller, which enforces multi-asset
    /// oracle-based LTV).
    pub fn borrow_raw(env: Env, operator: Address, user: Address, asset: Symbol, amount: i128) {
        operator.require_auth();
        Self::require_operator(&env, &operator);
        require_not_paused(&env);
        Self::borrow_internal(&env, &user, &asset, amount, false)
    }

    pub fn repay(env: Env, user: Address, asset: Symbol, amount: i128) -> i128 {
        user.require_auth();
        Self::repay_internal(&env, &user, &user, &asset, amount)
    }

    /// Repay a borrower's debt on their behalf. Caller must be a registered
    /// operator (e.g. the liquidation contract). The `payer` provides tokens.
    pub fn repay_on_behalf(
        env: Env,
        op: Address,
        payer: Address,
        borrower: Address,
        asset: Symbol,
        amount: i128,
    ) -> i128 {
        op.require_auth();
        Self::require_operator(&env, &op);
        Self::repay_internal(&env, &payer, &borrower, &asset, amount)
    }

    // ──────────────────────── VIEWS ────────────────────────

    pub fn total_deposit(env: &Env, asset: &Symbol) -> i128 {
        env.storage()
            .persistent()
            .get(&DataKey::TotalDeposit(asset.clone()))
            .unwrap_or(0)
    }

    pub fn total_borrow(env: &Env, asset: &Symbol) -> i128 {
        env.storage()
            .persistent()
            .get(&DataKey::TotalBorrow(asset.clone()))
            .unwrap_or(0)
    }

    pub fn reserve(env: &Env, asset: &Symbol) -> i128 {
        env.storage()
            .persistent()
            .get(&DataKey::Reserve(asset.clone()))
            .unwrap_or(0)
    }

    pub fn borrow_index(env: &Env, asset: &Symbol) -> i128 {
        env.storage()
            .persistent()
            .get(&DataKey::BorrowIndex(asset.clone()))
            .unwrap_or(INDEX_SCALE)
    }

    pub fn deposit_shares_of(env: Env, user: Address, asset: Symbol) -> i128 {
        env.storage()
            .persistent()
            .get(&DataKey::DepositShares(user, asset))
            .unwrap_or(0)
    }

    pub fn total_deposit_shares(env: Env, asset: Symbol) -> i128 {
        Self::deposit_shares_total(&env, &asset)
    }

    /// Token balance currently held by the pool. This is the liquidity that
    /// `withdraw` / `withdraw_reserve` can pay out.
    pub fn cash(env: Env, asset: Symbol) -> i128 {
        let cfg = Self::asset_config(&env, &asset);
        token::Client::new(&env, &cfg.token_address).balance(&env.current_contract_address())
    }

    pub fn debt_of(env: Env, user: Address, asset: Symbol) -> i128 {
        let snap: BorrowerSnapshot = env
            .storage()
            .persistent()
            .get(&DataKey::Borrower(user, asset.clone()))
            .unwrap_or(BorrowerSnapshot {
                principal: 0,
                index: INDEX_SCALE,
            });
        if snap.principal <= 0 {
            return 0;
        }
        let idx = Self::borrow_index(&env, &asset);
        snap.principal.checked_mul(idx).expect("overflow") / snap.index.max(1)
    }

    /// Health factor at 100% of fair value: `collateral_value / debt_value`
    /// scaled by 1e18. Returns 0 when the user has no debt. The borrow gate
    /// uses the stricter LTV-weighted ratio; this view is intended for the
    /// dashboard and liquidation ranking.
    pub fn health_factor(env: Env, user: Address, asset: Symbol) -> i128 {
        let debt = Self::debt_of(env.clone(), user.clone(), asset.clone());
        if debt == 0 {
            return 0;
        }
        let cfg = Self::asset_config(&env, &asset);
        let collateral = Self::vault_position(&env, &cfg.collateral_vault, &user, &asset);
        if collateral == 0 {
            return 0;
        }
        let collateral_value = Self::oracle_value(&env, &cfg.oracle, &asset, collateral);
        let debt_value = Self::oracle_value(&env, &cfg.oracle, &asset, debt);
        if debt_value == 0 {
            return 0;
        }
        collateral_value.checked_mul(INDEX_SCALE).expect("overflow") / debt_value
    }

    /// Value the borrower's collateral and debt across every configured asset.
    /// Weighted collateral applies each asset's vault liquidation threshold.
    pub fn position_value(env: Env, user: Address) -> PositionValue {
        let assets = Self::assets(env.clone());
        let mut collateral_value = 0i128;
        let mut weighted = 0i128;
        let mut debt_value = 0i128;
        for i in 0u32..assets.len() {
            let asset = assets.get(i).unwrap();
            let cfg: AssetConfig = env
                .storage()
                .persistent()
                .get(&DataKey::AssetConfig(asset.clone()))
                .expect("asset not configured");
            let coll = Self::vault_position(&env, &cfg.collateral_vault, &user, &asset);
            if coll > 0 {
                let value = Self::oracle_value(&env, &cfg.oracle, &asset, coll);
                let threshold = Self::vault_liq_threshold(&env, &cfg.collateral_vault, &asset);
                collateral_value = collateral_value.checked_add(value).expect("overflow");
                weighted = weighted
                    .checked_add(
                        value.checked_mul(threshold as i128).expect("overflow") / BPS_DENOM,
                    )
                    .expect("overflow");
            }
            let debt = Self::debt_of(env.clone(), user.clone(), asset.clone());
            if debt > 0 {
                let value = Self::oracle_value(&env, &cfg.oracle, &asset, debt);
                debt_value = debt_value.checked_add(value).expect("overflow");
            }
        }
        PositionValue {
            collateral_value,
            weighted_collateral_value: weighted,
            debt_value,
        }
    }

    /// Total oracle USD value (1e7 scale) of a user's debt across every
    /// configured asset. Used by the LTV gates so no asset's debt can be
    /// ignored when borrowing or withdrawing collateral.
    fn total_debt_value_internal(env: &Env, user: &Address) -> i128 {
        let assets = Self::assets(env.clone());
        let mut total = 0i128;
        for i in 0u32..assets.len() {
            let asset = assets.get(i).unwrap();
            let debt = Self::debt_of(env.clone(), user.clone(), asset.clone());
            if debt > 0 {
                let cfg = Self::asset_config(env, &asset);
                let value = Self::oracle_value(env, &cfg.oracle, &asset, debt);
                total = total.checked_add(value).expect("overflow");
            }
        }
        total
    }

    /// Borrowing capacity scaled by `BPS_DENOM`: sum over every configured
    /// asset of collateral_value * min(asset LTV, MAX_LTV_BPS). Compare
    /// against `total_debt_value * BPS_DENOM`.
    fn borrow_power_internal(env: &Env, user: &Address) -> i128 {
        let assets = Self::assets(env.clone());
        let mut power = 0i128;
        for i in 0u32..assets.len() {
            let asset = assets.get(i).unwrap();
            let cfg = Self::asset_config(env, &asset);
            let coll = Self::vault_position(env, &cfg.collateral_vault, user, &asset);
            if coll > 0 {
                let value = Self::oracle_value(env, &cfg.oracle, &asset, coll);
                let ltv = cfg.ltv_bps.min(MAX_LTV_BPS) as i128;
                power = power
                    .checked_add(value.checked_mul(ltv).expect("overflow"))
                    .expect("overflow");
            }
        }
        power
    }

    /// Weighted collateral value across every configured asset (each asset's
    /// value multiplied by its vault liquidation threshold). Used by the
    /// liquidation engine as the numerator of the aggregate health check.
    pub fn weighted_collateral_value(env: Env, user: Address) -> i128 {
        Self::position_value(env, user).weighted_collateral_value
    }

    /// Total debt value across every configured asset.
    pub fn debt_value(env: Env, user: Address) -> i128 {
        Self::position_value(env, user).debt_value
    }

    /// Returns every configured asset, in configuration order.
    pub fn assets(env: Env) -> Vec<Symbol> {
        env.storage()
            .persistent()
            .get(&DataKey::Assets)
            .unwrap_or(Vec::new(&env))
    }

    /// Configured max LTV (bps) for `asset` when used as collateral.
    pub fn ltv_bps(env: Env, asset: Symbol) -> u32 {
        Self::asset_config(&env, &asset).ltv_bps
    }

    /// Current borrow APY for `asset` in basis points.
    pub fn borrow_apy_bps(env: Env, asset: Symbol) -> u32 {
        let cfg = Self::asset_config(&env, &asset);
        let total_d = Self::total_deposit(&env, &asset);
        let total_b = Self::total_borrow(&env, &asset);
        let u = if total_d <= 0 {
            0u64
        } else {
            (total_b.max(0) as u64).min(total_d as u64) * 10_000 / total_d as u64
        };
        let u = u as u32;
        if u <= cfg.kink_bps {
            cfg.base_rate_bps + cfg.slope1_bps.saturating_mul(u) / cfg.kink_bps.max(1)
        } else {
            cfg.base_rate_bps
                + cfg.slope1_bps
                + cfg.slope2_bps.saturating_mul(u - cfg.kink_bps) / (10_000 - cfg.kink_bps).max(1)
        }
    }

    // ──────────────────────── INTERNAL ────────────────────────

    fn borrow_internal(env: &Env, user: &Address, asset: &Symbol, amount: i128, check_ltv: bool) {
        require_not_paused(env);
        if amount <= 0 {
            panic!("amount must be positive");
        }
        Self::accrue_interest(env, asset);

        let cfg = Self::asset_config(env, asset);
        let token_client = token::Client::new(env, &cfg.token_address);
        let cash = token_client.balance(&env.current_contract_address());
        if cash < amount {
            panic!("insufficient liquidity");
        }

        if check_ltv {
            // Value existing debt across *all* configured assets plus this new
            // draw against total borrowing power (each collateral asset valued
            // at its oracle price and capped LTV). Checking only the borrowed
            // asset's own collateral/debt allowed multi-asset bypasses.
            let existing_debt_value = Self::total_debt_value_internal(env, user);
            let new_debt_value = Self::oracle_value(env, &cfg.oracle, asset, amount);
            let total_debt_value = existing_debt_value
                .checked_add(new_debt_value)
                .expect("overflow");
            let borrow_power = Self::borrow_power_internal(env, user);
            if total_debt_value.checked_mul(BPS_DENOM).expect("overflow") > borrow_power {
                panic!("health factor too low");
            }
        }

        token_client.transfer(&env.current_contract_address(), user, &amount);

        let key = DataKey::Borrower(user.clone(), asset.clone());
        let idx = Self::borrow_index(env, asset);
        let snap: BorrowerSnapshot =
            env.storage()
                .persistent()
                .get(&key)
                .unwrap_or(BorrowerSnapshot {
                    principal: 0,
                    index: idx,
                });
        // Rebase the existing principal onto the current index before adding
        // the new draw. Keeping the old principal at a stale index would
        // under-count the outstanding debt.
        let existing = if snap.principal == 0 {
            0
        } else {
            snap.principal.checked_mul(idx).expect("overflow") / snap.index.max(1)
        };
        let new_principal = existing.checked_add(amount).expect("overflow");
        env.storage().persistent().set(
            &key,
            &BorrowerSnapshot {
                principal: new_principal,
                index: idx,
            },
        );

        let total_b = Self::total_borrow(env, asset);
        env.storage().persistent().set(
            &DataKey::TotalBorrow(asset.clone()),
            &total_b.checked_add(amount).expect("overflow"),
        );

        Borrowed {
            user: user.clone(),
            asset: asset.clone(),
            amount,
        }
        .publish(env);
    }

    fn repay_internal(
        env: &Env,
        payer: &Address,
        borrower: &Address,
        asset: &Symbol,
        amount: i128,
    ) -> i128 {
        require_not_paused(env);
        if amount <= 0 {
            panic!("amount must be positive");
        }
        Self::accrue_interest(env, asset);

        let key = DataKey::Borrower(borrower.clone(), asset.clone());
        let idx = Self::borrow_index(env, asset);
        let snap: BorrowerSnapshot =
            env.storage()
                .persistent()
                .get(&key)
                .unwrap_or(BorrowerSnapshot {
                    principal: 0,
                    index: INDEX_SCALE,
                });
        let total_owed = if snap.principal == 0 {
            0
        } else {
            snap.principal.checked_mul(idx).expect("overflow") / snap.index.max(1)
        };
        let repaid = amount.min(total_owed);

        if repaid > 0 {
            let cfg = Self::asset_config(env, asset);
            let token_client = token::Client::new(env, &cfg.token_address);
            token_client.transfer(payer, env.current_contract_address(), &repaid);
        }

        let remaining = total_owed.checked_sub(repaid).expect("overflow");
        env.storage().persistent().set(
            &key,
            &BorrowerSnapshot {
                principal: remaining,
                index: idx,
            },
        );

        let total_b = Self::total_borrow(env, asset);
        env.storage().persistent().set(
            &DataKey::TotalBorrow(asset.clone()),
            &total_b
                .checked_sub(repaid)
                .expect("borrow accounting underflow"),
        );

        Repaid {
            payer: payer.clone(),
            borrower: borrower.clone(),
            asset: asset.clone(),
            amount: repaid,
        }
        .publish(env);

        repaid
    }

    fn accrue_interest(env: &Env, asset: &Symbol) {
        let now = env.ledger().sequence();
        let last: u32 = env
            .storage()
            .persistent()
            .get(&DataKey::LastAccrual(asset.clone()))
            .unwrap_or(now);
        if now <= last {
            return;
        }
        let total_b = Self::total_borrow(env, asset);
        if total_b <= 0 {
            env.storage()
                .persistent()
                .set(&DataKey::LastAccrual(asset.clone()), &now);
            return;
        }

        let blocks = (now - last) as i128;
        let apy = Self::borrow_apy_bps(env.clone(), asset.clone()) as i128;
        let denom = BPS_DENOM.checked_mul(YEAR_SECS).expect("overflow");
        let delta_index = blocks
            .checked_mul(apy)
            .expect("overflow")
            .checked_mul(LEDGER_SECS)
            .expect("overflow")
            .checked_mul(INDEX_SCALE)
            .expect("overflow")
            / denom;

        let idx = Self::borrow_index(env, asset);
        if delta_index == 0 {
            env.storage()
                .persistent()
                .set(&DataKey::LastAccrual(asset.clone()), &now);
            return;
        }

        let interest = total_b.checked_mul(delta_index).expect("overflow") / idx.max(1);
        let cfg = Self::asset_config(env, asset);
        let reserve = interest
            .checked_mul(cfg.reserve_factor_bps as i128)
            .expect("overflow")
            / BPS_DENOM;
        let supplier_interest = interest - reserve;

        env.storage()
            .persistent()
            .set(&DataKey::BorrowIndex(asset.clone()), &(idx + delta_index));
        env.storage().persistent().set(
            &DataKey::TotalBorrow(asset.clone()),
            &total_b.checked_add(interest).expect("overflow"),
        );
        let total_d = Self::total_deposit(env, asset);
        env.storage().persistent().set(
            &DataKey::TotalDeposit(asset.clone()),
            &total_d.checked_add(supplier_interest).expect("overflow"),
        );
        let reserve_total = Self::reserve(env, asset);
        env.storage().persistent().set(
            &DataKey::Reserve(asset.clone()),
            &reserve_total.checked_add(reserve).expect("overflow"),
        );
        env.storage()
            .persistent()
            .set(&DataKey::LastAccrual(asset.clone()), &now);

        InterestAccrued {
            asset: asset.clone(),
            interest,
            reserve,
            borrow_index: idx + delta_index,
        }
        .publish(env);
    }

    fn asset_config(env: &Env, asset: &Symbol) -> AssetConfig {
        env.storage()
            .persistent()
            .get(&DataKey::AssetConfig(asset.clone()))
            .expect("asset not configured")
    }

    fn vault_position(env: &Env, vault: &Address, user: &Address, asset: &Symbol) -> i128 {
        let fn_name = Symbol::new(env, "position");
        let args: Vec<Val> =
            soroban_sdk::vec![env, user.clone().into_val(env), asset.clone().into_val(env),];
        env.invoke_contract(vault, &fn_name, args)
    }

    fn vault_liq_threshold(env: &Env, vault: &Address, asset: &Symbol) -> u32 {
        let fn_name = Symbol::new(env, "liq_threshold_bps");
        let args: Vec<Val> = soroban_sdk::vec![env, asset.clone().into_val(env)];
        env.invoke_contract(vault, &fn_name, args)
    }

    fn oracle_value(env: &Env, oracle: &Address, asset: &Symbol, amount: i128) -> i128 {
        let fn_name = Symbol::new(env, "value_of");
        let args: Vec<Val> =
            soroban_sdk::vec![env, asset.clone().into_val(env), amount.into_val(env),];
        env.invoke_contract(oracle, &fn_name, args)
    }

    fn require_admin(env: &Env) {
        let admin: Address = env
            .storage()
            .instance()
            .get(&DataKey::Admin)
            .expect("admin not set");
        admin.require_auth();
    }

    fn require_operator(env: &Env, op: &Address) {
        let ok: bool = env
            .storage()
            .persistent()
            .get(&DataKey::Operator(op.clone()))
            .unwrap_or(false);
        if !ok {
            panic!("not a pool operator");
        }
    }

    fn deposit_shares_total(env: &Env, asset: &Symbol) -> i128 {
        env.storage()
            .persistent()
            .get(&DataKey::TotalDepositShares(asset.clone()))
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    #![allow(non_snake_case)]
    use super::*;
    use soroban_sdk::testutils::{Address as _, Ledger as _};
    use soroban_sdk::token;

    struct Fixture<'a> {
        env: Env,
        pool: LendingPoolClient<'a>,
        pool_id: Address,
        vault: collateral_vault::CollateralVaultClient<'a>,
        vault_id: Address,
        oracle_id: Address,
        token: token::Client<'a>,
        sac: token::StellarAssetClient<'a>,
        token_addr: Address,
        admin: Address,
        asset: Symbol,
    }

    fn fixture() -> Fixture<'static> {
        let env = Env::default();
        env.mock_all_auths();
        env.mock_all_auths_allowing_non_root_auth();
        let admin = Address::generate(&env);

        let token_admin = Address::generate(&env);
        let sac_contract = env.register_stellar_asset_contract_v2(token_admin.clone());
        let token_addr = sac_contract.address();
        let token = token::Client::new(&env, &token_addr);
        let sac = token::StellarAssetClient::new(&env, &token_addr);

        let pool_id = env.register(LendingPool {}, ());
        let pool = LendingPoolClient::new(&env, &pool_id);
        let vault_id = env.register(collateral_vault::CollateralVault {}, ());
        let vault = collateral_vault::CollateralVaultClient::new(&env, &vault_id);
        let oracle_id = env.register(oracle::Oracle {}, ());
        let oracle = oracle::OracleClient::new(&env, &oracle_id);

        pool.initialize(&admin);
        pool.add_operator(&admin);
        vault.initialize(&admin);
        vault.add_operator(&pool_id);
        oracle.initialize(&admin);

        let asset = Symbol::new(&env, "XLM");
        vault.set_token_address(&asset, &token_addr);

        let pub1 = Address::generate(&env);
        let pub2 = Address::generate(&env);
        oracle.add_publisher(&pub1);
        oracle.add_publisher(&pub2);
        oracle.set_asset_config(&asset, &300u64, &2u32);
        oracle.set_price(&pub1, &asset, &10_000_000i128);
        oracle.set_price(&pub2, &asset, &10_000_000i128);

        pool.add_asset(&AssetConfig {
            asset: asset.clone(),
            collateral_vault: vault_id.clone(),
            oracle: oracle_id.clone(),
            ltoken: Address::generate(&env),
            token_address: token_addr.clone(),
            base_rate_bps: 0,
            slope1_bps: 500,
            slope2_bps: 5_000,
            kink_bps: 8_000,
            reserve_factor_bps: 1_000,
            ltv_bps: 7_500,
        });

        Fixture {
            env,
            pool,
            pool_id,
            vault,
            vault_id,
            oracle_id,
            token,
            sac,
            token_addr,
            admin,
            asset,
        }
    }

    fn fund(f: &Fixture, who: &Address, amount: i128) {
        f.sac.mint(who, &amount);
    }

    // ──────────────────────── CUSTODY ────────────────────────

    #[test]
    fn custody_supply_moves_tokens_and_mints_shares() {
        let f = fixture();
        let user = Address::generate(&f.env);
        fund(&f, &user, 10_000_000);

        let shares = f.pool.supply(&user, &f.asset, &1_000_000);
        assert_eq!(shares, 1_000_000);
        assert_eq!(f.token.balance(&user), 9_000_000);
        assert_eq!(f.token.balance(&f.pool_id), 1_000_000);
        assert_eq!(f.pool.total_deposit(&f.asset), 1_000_000);
        assert_eq!(f.pool.deposit_shares_of(&user, &f.asset), 1_000_000);
    }

    #[test]
    fn custody_withdraw_moves_tokens_and_burns_shares() {
        let f = fixture();
        let user = Address::generate(&f.env);
        fund(&f, &user, 1_000_000);
        let shares = f.pool.supply(&user, &f.asset, &1_000_000);

        let out = f.pool.withdraw(&user, &f.asset, &shares);
        assert_eq!(out, 1_000_000);
        assert_eq!(f.token.balance(&user), 1_000_000);
        assert_eq!(f.token.balance(&f.pool_id), 0);
        assert_eq!(f.pool.deposit_shares_of(&user, &f.asset), 0);
        assert_eq!(f.pool.total_deposit(&f.asset), 0);
        assert_eq!(f.pool.total_deposit_shares(&f.asset), 0);
    }

    #[test]
    fn custody_borrow_and_repay_move_tokens() {
        let f = fixture();
        let lp = Address::generate(&f.env);
        let user = Address::generate(&f.env);
        fund(&f, &lp, 1_000_000);
        f.pool.supply(&lp, &f.asset, &1_000_000);

        f.pool.borrow_raw(&f.admin, &user, &f.asset, &400_000);
        assert_eq!(f.token.balance(&user), 400_000);
        assert_eq!(f.token.balance(&f.pool_id), 600_000);
        assert_eq!(f.pool.total_borrow(&f.asset), 400_000);

        let repaid = f.pool.repay(&user, &f.asset, &1_000_000);
        assert_eq!(repaid, 400_000);
        assert_eq!(f.token.balance(&user), 0);
        assert_eq!(f.token.balance(&f.pool_id), 1_000_000);
        assert_eq!(f.pool.total_borrow(&f.asset), 0);
        assert_eq!(f.pool.debt_of(&user, &f.asset), 0);
    }

    #[test]
    #[should_panic(expected = "insufficient shares")]
    fn custody_withdraw_rejects_more_than_owned() {
        let f = fixture();
        let user = Address::generate(&f.env);
        fund(&f, &user, 100);
        f.pool.supply(&user, &f.asset, &100);
        f.pool.withdraw(&user, &f.asset, &101);
    }

    #[test]
    #[should_panic(expected = "insufficient liquidity")]
    fn custody_prevents_withdrawing_borrowed_funds() {
        let f = fixture();
        let lp = Address::generate(&f.env);
        let borrower = Address::generate(&f.env);
        fund(&f, &lp, 1_000);
        let shares = f.pool.supply(&lp, &f.asset, &1_000);
        f.pool.borrow_raw(&f.admin, &borrower, &f.asset, &1_000);
        // The supplier's claim is still 1,000 but all cash is lent out.
        f.pool.withdraw(&lp, &f.asset, &shares);
    }

    #[test]
    fn custody_collateral_is_held_by_vault() {
        let f = fixture();
        let user = Address::generate(&f.env);
        fund(&f, &user, 5_000);

        f.pool.supply_collateral(&user, &f.asset, &5_000);
        assert_eq!(f.token.balance(&user), 0);
        assert_eq!(f.token.balance(&f.vault_id), 5_000);
        assert_eq!(f.vault.position(&user, &f.asset), 5_000);
        assert_eq!(f.pool.collateral_of(&user, &f.asset), 5_000);
        // Collateral must not mint withdrawable supply shares.
        assert_eq!(f.pool.deposit_shares_of(&user, &f.asset), 0);

        f.pool.withdraw_collateral(&user, &f.asset, &2_000);
        assert_eq!(f.token.balance(&user), 2_000);
        assert_eq!(f.vault.position(&user, &f.asset), 3_000);
    }

    // ──────────────────────── ACCOUNTING ────────────────────────

    #[test]
    fn accounting_interest_accrues_to_borrowers_and_suppliers() {
        let f = fixture();
        let lp = Address::generate(&f.env);
        let borrower = Address::generate(&f.env);
        fund(&f, &lp, 1_000_000);
        let shares = f.pool.supply(&lp, &f.asset, &1_000_000);
        f.pool.borrow_raw(&f.admin, &borrower, &f.asset, &500_000);

        let idx0 = f.pool.borrow_index(&f.asset);
        let debt0 = f.pool.debt_of(&borrower, &f.asset);
        let total_b0 = f.pool.total_borrow(&f.asset);
        let total_d0 = f.pool.total_deposit(&f.asset);

        f.env
            .ledger()
            .set_sequence_number(f.env.ledger().sequence() + 100_000);
        // Trigger accrual with a tiny deposit from a third party.
        let third = Address::generate(&f.env);
        fund(&f, &third, 1);
        f.pool.supply(&third, &f.asset, &1);

        assert!(f.pool.borrow_index(&f.asset) > idx0);
        assert!(f.pool.debt_of(&borrower, &f.asset) > debt0);
        assert!(f.pool.total_borrow(&f.asset) > total_b0);
        assert!(f.pool.total_deposit(&f.asset) > total_d0);
        assert!(f.pool.reserve(&f.asset) > 0);

        // Repay the borrower's full debt and confirm no underflow, then the
        // supplier redeems principal plus net interest.
        let owed = f.pool.debt_of(&borrower, &f.asset);
        fund(&f, &borrower, owed);
        f.pool.repay(&borrower, &f.asset, &owed);
        assert_eq!(f.pool.debt_of(&borrower, &f.asset), 0);

        // Redeem the supplier's shares (third party still holds its share).
        let redeemed = f.pool.withdraw(&lp, &f.asset, &shares);
        assert!(
            redeemed > 1_000_000,
            "supplier must receive accrued interest: {redeemed}"
        );
        // The pool keeps the third party's 1-unit supply claim plus reserves.
        assert_eq!(f.token.balance(&f.pool_id), f.pool.reserve(&f.asset) + 1);
    }

    #[test]
    fn accounting_second_borrow_rebases_principal() {
        let f = fixture();
        let lp = Address::generate(&f.env);
        let borrower = Address::generate(&f.env);
        fund(&f, &lp, 1_000_000);
        f.pool.supply(&lp, &f.asset, &1_000_000);

        f.pool.borrow_raw(&f.admin, &borrower, &f.asset, &100_000);
        let first = f.pool.debt_of(&borrower, &f.asset);
        f.env
            .ledger()
            .set_sequence_number(f.env.ledger().sequence() + 50_000);
        f.pool.borrow_raw(&f.admin, &borrower, &f.asset, &50_000);
        let after = f.pool.debt_of(&borrower, &f.asset);
        assert!(
            after >= first + 50_000,
            "existing debt must be rebased, not dropped: first={first} after={after}"
        );
    }

    #[test]
    fn accounting_readding_asset_preserves_state() {
        let f = fixture();
        let user = Address::generate(&f.env);
        fund(&f, &user, 1_000);
        f.pool.supply(&user, &f.asset, &1_000);
        f.pool.add_asset(&AssetConfig {
            asset: f.asset.clone(),
            collateral_vault: f.vault_id.clone(),
            oracle: f.oracle_id.clone(),
            ltoken: Address::generate(&f.env),
            token_address: f.token_addr.clone(),
            base_rate_bps: 100,
            slope1_bps: 500,
            slope2_bps: 5_000,
            kink_bps: 8_000,
            reserve_factor_bps: 1_000,
            ltv_bps: 7_500,
        });
        assert_eq!(f.pool.total_deposit(&f.asset), 1_000);
        assert_eq!(f.pool.deposit_shares_of(&user, &f.asset), 1_000);
    }

    #[test]
    fn accounting_reserve_can_be_withdrawn_by_admin() {
        let f = fixture();
        let lp = Address::generate(&f.env);
        let borrower = Address::generate(&f.env);
        fund(&f, &lp, 1_000_000);
        f.pool.supply(&lp, &f.asset, &1_000_000);
        f.pool.borrow_raw(&f.admin, &borrower, &f.asset, &500_000);
        f.env
            .ledger()
            .set_sequence_number(f.env.ledger().sequence() + 200_000);
        let third = Address::generate(&f.env);
        fund(&f, &third, 1);
        f.pool.supply(&third, &f.asset, &1);

        let reserve = f.pool.reserve(&f.asset);
        assert!(reserve > 0);
        let treasury = Address::generate(&f.env);
        f.pool.withdraw_reserve(&f.asset, &treasury, &reserve);
        assert_eq!(f.token.balance(&treasury), reserve);
        assert_eq!(f.pool.reserve(&f.asset), 0);
    }

    // ──────────────────────── RISK CHECKS ────────────────────────

    #[test]
    fn risk_borrow_requires_collateral_and_enforces_ltv() {
        let f = fixture();
        let lp = Address::generate(&f.env);
        let user = Address::generate(&f.env);
        fund(&f, &lp, 1_000_000);
        f.pool.supply(&lp, &f.asset, &1_000_000);
        fund(&f, &user, 1_000);
        f.pool.supply_collateral(&user, &f.asset, &1_000);

        // 75% LTV: 750 is allowed, 751 is not.
        f.pool.borrow(&user, &f.asset, &750);
        let over = f.pool.try_borrow(&user, &f.asset, &1);
        assert!(over.is_err(), "borrow above LTV must revert");
    }

    #[test]
    fn risk_withdraw_collateral_blocks_unhealthy_position() {
        let f = fixture();
        let lp = Address::generate(&f.env);
        let user = Address::generate(&f.env);
        fund(&f, &lp, 1_000_000);
        f.pool.supply(&lp, &f.asset, &1_000_000);
        fund(&f, &user, 1_000);
        f.pool.supply_collateral(&user, &f.asset, &1_000);
        f.pool.borrow(&user, &f.asset, &750);

        // Withdrawing 251 leaves 749 of collateral against 750 debt.
        let out = f.pool.try_withdraw_collateral(&user, &f.asset, &251);
        assert!(out.is_err(), "withdrawal breaching LTV must revert");
    }

    #[test]
    fn risk_multi_asset_debt_blocks_single_asset_withdraw_and_borrow() {
        let f = fixture();
        let lp = Address::generate(&f.env);
        let user = Address::generate(&f.env);

        // Configure a second asset (USDC) with its own oracle feed and token.
        let token_admin = Address::generate(&f.env);
        let token2_addr = f
            .env
            .register_stellar_asset_contract_v2(token_admin)
            .address();
        let sac2 = token::StellarAssetClient::new(&f.env, &token2_addr);
        let asset2 = Symbol::new(&f.env, "USDC");
        f.vault.set_token_address(&asset2, &token2_addr);
        let oracle = oracle::OracleClient::new(&f.env, &f.oracle_id);
        oracle.add_publisher(&f.admin);
        oracle.set_asset_config(&asset2, &300u64, &1u32);
        oracle.set_price(&f.admin, &asset2, &10_000_000i128);
        f.pool.add_asset(&AssetConfig {
            asset: asset2.clone(),
            collateral_vault: f.vault_id.clone(),
            oracle: f.oracle_id.clone(),
            ltoken: Address::generate(&f.env),
            token_address: token2_addr.clone(),
            base_rate_bps: 0,
            slope1_bps: 500,
            slope2_bps: 5_000,
            kink_bps: 8_000,
            reserve_factor_bps: 1_000,
            ltv_bps: 7_500,
        });

        // Fund pool liquidity in both assets.
        fund(&f, &lp, 1_000_000);
        f.pool.supply(&lp, &f.asset, &1_000_000);
        sac2.mint(&lp, &1_000_000);
        f.pool.supply(&lp, &asset2, &1_000_000);

        // 1,000 XLM collateral -> 750 XLM borrowing power/borrow.
        fund(&f, &user, 1_000);
        f.pool.supply_collateral(&user, &f.asset, &1_000);
        f.pool.borrow(&user, &f.asset, &750);
        // Post 1,000 USDC collateral -> +750 power, borrow 750 USDC.
        sac2.mint(&user, &1_000);
        f.pool.supply_collateral(&user, &asset2, &1_000);
        f.pool.borrow(&user, &asset2, &750);

        // Aggregate debt (1,500) now equals aggregate borrowing power (1,500).
        // Borrowing one more unit of *either* asset must fail even though the
        // borrowed asset's own collateral is untouched.
        assert!(f.pool.try_borrow(&user, &asset2, &1).is_err());
        assert!(f.pool.try_borrow(&user, &f.asset, &1).is_err());

        // Withdrawing one unit of collateral in XLM or USDC leaves aggregate
        // power below aggregate debt and must also fail.
        assert!(f.pool.try_withdraw_collateral(&user, &f.asset, &1).is_err());
        assert!(f.pool.try_withdraw_collateral(&user, &asset2, &1).is_err());
    }

    #[test]
    fn risk_multi_asset_collateral_supports_partial_withdraw() {
        let f = fixture();
        let lp = Address::generate(&f.env);
        let user = Address::generate(&f.env);

        let token_admin = Address::generate(&f.env);
        let token2_addr = f
            .env
            .register_stellar_asset_contract_v2(token_admin)
            .address();
        let sac2 = token::StellarAssetClient::new(&f.env, &token2_addr);
        let asset2 = Symbol::new(&f.env, "USDC");
        f.vault.set_token_address(&asset2, &token2_addr);
        let oracle = oracle::OracleClient::new(&f.env, &f.oracle_id);
        oracle.add_publisher(&f.admin);
        oracle.set_asset_config(&asset2, &300u64, &1u32);
        oracle.set_price(&f.admin, &asset2, &10_000_000i128);
        f.pool.add_asset(&AssetConfig {
            asset: asset2.clone(),
            collateral_vault: f.vault_id.clone(),
            oracle: f.oracle_id.clone(),
            ltoken: Address::generate(&f.env),
            token_address: token2_addr.clone(),
            base_rate_bps: 0,
            slope1_bps: 500,
            slope2_bps: 5_000,
            kink_bps: 8_000,
            reserve_factor_bps: 1_000,
            ltv_bps: 7_500,
        });

        fund(&f, &lp, 1_000_000);
        f.pool.supply(&lp, &f.asset, &1_000_000);
        sac2.mint(&lp, &1_000_000);
        f.pool.supply(&lp, &asset2, &1_000_000);

        // 1,000 XLM + 1,000 USDC collateral (1,500 aggregate power), 750 XLM debt.
        fund(&f, &user, 1_000);
        f.pool.supply_collateral(&user, &f.asset, &1_000);
        sac2.mint(&user, &1_000);
        f.pool.supply_collateral(&user, &asset2, &1_000);
        f.pool.borrow(&user, &f.asset, &750);

        // Withdrawing 750 XLM leaves 250 XLM (187.5 power) + USDC (750 power)
        // = 937.5 aggregate power, which still covers the 750 debt even though
        // the remaining XLM alone would not.
        f.pool.withdraw_collateral(&user, &f.asset, &750);
        assert_eq!(f.pool.collateral_of(&user, &f.asset), 250);
        // A further 251 XLM would drop power to 749.25 < 750 debt.
        assert!(f
            .pool
            .try_withdraw_collateral(&user, &f.asset, &251)
            .is_err());
    }

    #[test]
    #[should_panic(expected = "health factor too low")]
    fn risk_borrow_without_collateral_reverts() {
        let f = fixture();
        let lp = Address::generate(&f.env);
        let user = Address::generate(&f.env);
        fund(&f, &lp, 1_000_000);
        f.pool.supply(&lp, &f.asset, &1_000_000);
        f.pool.borrow(&user, &f.asset, &1);
    }

    // ──────────────────────── PAUSE ────────────────────────

    #[test]
    fn pause_blocks_state_changes_and_unpause_restores() {
        let f = fixture();
        let user = Address::generate(&f.env);
        fund(&f, &user, 2_000);
        f.pool.set_paused(&true);
        assert!(f.pool.is_paused());
        assert!(f.pool.try_supply(&user, &f.asset, &1_000).is_err());
        f.pool.set_paused(&false);
        assert!(!f.pool.is_paused());
        f.pool.supply(&user, &f.asset, &1_000);
        assert_eq!(f.pool.deposit_shares_of(&user, &f.asset), 1_000);
    }
}
