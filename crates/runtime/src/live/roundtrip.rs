//! Host-only authorization for two-swap, USDC-settled atomic routes.
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use mtx_core::roundtrip::{Bounds, Policy};
use mtx_kit::{chain::TransactionPlan, protocols::USDC_MINT, token::TOKEN_PROGRAM_ID};
use solana_pubkey::Pubkey;
use solana_transaction::Instruction;

use crate::venue::{
    SeatResult,
    amm::{Direction, ExecutionGuard, Mode, Pool, Program, SwapOrder},
};

pub const WRAPPED_SOL_MINT: Pubkey =
    solana_pubkey::pubkey!("So11111111111111111111111111111111111111112");
/// Retain at most two two-leg quote attempts, never a growing queue.
const QUOTES_MAX: usize = 4;

struct Quote {
    program: Program,
    pool: Pubkey,
    order: SwapOrder,
    instructions: Vec<Instruction>,
    started: Instant,
}

pub struct Guard {
    policy: Policy,
    pools: [Pubkey; 2],
    wallet: Pubkey,
    risk: Arc<Mutex<super::risk::Authority>>,
    quotes: Mutex<VecDeque<Quote>>,
    priority: Option<Arc<super::priority::Prices>>,
}

impl Guard {
    pub fn new(
        policy: Policy,
        pools: &[Pool],
        wallet: Pubkey,
        risk: Arc<Mutex<super::risk::Authority>>,
    ) -> Result<Arc<Self>, String> {
        Self::with_priority(policy, pools, wallet, risk, None)
    }

    pub fn with_priority(
        policy: Policy,
        pools: &[Pool],
        wallet: Pubkey,
        risk: Arc<Mutex<super::risk::Authority>>,
        priority: Option<Arc<super::priority::Prices>>,
    ) -> Result<Arc<Self>, String> {
        policy.validate()?;
        if let Some(priority) = &priority {
            priority.config.check_cost(policy.cost_atoms_max)?;
        }
        validate_pools(pools)?;
        risk.lock()
            .expect("risk poisoned")
            .serialize_wallet(wallet, policy.clone())?;
        Ok(Arc::new(Self {
            priority,
            policy,
            pools: [pools[0].address, pools[1].address],
            wallet,
            risk,
            quotes: Mutex::new(VecDeque::with_capacity(QUOTES_MAX)),
        }))
    }
}

/// This first profile has one settlement asset and no retained intermediate
/// exposure. Other mint pairs and token extensions require their own profile.
pub fn validate_pools(pools: &[Pool]) -> Result<(), String> {
    if pools.len() != 2 || pools[0].address == pools[1].address {
        return Err("live round trip requires two distinct pools".into());
    }
    for pool in pools {
        if pool.base.mint != WRAPPED_SOL_MINT || pool.quote.mint != USDC_MINT {
            return Err("live round trip requires WSOL/USDC pools in canonical order".into());
        }
        if pool.base.token_program != TOKEN_PROGRAM_ID
            || pool.quote.token_program != TOKEN_PROGRAM_ID
        {
            return Err("live round trip supports classic SPL Token only".into());
        }
    }
    Ok(())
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
            return Err("round trip quote outside configured pools or instruction shape".into());
        }
        // Both supported swap_v2 ABIs place the u128 price limit after
        // discriminator, amount and threshold. Zero requires full execution.
        let swap = &instructions[2];
        if swap.data.get(24..40) != Some(&[0_u8; 16][..]) {
            return Err("round trip requires zero protocol price limit".into());
        }
        let mut quotes = self.quotes.lock().expect("round trip quotes poisoned");
        if quotes.len() == QUOTES_MAX {
            quotes.pop_front();
        }
        quotes.push_back(Quote {
            program: pool.program,
            pool: pool.address,
            order,
            instructions: instructions.to_vec(),
            started,
        });
        assert!(quotes.len() <= QUOTES_MAX);
        Ok(())
    }

    fn authorize(&self, plan: &TransactionPlan) -> SeatResult<TransactionPlan> {
        let inventory = self
            .risk
            .lock()
            .expect("risk poisoned")
            .pool_inventory(self.wallet, now_ms()?)?;
        let quotes = self.quotes.lock().expect("round trip quotes poisoned");
        let mut authorized = validate_plan(plan, &quotes, &self.policy, inventory[1])?;
        if let Some(priority) = &self.priority {
            let first = quotes
                .iter()
                .rev()
                .find(|quote| quote.instructions == plan.instructions[..3])
                .ok_or("missing admitted entry quote")?;
            let input = u128::from(first.order.other_amount_threshold) * 1_000_000_000;
            let price_ceiling = u128::from(first.order.amount)
                * u128::from(priority.config.native_price_settlement_units_max);
            if input > price_ceiling {
                return Err("native quote exceeds fee conversion ceiling".into());
            }
            authorized.compute_unit_price = Some(priority.price(authorized.compute_unit_limit)?);
        }
        Ok(authorized)
    }
}

fn validate_plan(
    plan: &TransactionPlan,
    quotes: &VecDeque<Quote>,
    policy: &Policy,
    available_atoms: u64,
) -> SeatResult<TransactionPlan> {
    // Match complete host-built legs, including their accounts and thresholds.
    // An individual swap or injected instruction cannot pass this boundary.
    if plan.instructions.len() != 6 {
        return Err("live pool execution requires exactly two atomic swaps".into());
    }
    let find = |instructions: &[Instruction]| {
        quotes
            .iter()
            .rev()
            .find(|quote| quote.instructions == instructions)
            .ok_or("round trip instructions have no host quote")
    };
    let first = find(&plan.instructions[..3])?;
    let second = find(&plan.instructions[3..])?;
    let bounds = route_bounds(first, second)?;
    let age_ms = u64::try_from(
        first
            .started
            .elapsed()
            .max(second.started.elapsed())
            .as_millis(),
    )
    .map_err(|_| "round trip quote age overflow")?;
    policy.check(bounds, available_atoms, 0, age_ms)?;
    let mut authorized = plan.clone();
    let quote_started = first.started.min(second.started);
    authorized.submission_context = Some(mtx_kit::chain::tx::SubmissionContext {
        quote_started,
        timing: Default::default(),
        broadcast_until: quote_started + std::time::Duration::from_millis(policy.quote_age_ms_max),
    });
    // Setup owns account creation. Missing ATAs must fail instead of
    // spending unreserved rent during trading. Only the two swaps remain.
    authorized.instructions = vec![plan.instructions[2].clone(), plan.instructions[5].clone()];
    assert_eq!(authorized.instructions.len(), 2);
    Ok(authorized)
}

fn route_bounds(first: &Quote, second: &Quote) -> Result<Bounds, &'static str> {
    // Raydium rejects partial exact-input fills with a zero sqrt-price limit.
    // Orca permits them at its extreme price boundary, so cannot close this profile.
    if second.program != Program::RaydiumClmm {
        return Err("round trip final leg requires Raydium full-input enforcement");
    }
    if first.pool == second.pool {
        return Err("round trip must use distinct pools");
    }
    if first.order.mode != Mode::ExactOut || first.order.direction != Direction::QuoteIn {
        return Err("round trip first leg must buy exact WSOL with bounded USDC");
    }
    if second.order.mode != Mode::ExactIn || second.order.direction != Direction::BaseIn {
        return Err("round trip second leg must sell exact WSOL for bounded USDC");
    }
    if first.order.amount != second.order.amount {
        return Err("round trip must sell the entire acquired intermediate amount");
    }
    Ok(Bounds {
        input_atoms_max: first.order.other_amount_threshold,
        intermediate_atoms: first.order.amount,
        return_atoms_min: second.order.other_amount_threshold,
    })
}

pub fn now_ms() -> Result<u64, String> {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "clock before epoch")?;
    u64::try_from(duration.as_millis()).map_err(|_| "clock overflow".into())
}

#[cfg(test)]
mod tests {
    use mtx_kit::chain::InstructionGroup;

    use super::*;

    fn fixture() -> (TransactionPlan, VecDeque<Quote>, Policy) {
        let quotes: VecDeque<_> = (0..2_u8)
            .map(|index| Quote {
                program: if index == 0 {
                    Program::Whirlpool
                } else {
                    Program::RaydiumClmm
                },
                pool: Pubkey::new_unique(),
                order: SwapOrder {
                    direction: if index == 0 {
                        Direction::QuoteIn
                    } else {
                        Direction::BaseIn
                    },
                    mode: if index == 0 {
                        Mode::ExactOut
                    } else {
                        Mode::ExactIn
                    },
                    amount: 50,
                    other_amount_threshold: if index == 0 { 100 } else { 103 },
                },
                instructions: (0..3_u8)
                    .map(|instruction| Instruction {
                        program_id: Pubkey::new_unique(),
                        accounts: Vec::new(),
                        data: vec![index, instruction],
                    })
                    .collect(),
                started: Instant::now(),
            })
            .collect();
        let instructions = quotes
            .iter()
            .flat_map(|quote| quote.instructions.clone())
            .collect();
        let plan =
            TransactionPlan::from_group(&InstructionGroup::new("synthetic", instructions), 400_000);
        let policy = Policy {
            lookup_tables: Vec::new(),
            submissions_max: 40,
            duration_ms_max: 300_000,
            input_atoms_max: 100,
            cost_atoms_max: 2,
            profit_atoms_min: 1,
            quote_age_ms_max: 1000,
        };
        (plan, quotes, policy)
    }

    #[test]
    fn only_two_complete_profitable_legs_can_leave_the_host() {
        let (mut plan, mut quotes, policy) = fixture();
        let authorized = validate_plan(&plan, &quotes, &policy, 100).unwrap();
        assert_eq!(
            authorized.instructions,
            vec![plan.instructions[2].clone(), plan.instructions[5].clone()]
        );
        assert!(validate_plan(&plan, &quotes, &policy, 99).is_err());
        quotes[1].program = Program::Whirlpool;
        assert!(validate_plan(&plan, &quotes, &policy, 100).is_err());
        quotes[1].program = Program::RaydiumClmm;
        plan.instructions[5].data.push(0);
        assert!(validate_plan(&plan, &quotes, &policy, 100).is_err());
        plan.instructions[5].data.pop();
        plan.instructions.push(plan.instructions[0].clone());
        assert!(validate_plan(&plan, &quotes, &policy, 100).is_err());
        plan.instructions.pop();
        quotes[0].started = Instant::now()
            .checked_sub(std::time::Duration::from_secs(2))
            .unwrap();
        assert!(validate_plan(&plan, &quotes, &policy, 100).is_err());
    }

    #[test]
    fn partial_or_reversed_cycles_are_not_round_trips() {
        let (plan, mut quotes, policy) = fixture();
        quotes[1].order.amount -= 1;
        assert!(validate_plan(&plan, &quotes, &policy, 100).is_err());
        quotes[1].order.amount += 1;
        quotes[0].order.mode = Mode::ExactIn;
        assert!(validate_plan(&plan, &quotes, &policy, 100).is_err());
        quotes[0].order.mode = Mode::ExactOut;
        quotes[1].order.other_amount_threshold = 102;
        assert!(validate_plan(&plan, &quotes, &policy, 100).is_err());
        quotes[1].order.other_amount_threshold = 103;
        quotes[1].pool = quotes[0].pool;
        assert!(validate_plan(&plan, &quotes, &policy, 100).is_err());
    }
}
