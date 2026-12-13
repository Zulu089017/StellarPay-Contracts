//! # Collateral Vault
//!
//! Custody of posted collateral. Authorized operators (the lending pool and
//! the lending controller) deposit and withdraw on behalf of users; the
//! liquidation contract may seize collateral from an underwater borrower.
//!
//! This contract is the single source of truth for collateral balances. It
//! always moves real tokens — there is no "accounting-only" mode. If a token
//! address has not been configured for an asset, every movement reverts rather
//! than silently skipping the transfer.

#![no_std]

use soroban_sdk::{
    contract, contractevent, contractimpl, contracttype, token, Address, Env, Symbol,
};

#[contracttype]
#[derive(Clone)]
pub enum DataKey {
    Admin,
    /// address authorized to move funds
    Operator(Address),
    /// (user, asset) => amount
    Position(Address, Symbol),
    /// asset => total
    TotalByAsset(Symbol),
    /// asset => liquidation threshold in bps (e.g. 8500 = 85%)
    LiqThreshold(Symbol),
    /// asset => token contract address
    TokenAddress(Symbol),
}

// ──────────────────────── Events ────────────────────────

#[contractevent(data_format = "vec")]
pub struct Deposited {
    user: Address,
    asset: Symbol,
    amount: i128,
}

#[contractevent(data_format = "vec")]
pub struct Withdrawn {
    user: Address,
    asset: Symbol,
    amount: i128,
}

#[contractevent(data_format = "vec")]
pub struct Seized {
    from: Address,
    to: Address,
    asset: Symbol,
    amount: i128,
}

#[contract]
pub struct CollateralVault;

#[contractimpl]
impl CollateralVault {
    pub fn initialize(env: Env, admin: Address) {
        if env.storage().instance().has(&DataKey::Admin) {
            panic!("already initialized");
        }
        admin.require_auth();
        env.storage().instance().set(&DataKey::Admin, &admin);
    }

    pub fn add_operator(env: Env, op: Address) {
        Self::require_admin(&env);
        env.storage()
            .persistent()
            .set(&DataKey::Operator(op), &true);
    }

    pub fn remove_operator(env: Env, op: Address) {
        Self::require_admin(&env);
        env.storage().persistent().remove(&DataKey::Operator(op));
    }

    pub fn set_liq_threshold(env: Env, asset: Symbol, bps: u32) {
        Self::require_admin(&env);
        if bps > 10_000 {
            panic!("bps > 100%");
        }
        env.storage()
            .persistent()
            .set(&DataKey::LiqThreshold(asset), &bps);
    }

    pub fn set_token_address(env: Env, asset: Symbol, token_address: Address) {
        Self::require_admin(&env);
        env.storage()
            .persistent()
            .set(&DataKey::TokenAddress(asset), &token_address);
    }

    /// Operator deposits `amount` of `asset` on behalf of `user` as collateral.
    /// Tokens move from `user` to this contract.
    pub fn deposit(env: Env, op: Address, user: Address, asset: Symbol, amount: i128) {
        Self::require_operator(&env, &op);
        // The tokens come from `user`; require their authorization explicitly
        // so the nested SAC transfer is covered by the root invocation.
        user.require_auth();
        if amount <= 0 {
            panic!("amount must be positive");
        }
        let token_client = Self::token(&env, &asset);
        token_client.transfer(&user, env.current_contract_address(), &amount);

        let pos_key = DataKey::Position(user.clone(), asset.clone());
        let pos: i128 = env.storage().persistent().get(&pos_key).unwrap_or(0);
        env.storage()
            .persistent()
            .set(&pos_key, &pos.checked_add(amount).expect("overflow"));

        let total_key = DataKey::TotalByAsset(asset.clone());
        let total: i128 = env.storage().persistent().get(&total_key).unwrap_or(0);
        env.storage()
            .persistent()
            .set(&total_key, &total.checked_add(amount).expect("overflow"));

        Deposited {
            user,
            asset,
            amount,
        }
        .publish(&env);
    }

    /// Withdraw collateral to `user`.
    pub fn withdraw(env: Env, op: Address, user: Address, asset: Symbol, amount: i128) {
        Self::require_operator(&env, &op);
        if amount <= 0 {
            panic!("amount must be positive");
        }

        let pos_key = DataKey::Position(user.clone(), asset.clone());
        let pos: i128 = env.storage().persistent().get(&pos_key).unwrap_or(0);
        if pos < amount {
            panic!("insufficient collateral");
        }

        let token_client = Self::token(&env, &asset);
        token_client.transfer(&env.current_contract_address(), &user, &amount);

        env.storage().persistent().set(&pos_key, &(pos - amount));

        let total_key = DataKey::TotalByAsset(asset.clone());
        let total: i128 = env.storage().persistent().get(&total_key).unwrap_or(0);
        env.storage()
            .persistent()
            .set(&total_key, &(total - amount));

        Withdrawn {
            user,
            asset,
            amount,
        }
        .publish(&env);
    }

    /// Seize collateral from an underwater borrower and credit it to `to`.
    /// The tokens stay inside this contract; only the ownership moves, so
    /// `TotalByAsset` is unchanged.
    pub fn seize(env: Env, op: Address, from: Address, to: Address, asset: Symbol, amount: i128) {
        Self::require_operator(&env, &op);
        if amount <= 0 {
            panic!("amount must be positive");
        }

        let pos_key = DataKey::Position(from.clone(), asset.clone());
        let pos: i128 = env.storage().persistent().get(&pos_key).unwrap_or(0);
        if pos < amount {
            panic!("insufficient collateral to seize");
        }

        env.storage().persistent().set(&pos_key, &(pos - amount));

        let recv_key = DataKey::Position(to.clone(), asset.clone());
        let recv: i128 = env.storage().persistent().get(&recv_key).unwrap_or(0);
        env.storage()
            .persistent()
            .set(&recv_key, &recv.checked_add(amount).expect("overflow"));

        Seized {
            from,
            to,
            asset,
            amount,
        }
        .publish(&env);
    }

    // ──────────────────────────── Views ────────────────────────────

    pub fn position(env: Env, user: Address, asset: Symbol) -> i128 {
        env.storage()
            .persistent()
            .get(&DataKey::Position(user, asset))
            .unwrap_or(0)
    }

    pub fn total_by_asset(env: Env, asset: Symbol) -> i128 {
        env.storage()
            .persistent()
            .get(&DataKey::TotalByAsset(asset))
            .unwrap_or(0)
    }

    pub fn liq_threshold_bps(env: Env, asset: Symbol) -> u32 {
        env.storage()
            .persistent()
            .get(&DataKey::LiqThreshold(asset))
            .unwrap_or(8_500) // default 85%
    }

    pub fn is_operator(env: Env, op: Address) -> bool {
        env.storage()
            .persistent()
            .get(&DataKey::Operator(op))
            .unwrap_or(false)
    }

    /// Liquid token balance backing an asset's positions.
    pub fn token_balance(env: Env, asset: Symbol) -> i128 {
        Self::token(&env, &asset).balance(&env.current_contract_address())
    }

    // ──────────────────────────── Internals ────────────────────────────

    fn token<'a>(env: &'a Env, asset: &Symbol) -> token::Client<'a> {
        let addr: Address = env
            .storage()
            .persistent()
            .get(&DataKey::TokenAddress(asset.clone()))
            .expect("token address not configured");
        token::Client::new(env, &addr)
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
        op.require_auth();
        let ok: bool = env
            .storage()
            .persistent()
            .get(&DataKey::Operator(op.clone()))
            .unwrap_or(false);
        if !ok {
            panic!("not an operator");
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(non_snake_case)]
    use super::*;
    use soroban_sdk::testutils::Address as _;
    use soroban_sdk::token;

    struct Fixture<'a> {
        env: Env,
        vault: CollateralVaultClient<'a>,
        vault_id: Address,
        token: token::Client<'a>,
        sac: token::StellarAssetClient<'a>,
        op: Address,
        asset: Symbol,
    }

    fn fixture() -> Fixture<'static> {
        let env = Env::default();
        env.mock_all_auths();
        let admin = Address::generate(&env);
        let op = Address::generate(&env);
        let token_admin = Address::generate(&env);
        let token_addr = env
            .register_stellar_asset_contract_v2(token_admin)
            .address();
        let token = token::Client::new(&env, &token_addr);
        let sac = token::StellarAssetClient::new(&env, &token_addr);

        let vault_id = env.register(CollateralVault {}, ());
        let vault = CollateralVaultClient::new(&env, &vault_id);
        vault.initialize(&admin);
        vault.add_operator(&op);
        let asset = Symbol::new(&env, "XLM");
        vault.set_token_address(&asset, &token_addr);

        Fixture {
            env,
            vault,
            vault_id,
            token,
            sac,
            op,
            asset,
        }
    }

    #[test]
    fn deposit_and_withdraw_move_real_tokens() {
        let f = fixture();
        let user = Address::generate(&f.env);
        f.sac.mint(&user, &1_000);

        f.vault.deposit(&f.op, &user, &f.asset, &1_000);
        assert_eq!(f.token.balance(&user), 0);
        assert_eq!(f.token.balance(&f.vault_id), 1_000);
        assert_eq!(f.vault.position(&user, &f.asset), 1_000);

        f.vault.withdraw(&f.op, &user, &f.asset, &400);
        assert_eq!(f.token.balance(&user), 400);
        assert_eq!(f.token.balance(&f.vault_id), 600);
        assert_eq!(f.vault.position(&user, &f.asset), 600);
        assert_eq!(f.vault.total_by_asset(&f.asset), 600);
    }

    #[test]
    fn seize_moves_ownership_without_changing_total() {
        let f = fixture();
        let a = Address::generate(&f.env);
        let b = Address::generate(&f.env);
        f.sac.mint(&a, &1_000);
        f.vault.deposit(&f.op, &a, &f.asset, &1_000);

        f.vault.seize(&f.op, &a, &b, &f.asset, &300);
        assert_eq!(f.vault.position(&a, &f.asset), 700);
        assert_eq!(f.vault.position(&b, &f.asset), 300);
        assert_eq!(f.vault.total_by_asset(&f.asset), 1_000);
        assert_eq!(f.token.balance(&f.vault_id), 1_000);
    }

    #[test]
    #[should_panic(expected = "insufficient collateral")]
    fn withdraw_rejects_overdraw() {
        let f = fixture();
        let user = Address::generate(&f.env);
        f.sac.mint(&user, &100);
        f.vault.deposit(&f.op, &user, &f.asset, &100);
        f.vault.withdraw(&f.op, &user, &f.asset, &101);
    }

    #[test]
    #[should_panic(expected = "not an operator")]
    fn non_operator_cannot_deposit() {
        let f = fixture();
        let stranger_op = Address::generate(&f.env);
        let user = Address::generate(&f.env);
        f.sac.mint(&user, &100);
        f.vault.deposit(&stranger_op, &user, &f.asset, &100);
    }

    #[test]
    #[should_panic(expected = "bps > 100%")]
    fn liq_threshold_bps_bounded() {
        let f = fixture();
        f.vault.set_liq_threshold(&f.asset, &10_001u32);
    }

    #[test]
    #[should_panic(expected = "token address not configured")]
    fn unconfigured_token_reverts_instead_of_skipping() {
        let f = fixture();
        let user = Address::generate(&f.env);
        let other = Symbol::new(&f.env, "OTHER");
        f.vault.deposit(&f.op, &user, &other, &100);
    }

    #[test]
    fn total_equals_sum_of_positions() {
        let f = fixture();
        let a = Address::generate(&f.env);
        let b = Address::generate(&f.env);
        f.sac.mint(&a, &400);
        f.sac.mint(&b, &600);
        f.vault.deposit(&f.op, &a, &f.asset, &400);
        f.vault.deposit(&f.op, &b, &f.asset, &600);
        let total = f.vault.total_by_asset(&f.asset);
        let sum = f.vault.position(&a, &f.asset) + f.vault.position(&b, &f.asset);
        assert_eq!(total, sum);
    }
}
