//! Host verification for two-leg inventory routes with no retained bridge tokens.
use crate::venue::{
    SeatResult,
    amm::{Direction, ExecutionGuard, Mode, Pool, Program, SwapOrder},
};
use mtx_core::inventory_cycle::{Policy, Side};
use mtx_kit::chain::TransactionPlan;
use solana_pubkey::Pubkey;
use solana_transaction::Instruction;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Instant,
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
    bridge: Pubkey,
    pools: [Pubkey; 2],
    strategy: String,
    risk: Arc<Mutex<super::risk::Authority>>,
    quotes: Mutex<VecDeque<Quote>>,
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
        bridge: Pubkey,
        pools: &[Pool],
        strategy: String,
        risk: Arc<Mutex<super::risk::Authority>>,
    ) -> Result<Arc<Self>, String> {
        validate_pools(pools, &policy, bridge)?;
        Ok(Arc::new(Self {
            policy,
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
            Program::Whirlpool => {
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
        risk.register_inventory_cycle(&self.strategy, self.policy.clone())?;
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
    use super::*;
    use crate::venue::amm::Token;
    use mtx_core::{
        Asset,
        mandate::{MarketKind, MarketRef},
    };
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
        let quotes: VecDeque<_> = pools
            .into_iter()
            .enumerate()
            .map(|(index, pool)| {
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
                        mode: if index == 0 {
                            Mode::ExactOut
                        } else {
                            Mode::ExactIn
                        },
                        amount: 20,
                        other_amount_threshold: if index == 0 { 100 } else { 3 },
                    },
                    instructions: vec![instruction; 3],
                    started: Instant::now(),
                }
            })
            .collect();
        let plan = TransactionPlan {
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
