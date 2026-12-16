//! Host verification for two-leg inventory routes with no retained bridge tokens.
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Instant,
};

use mtx_core::inventory_cycle::{Policy, Side};
use mtx_kit::chain::TransactionPlan;
use solana_pubkey::Pubkey;
use solana_transaction::Instruction;

use crate::venue::{
    SeatResult,
    amm::{Direction, ExecutionGuard, Mode, Pool, Program, SwapOrder},
};

/// Two recent two-leg plans cover one retry without an unbounded quote queue.
const QUOTES_MAX: usize = 4;
struct Quote {
    pool: Pool,
    order: SwapOrder,
    instructions: Vec<Instruction>,
    started: Instant,
}
pub struct Guard {
    policy: Policy,
    opening: Option<mtx_core::inventory_cycle::OpeningPosition>,
    bridge: Pubkey,
    pools: [Pubkey; 2],
    strategy: String,
    risk: Arc<Mutex<super::risk::Authority>>,
    quotes: Mutex<VecDeque<Quote>>,
}

/// Scoped local position reads for the guest. No RPC request or wallet selector
/// is accepted; the runtime binds this instance to one strategy's authority.
pub struct PositionReads {
    pub inner: Box<dyn crate::host::Reads>,
    pub risk: Arc<Mutex<super::risk::Authority>>,
    pub wallet: Pubkey,
    pub strategy: String,
    pub context_path: Option<std::path::PathBuf>,
}

#[async_trait::async_trait]
impl crate::host::Reads for PositionReads {
    async fn rpc(
        &mut self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        if method == "mtxStrategyContext" {
            if params != serde_json::json!([]) {
                return Err("strategy context takes no parameters".into());
            }
            let path = self
                .context_path
                .clone()
                .ok_or("operator context is not configured")?;
            let context = tokio::task::spawn_blocking(move || super::operator_context::read(&path))
                .await
                .map_err(|_| "context reader failed")??;
            let risk = self.risk.lock().expect("risk poisoned");
            let position = risk.inventory_cycle(self.wallet)?.status();
            context.validate(
                &self.strategy,
                self.wallet.to_bytes(),
                position.sequence,
                super::roundtrip::now_ms()?,
            )?;
            return Ok(context.payload);
        }
        if method != "mtxInventoryPosition" {
            return self.inner.rpc(method, params).await;
        }
        if params != serde_json::json!([]) {
            return Err("inventory position read takes no parameters".into());
        }
        let risk = self.risk.lock().expect("risk poisoned");
        let position = risk.inventory_cycle(self.wallet)?.status();
        let now_ms = super::roundtrip::now_ms()?;
        let available = risk.inventory_balance(
            self.wallet,
            Pubkey::new_from_array(position.policy.settlement_mint),
            now_ms,
        );
        // One bounded checkpoint is copied for a strategy evaluation, never on
        // the transaction admission path. Failed evidence is not a zero balance.
        Ok(serde_json::json!({"position": position, "now_ms": now_ms,
            "registered_ms": risk.inventory_registered_ms(self.wallet)?,
            "available_settlement_units": available.as_ref().ok(),
            "funding_error": available.err()}))
    }

    async fn accounts(
        &mut self,
        keys: &[Pubkey],
        read_at: &[u64],
        min_context_slot: u64,
    ) -> Result<mtx_kit::AccountReads, String> {
        self.inner.accounts(keys, read_at, min_context_slot).await
    }
}

/// Reject ambiguous profiles and mandate/setup mismatches before starting a bot.
pub fn validate_spec(spec: &mtx_core::control::AddStrategy) -> Result<(), String> {
    let pools = spec.pools.as_ref().ok_or("inventory pools missing")?;
    let profile = pools
        .inventory
        .as_ref()
        .ok_or("inventory profile missing")?;
    profile
        .cycle
        .validate()
        .map_err(|error| error.to_string())?;
    if pools.roundtrip.is_some() || pools.venues.len() != 2 || profile.lookup_tables.len() > 4 {
        return Err(
            "inventory requires one profile, two pools and at most four lookup tables".into(),
        );
    }
    // The current wallet valuation uses this concrete reference pair. Wider
    // settlement assets need an independent valuation adapter before admission.
    if profile.cycle.settlement_mint != mtx_kit::protocols::USDC_MINT.to_bytes()
        || profile.bridge_mint != super::roundtrip::WRAPPED_SOL_MINT.to_bytes()
        || profile.cycle.inventory_mint == profile.bridge_mint
    {
        return Err("inventory hosting requires USDC settlement and WSOL bridge".into());
    }
    let setup = spec
        .mandate
        .setup
        .as_ref()
        .ok_or("inventory deployment requires setup")?;
    setup.validate()?;
    let settlement = mtx_kit::protocols::USDC_MINT.to_string();
    let bridge = super::roundtrip::WRAPPED_SOL_MINT.to_string();
    if setup.funding_mint != settlement
        || !setup.targets.iter().any(|target| {
            target.mint == settlement && target.atoms >= profile.cycle.buy_input_units_max
        })
        || !setup.targets.iter().any(|target| target.mint == bridge)
        || !setup.targets.iter().any(|target| {
            target.mint == Pubkey::new_from_array(profile.cycle.inventory_mint).to_string()
                && target.atoms == 0
        })
    {
        return Err(
            "inventory setup must fund its settlement ceiling and bridge, without buying inventory"
                .into(),
        );
    }
    if spec
        .mandate
        .limits
        .max_drawdown_usd
        .is_none_or(|limit| !limit.is_finite() || limit <= 0.0)
    {
        return Err("inventory hosting requires a finite positive drawdown limit".into());
    }
    Ok(())
}

/// Resolve the three declared mints in one startup request, never per slot.
pub async fn mint_programs(
    chain: &dyn mtx_kit::chain::ChainClient,
    profile: &mtx_core::control::InventoryProfile,
) -> Result<std::collections::BTreeMap<Pubkey, Pubkey>, String> {
    let mints = [
        profile.cycle.inventory_mint,
        profile.cycle.settlement_mint,
        profile.bridge_mint,
    ]
    .map(Pubkey::new_from_array);
    if mints[0] == mints[1] || mints[0] == mints[2] || mints[1] == mints[2] {
        return Err("inventory profile assets must be distinct".into());
    }
    let accounts = chain
        .get_multiple_accounts(&mints)
        .await
        .map_err(|error| error.to_string())?;
    if accounts.len() != mints.len() {
        return Err("inventory mint response incomplete".into());
    }
    let mut programs = std::collections::BTreeMap::new();
    for (mint, account) in mints.into_iter().zip(accounts) {
        let account = account.ok_or("inventory mint missing")?;
        let decoded = mtx_kit::token::Mint::decode(&account.owner, &account.data)
            .map_err(|error| error.to_string())?;
        if decoded.paused || decoded.frozen_by_default {
            return Err("inventory mint is paused or frozen by default".into());
        }
        programs.insert(mint, account.owner);
    }
    assert_eq!(programs.len(), 3, "profile assets are distinct");
    Ok(programs)
}

pub fn validate_pools(pools: &[Pool], policy: &Policy, bridge: Pubkey) -> Result<(), String> {
    policy.validate().map_err(|error| error.to_string())?;
    let inventory = Pubkey::new_from_array(policy.inventory_mint);
    let settlement = Pubkey::new_from_array(policy.settlement_mint);
    if pools.len() != 2
        || pools[0].address == pools[1].address
        || bridge == inventory
        || bridge == settlement
    {
        return Err("inventory route requires two distinct pools and three distinct assets".into());
    }
    let has_pair = |pool: &Pool, left: Pubkey, right: Pubkey| {
        (pool.base.mint == left && pool.quote.mint == right)
            || (pool.base.mint == right && pool.quote.mint == left)
    };
    let inventory_pool = pools
        .iter()
        .find(|pool| has_pair(pool, inventory, bridge))
        .ok_or("inventory bridge pool missing")?;
    let settlement_pool = pools
        .iter()
        .find(|pool| has_pair(pool, settlement, bridge))
        .ok_or("settlement bridge pool missing")?;
    // These adapters enforce full exact-input fills, preserving zero bridge delta.
    if inventory_pool.program != Program::MeteoraDammV2
        || settlement_pool.program != Program::RaydiumClmm
    {
        return Err(
            "inventory route requires Meteora inventory and Raydium settlement pools".into(),
        );
    }
    Ok(())
}

impl Guard {
    pub fn new(
        policy: Policy,
        opening: Option<mtx_core::inventory_cycle::OpeningPosition>,
        bridge: Pubkey,
        pools: &[Pool],
        strategy: String,
        risk: Arc<Mutex<super::risk::Authority>>,
    ) -> Result<Arc<Self>, String> {
        validate_pools(pools, &policy, bridge)?;
        Ok(Arc::new(Self {
            policy,
            opening,
            bridge,
            pools: [pools[0].address, pools[1].address],
            strategy,
            risk,
            quotes: Mutex::new(VecDeque::with_capacity(QUOTES_MAX)),
        }))
    }
}

impl ExecutionGuard for Guard {
    fn observed(
        &self,
        pool: &Pool,
        order: SwapOrder,
        // The order's threshold already bounds an inventory swap.
        _quoted: &crate::venue::amm::Quoted,
        instructions: &[Instruction],
        started: Instant,
    ) -> SeatResult {
        if !self.pools.contains(&pool.address) || instructions.len() != 3 {
            return Err("inventory quote outside declared route".into());
        }
        let instruction = &instructions[2];
        let wallet = Pubkey::new_from_array(self.policy.wallet);
        let mut signers = instruction
            .accounts
            .iter()
            .filter(|account| account.is_signer);
        if signers.next().map(|account| account.pubkey) != Some(wallet) || signers.next().is_some()
        {
            return Err("inventory quote signer differs from allocated wallet".into());
        }
        if instruction.program_id != pool.program.id() {
            return Err("inventory swap program mismatch".into());
        }
        match pool.program {
            Program::RaydiumClmm => {
                if instruction.data.get(24..40) != Some(&[0_u8; 16][..]) {
                    return Err("inventory route forbids partial price-limited fills".into());
                }
            }
            Program::MeteoraDammV2 => {
                let mode = match order.mode {
                    Mode::ExactIn => 0,
                    Mode::ExactOut => 2,
                };
                if instruction.data.len() != 25 || instruction.data[24] != mode {
                    return Err("inventory Meteora mode mismatch".into());
                }
            }
            // An exact-quote-in PumpSwap buy may spend a few atoms under
            // its input, which full-input enforcement doesn't allow yet.
            Program::Whirlpool | Program::PumpSwap | Program::MeteoraDlmm => {
                return Err("inventory route requires full-input enforcement".into());
            }
        }
        let mut quotes = self.quotes.lock().expect("inventory quotes poisoned");
        if quotes.len() == QUOTES_MAX {
            quotes.pop_front();
        }
        quotes.push_back(Quote {
            pool: pool.clone(),
            order,
            instructions: instructions.to_vec(),
            started,
        });
        assert!(quotes.len() <= QUOTES_MAX);
        Ok(())
    }
    fn authorize(&self, plan: &TransactionPlan) -> SeatResult<TransactionPlan> {
        let quotes = self.quotes.lock().expect("inventory quotes poisoned");
        let (authorized, side, input, output, age) =
            verify(plan, &quotes, &self.policy, self.bridge)?;
        let wallet = Pubkey::new_from_array(self.policy.wallet);
        let now = super::roundtrip::now_ms()?;
        let mut risk = self.risk.lock().expect("risk authority poisoned");
        // Setup must settle before this first route. Registration then permanently
        // binds ordinary sends to inventory admission, including after restart.
        risk.register_inventory_position(&self.strategy, self.policy.clone(), self.opening)?;
        risk.stage_inventory_plan(
            wallet,
            &self.strategy,
            super::risk::InventoryPlan {
                plan: authorized.clone(),
                side,
                input_units_max: input,
                output_units_min: output,
                quoted_ms: now
                    .checked_sub(age)
                    .ok_or("inventory quote clock mismatch")?,
            },
        )?;
        Ok(authorized)
    }
}

fn verify(
    plan: &TransactionPlan,
    quotes: &VecDeque<Quote>,
    policy: &Policy,
    bridge: Pubkey,
) -> SeatResult<(TransactionPlan, Side, u64, u64, u64)> {
    if plan.instructions.len() != 6 || plan.lookup_tables.len() > 4 {
        return Err("inventory route requires two complete atomic legs".into());
    }
    let find = |instructions: &[Instruction]| {
        quotes
            .iter()
            .rev()
            .find(|quote| quote.instructions == instructions)
            .ok_or("inventory route lacks host quote")
    };
    let first = find(&plan.instructions[..3])?;
    let second = find(&plan.instructions[3..])?;
    let assets = |quote: &Quote| match quote.order.direction {
        Direction::BaseIn => (quote.pool.base.mint, quote.pool.quote.mint),
        Direction::QuoteIn => (quote.pool.quote.mint, quote.pool.base.mint),
    };
    let (input, intermediate) = assets(first);
    let (next, output) = assets(second);
    let side = if input == Pubkey::new_from_array(policy.settlement_mint)
        && output == Pubkey::new_from_array(policy.inventory_mint)
    {
        Side::Buy
    } else if input == Pubkey::new_from_array(policy.inventory_mint)
        && output == Pubkey::new_from_array(policy.settlement_mint)
    {
        Side::Sell
    } else {
        return Err("inventory route endpoints differ from policy".into());
    };
    if first.pool.address == second.pool.address
        || intermediate != bridge
        || next != bridge
        || first.order.mode != Mode::ExactOut
        || second.order.mode != Mode::ExactIn
        || first.order.amount == 0
        || first.order.amount != second.order.amount
        || first.order.other_amount_threshold == 0
        || second.order.other_amount_threshold == 0
    {
        return Err("inventory route cannot retain intermediate exposure".into());
    }
    let age = u64::try_from(
        first
            .started
            .elapsed()
            .max(second.started.elapsed())
            .as_millis(),
    )
    .map_err(|_| "inventory quote age overflow")?;
    if age > policy.quote_age_ms_max {
        return Err("inventory route quote stale".into());
    }
    let mut authorized = plan.clone();
    authorized.instructions = vec![plan.instructions[2].clone(), plan.instructions[5].clone()];
    assert_eq!(authorized.instructions.len(), 2);
    Ok((
        authorized,
        side,
        first.order.other_amount_threshold,
        second.order.other_amount_threshold,
        age,
    ))
}

#[cfg(test)]
mod tests {
    use mtx_core::{
        Asset,
        mandate::{MarketKind, MarketRef},
    };

    use super::*;
    use crate::venue::amm::Token;
    fn policy() -> Policy {
        Policy {
            wallet: [1; 32],
            inventory_mint: [2; 32],
            settlement_mint: [3; 32],
            buy_input_units_max: 100,
            buy_reserved_units_max: 300,
            buy_attempts_max: 3,
            quote_age_ms_max: 1000,
        }
    }
    fn token(mint: Pubkey) -> Token {
        Token {
            mint,
            token_program: mtx_kit::token::TOKEN_PROGRAM_ID,
            vault: Pubkey::new_unique(),
            asset: Asset::new(mint.to_string(), "T", 6).unwrap(),
        }
    }
    fn pool(program: Program, base: Pubkey, quote: Pubkey) -> Pool {
        let address = Pubkey::new_unique();
        Pool {
            address,
            program,
            base: token(base),
            quote: token(quote),
            instrument: MarketRef {
                venue: if program == Program::MeteoraDammV2 {
                    "meteora"
                } else {
                    "raydium"
                }
                .into(),
                kind: MarketKind::Amm,
                symbol: address.to_string(),
            },
        }
    }
    fn fixture(side: Side) -> (TransactionPlan, VecDeque<Quote>, Pubkey) {
        let policy = policy();
        let bridge = Pubkey::new_from_array([4; 32]);
        let inventory = pool(
            Program::MeteoraDammV2,
            Pubkey::new_from_array(policy.inventory_mint),
            bridge,
        );
        let settlement = pool(
            Program::RaydiumClmm,
            bridge,
            Pubkey::new_from_array(policy.settlement_mint),
        );
        validate_pools(&[inventory.clone(), settlement.clone()], &policy, bridge).unwrap();
        let (pools, direction) = match side {
            Side::Buy => ([settlement, inventory], Direction::QuoteIn),
            Side::Sell => ([inventory, settlement], Direction::BaseIn),
        };
        // Each hop's order mode and threshold, paired by type with its pool:
        // the first buys an exact amount out, the second sells all of it.
        let orders: [(Mode, u64); 2] = [(Mode::ExactOut, 100), (Mode::ExactIn, 3)];
        let quotes: VecDeque<_> = pools
            .into_iter()
            .zip(orders)
            .enumerate()
            .map(|(index, (pool, (mode, other_amount_threshold)))| {
                let mut data = vec![0; 41];
                data[0] = index as u8;
                let instruction = Instruction {
                    program_id: pool.program.id(),
                    accounts: vec![],
                    data,
                };
                Quote {
                    pool,
                    order: SwapOrder {
                        direction,
                        mode,
                        amount: 20,
                        other_amount_threshold,
                    },
                    instructions: vec![instruction; 3],
                    started: Instant::now(),
                }
            })
            .collect();
        let plan = TransactionPlan {
            inclusion: None,
            submission_context: None,
            labels: vec![],
            instructions: quotes
                .iter()
                .flat_map(|quote| quote.instructions.clone())
                .collect(),
            compute_unit_limit: 500_000,
            compute_unit_price: None,
            lookup_tables: vec![],
        };
        (plan, quotes, bridge)
    }
    #[test]
    fn both_directions_require_exact_bridge_consumption() {
        for side in [Side::Buy, Side::Sell] {
            let (plan, mut quotes, bridge) = fixture(side);
            let (authorized, actual, input, output, _) =
                verify(&plan, &quotes, &policy(), bridge).unwrap();
            assert_eq!(actual, side);
            assert_eq!((input, output), (100, 3));
            assert_eq!(authorized.instructions.len(), 2);
            quotes[1].order.amount = 19;
            assert!(verify(&plan, &quotes, &policy(), bridge).is_err());
            quotes[1].order.amount = 20;
            quotes[0].order.mode = Mode::ExactIn;
            assert!(verify(&plan, &quotes, &policy(), bridge).is_err());
        }
    }
    #[test]
    fn injected_stale_or_wrong_endpoint_routes_are_refused() {
        let (mut plan, mut quotes, bridge) = fixture(Side::Buy);
        plan.instructions[2].data[0] = 99;
        assert!(verify(&plan, &quotes, &policy(), bridge).is_err());
        plan.instructions[2] = quotes[0].instructions[2].clone();
        quotes[0].started = Instant::now() - std::time::Duration::from_secs(2);
        assert!(verify(&plan, &quotes, &policy(), bridge).is_err());
        quotes[0].started = Instant::now();
        assert!(verify(&plan, &quotes, &policy(), Pubkey::new_unique()).is_err());
        let mut changed = policy();
        changed.inventory_mint = [9; 32];
        assert!(verify(&plan, &quotes, &changed, bridge).is_err());
    }
}
