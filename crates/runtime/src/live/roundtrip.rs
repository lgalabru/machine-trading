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
/// Match the pool desk limit while keeping authorization linear and bounded.
pub const POOLS_MAX: usize = super::pooldesk::POOLS_MAX;

struct Quote {
    program: Program,
    pool: Pubkey,
    order: SwapOrder,
    instructions: Vec<Instruction>,
    started: Instant,
}

/// The leaders the TPU's tracker expects now, read when a send is decided.
pub type LeaderSource =
    Arc<dyn Fn() -> Option<mtx_core::leader::LeaderContext> + Send + Sync + 'static>;

/// A desk's opt-in to tipped bundles (`pools.bundle`), with the leaders that
/// decide each candidate's delivery.
#[derive(Clone)]
pub struct Bundles {
    pub delivery: mtx_core::roundtrip::BundleDelivery,
    pub leaders: LeaderSource,
}

pub struct Guard {
    policy: Policy,
    pools: Vec<Pubkey>,
    wallet: Pubkey,
    risk: Arc<Mutex<super::risk::Authority>>,
    quotes: Mutex<VecDeque<Quote>>,
    priority: Option<Arc<super::priority::Prices>>,
    bundles: Option<Bundles>,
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

    /// As [`Guard::with_priority`], tipping round trips as `bundles` says.
    /// Tips are sized against the priority configuration's native price, so
    /// bundles need it.
    pub fn with_bundles(
        policy: Policy,
        pools: &[Pool],
        wallet: Pubkey,
        risk: Arc<Mutex<super::risk::Authority>>,
        priority: Option<Arc<super::priority::Prices>>,
        bundles: Bundles,
    ) -> Result<Arc<Self>, String> {
        bundles.delivery.validate()?;
        if priority.is_none() {
            return Err("bundle delivery needs `tpu.priority` to price its tip".into());
        }
        let guard = Self::with_priority(policy, pools, wallet, risk, priority)?;
        let mut guard = Arc::into_inner(guard).expect("a guard just built has one owner");
        guard.bundles = Some(bundles);
        Ok(Arc::new(guard))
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
            pools: pools.iter().map(|pool| pool.address).collect(),
            wallet,
            risk,
            quotes: Mutex::new(VecDeque::with_capacity(QUOTES_MAX)),
            bundles: None,
        }))
    }
}

/// This first profile has one settlement asset and no retained intermediate
/// exposure. Other mint pairs and token extensions require their own profile.
pub fn validate_pools(pools: &[Pool]) -> Result<(), String> {
    if !(2..=POOLS_MAX).contains(&pools.len()) {
        return Err("live round trip requires between two and twelve pools".into());
    }
    for (index, pool) in pools.iter().enumerate() {
        if pools[..index]
            .iter()
            .any(|previous| previous.address == pool.address)
        {
            return Err("live round trip requires distinct pools".into());
        }
        if !matches!(pool.program, Program::Whirlpool | Program::RaydiumClmm) {
            return Err("live round trip pool program has no verified completion profile".into());
        }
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
    fn roundtrip_cost(&self, compute_unit_limit: u32) -> SeatResult<mtx_core::roundtrip::Cost> {
        let cost = self
            .priority
            .as_ref()
            .ok_or("priority evidence unavailable")?
            .cost(compute_unit_limit)?;
        if cost.settlement_units_max > self.policy.cost_atoms_max {
            return Err("transaction cost exceeds policy ceiling".into());
        }
        Ok(cost)
    }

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
        let cost = self
            .priority
            .as_ref()
            .map(|_| self.roundtrip_cost(plan.compute_unit_limit))
            .transpose()?;
        let mut policy = self.policy.clone();
        if let Some(cost) = cost {
            policy.cost_atoms_max = cost.settlement_units_max;
        }
        let (mut authorized, bounds) = validate_plan(plan, &quotes, &policy, inventory[1])?;
        if let (Some(cost), Some(priority)) = (cost, &self.priority) {
            // The reservation covers the worst case at the placeholder limit;
            // the bid is capped again once simulation sets the real limit.
            authorized.compute_unit_price = Some(priority.bid()?);
            let context = authorized
                .submission_context
                .as_mut()
                .expect("validated roundtrip context");
            context.fee_lamports_max = Some(cost.fee_lamports_max);
            context.priority_fee_lamports_max = Some(priority.config.priority_fee_lamports_max);
        }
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
        }
        if let (Some(bundles), Some(priority)) = (&self.bundles, &self.priority) {
            let surplus = bounds
                .return_atoms_min
                .checked_sub(bounds.input_atoms_max)
                .and_then(|gross| gross.checked_sub(policy.cost_atoms_max))
                .ok_or("round trip return below its bounded costs")?;
            let decision = self.bundle_decision(
                bundles,
                surplus,
                priority.config.native_price_settlement_units_max,
            )?;
            apply_bundle(&mut authorized, decision, self.wallet)?;
        }
        Ok(authorized)
    }
}

impl Guard {
    /// How this candidate travels: decided on the leaders in reach now, and
    /// logged so lost candidates can be counted by leader.
    fn bundle_decision(
        &self,
        bundles: &Bundles,
        surplus_units: u64,
        native_price_units_max: u64,
    ) -> SeatResult<super::bundle::Decision> {
        let context = (bundles.leaders)();
        let slot = context.as_ref().map_or(0, |context| context.feed_slot);
        let leaders = super::bundle::reachable(context.as_ref());
        let decision = super::bundle::decide(&bundles.delivery, leaders, slot, || {
            bundles.delivery.tip(
                surplus_units,
                native_price_units_max,
                self.policy.profit_atoms_min,
            )
        });
        let tip_lamports = match &decision {
            Ok(super::bundle::Decision::Bundle { tip, .. }) => tip.lamports,
            _ => 0,
        };
        let label = decision
            .as_ref()
            .map_or("refused_by_tip", |decision| decision.label());
        tracing::info!(counter.mtx_bundle_decisions = 1_u64, decision = label,
            feed_slot = slot, current_ingress = ?leaders[0], next_ingress = ?leaders[1],
            tip_lamports, surplus_units, "bundle delivery decision");
        Ok(decision?)
    }
}

/// Tip `authorized` and pin it to the bundle route, leave it plain, or
/// refuse it, as `decision` says.
fn apply_bundle(
    authorized: &mut TransactionPlan,
    decision: super::bundle::Decision,
    wallet: Pubkey,
) -> SeatResult {
    use super::bundle::Decision;
    match decision {
        Decision::Skip => Err("no leader in reach takes bundles: not sent".into()),
        Decision::Plain => Ok(()),
        Decision::Bundle { tip, account } => {
            // Last, so the transfer runs only once both swaps have.
            authorized.instructions.push(super::bundle::tip_instruction(
                wallet,
                account,
                tip.lamports,
            ));
            let context = authorized
                .submission_context
                .as_mut()
                .expect("validated roundtrip context");
            context.only_route = decision.only_route();
            assert_eq!(authorized.instructions.len(), 3, "two swaps and the tip");
            Ok(())
        }
    }
}

fn validate_plan(
    plan: &TransactionPlan,
    quotes: &VecDeque<Quote>,
    policy: &Policy,
    available_atoms: u64,
) -> SeatResult<(TransactionPlan, Bounds)> {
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
        fee_lamports_max: None,
        priority_fee_lamports_max: None,
        quote_started,
        timing: Default::default(),
        broadcast_until: quote_started + std::time::Duration::from_millis(policy.quote_age_ms_max),
        only_route: None,
    });
    // Setup owns account creation. Missing ATAs must fail instead of
    // spending unreserved rent during trading. Only the two swaps remain.
    authorized.instructions = vec![plan.instructions[2].clone(), plan.instructions[5].clone()];
    assert_eq!(authorized.instructions.len(), 2);
    Ok((authorized, bounds))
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

pub struct CostReads {
    pub inner: Box<dyn crate::host::Reads>,
    pub guard: Arc<dyn ExecutionGuard>,
}

#[async_trait::async_trait]
impl crate::host::Reads for CostReads {
    async fn rpc(
        &mut self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        if method != "mtxRoundtripCost" {
            return self.inner.rpc(method, params).await;
        }
        let values = params
            .as_array()
            .ok_or("cost parameters must be an array")?;
        if values.len() != 1 {
            return Err("cost requires one compute limit".into());
        }
        let units = values[0]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .filter(|v| (1..=1_400_000).contains(v))
            .ok_or("invalid cost compute limit")?;
        let cost = self
            .guard
            .roundtrip_cost(units)
            .map_err(|e| e.to_string())?;
        serde_json::to_value(cost).map_err(|e| e.to_string())
    }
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

    fn pool() -> Pool {
        let address = Pubkey::new_unique();
        let token = |mint| crate::venue::amm::Token {
            mint,
            token_program: TOKEN_PROGRAM_ID,
            vault: Pubkey::new_unique(),
            asset: mtx_core::Asset::new(mint.to_string(), "T", 9).unwrap(),
        };
        Pool {
            address,
            instrument: mtx_core::mandate::MarketRef {
                venue: "raydium".into(),
                kind: mtx_core::mandate::MarketKind::Amm,
                symbol: address.to_string(),
            },
            program: Program::RaydiumClmm,
            base: token(WRAPPED_SOL_MINT),
            quote: token(USDC_MINT),
        }
    }

    #[test]
    fn bounded_universe_rejects_duplicates_wrong_assets_and_unverified_programs() {
        let mut pools: Vec<_> = (0..POOLS_MAX).map(|_| pool()).collect();
        assert!(validate_pools(&pools).is_ok());
        assert!(validate_pools(&pools[..1]).is_err());
        pools.push(pool());
        assert!(validate_pools(&pools).is_err());
        pools.pop();
        pools[2].address = pools[0].address;
        assert!(validate_pools(&pools).is_err());
        pools[2] = pool();
        pools[2].base.mint = Pubkey::new_unique();
        assert!(validate_pools(&pools).is_err());
        pools[2] = pool();
        pools[2].program = Program::MeteoraDammV2;
        assert!(validate_pools(&pools).is_err());
        pools[2] = pool();
        pools[2].quote.token_program = Pubkey::new_unique();
        assert!(validate_pools(&pools).is_err());
    }

    #[test]
    fn only_two_complete_profitable_legs_can_leave_the_host() {
        let (mut plan, mut quotes, policy) = fixture();
        let (authorized, _) = validate_plan(&plan, &quotes, &policy, 100).unwrap();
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

    #[test]
    fn a_bundle_decision_appends_its_tip_last_and_pins_the_bundle_route() {
        use super::super::bundle::{Decision, TIP_ACCOUNTS};
        let (plan, quotes, policy) = fixture();
        let (authorized, _) = validate_plan(&plan, &quotes, &policy, 100).unwrap();
        let wallet = Pubkey::new_unique();
        let tip = mtx_core::roundtrip::Tip {
            lamports: 4_000,
            settlement_units: 800,
        };
        let mut tipped = authorized.clone();
        apply_bundle(
            &mut tipped,
            Decision::Bundle {
                tip,
                account: TIP_ACCOUNTS[5],
            },
            wallet,
        )
        .unwrap();
        assert_eq!(tipped.instructions[..2], authorized.instructions[..]);
        assert_eq!(
            tipped.instructions[2],
            super::super::bundle::tip_instruction(wallet, TIP_ACCOUNTS[5], 4_000)
        );
        assert_eq!(
            tipped.submission_context.unwrap().only_route,
            Some(mtx_core::delivery::Transport::JitoBundle)
        );
        let mut plain = authorized.clone();
        apply_bundle(&mut plain, Decision::Plain, wallet).unwrap();
        assert_eq!(plain.instructions, authorized.instructions, "no tip");
        assert_eq!(plain.submission_context.unwrap().only_route, None);
        let mut skipped = authorized.clone();
        assert!(apply_bundle(&mut skipped, Decision::Skip, wallet).is_err());
    }
}
