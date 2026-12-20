//! Host-only authorization for two-swap atomic routes: USDC through WSOL
//! (the first profile), or any settlement token through one intermediate
//! token on pools that pair the two (`Policy::{settlement_mint, intermediate_mint}`).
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
    amm::{Direction, ExecutionGuard, Mode, Pool, Program, Quoted, SwapOrder},
};

pub const WRAPPED_SOL_MINT: Pubkey =
    solana_pubkey::pubkey!("So11111111111111111111111111111111111111112");
/// Retain at most two two-leg quote attempts, never a growing queue.
const QUOTES_MAX: usize = 4;
/// Match the pool desk limit while keeping authorization linear and bounded.
pub const POOLS_MAX: usize = super::pooldesk::POOLS_MAX;
/// One opportunity is one bundle: a desk woken twice in a slot, or stepped
/// again the next, decides the same swaps again. Two seconds is about five
/// slots, past which the same swaps are a new opportunity at a new price.
const BUNDLE_REPEAT_WITHIN: std::time::Duration = std::time::Duration::from_secs(2);
/// The most bundles one desk sends a minute. Block engines police revert
/// rates and rate-limit unauthenticated senders, and a desk seeing more
/// than one real opportunity every ten seconds is seeing one opportunity
/// many times.
const BUNDLES_PER_MINUTE_MAX: usize = 6;
/// The bundles remembered for both bounds: a minute's worth, at most.
const BUNDLES_REMEMBERED_MAX: usize = BUNDLES_PER_MINUTE_MAX;

struct Quote {
    program: Program,
    pool: Pubkey,
    /// Whether the pool lists the settlement token as its base.
    settlement_is_base: bool,
    order: SwapOrder,
    /// What the pool quoted the order's other side at: the atoms out of an
    /// exact-input swap, the atoms in of an exact-output one.
    quoted_atoms: u64,
    instructions: Vec<Instruction>,
    started: Instant,
    /// The swap as its execution record describes it.
    leg: mtx_core::execution::Leg,
}

/// Where both swap_v2 ABIs (Orca Whirlpool, Raydium CLMM) keep
/// `other_amount_threshold`: after the 8-byte discriminator and the u64
/// amount (`mtx_kit::protocols::{orca::whirlpool, raydium::clmm}::ix`).
const THRESHOLD_BYTES: std::ops::Range<usize> = 16..24;

/// A plan that passed [`validate_plan`], with what its route was quoted at.
struct Validated {
    plan: TransactionPlan,
    bounds: Bounds,
    /// The exit swap's quoted return, at or above `bounds.return_atoms_min`.
    quoted_return_atoms: u64,
    exit_program: Program,
    /// Entry, then exit.
    legs: [mtx_core::execution::Leg; 2],
}

/// A pool strategy's seats while its reactive desk is evidence-only: every
/// order its component places is refused before signing, so an
/// evidence-only strategy sends nothing at all, the component's round
/// trips included, while the desk and its scan still decide and log.
pub struct EvidenceOnly;

/// Why an evidence-only strategy's order isn't sent.
pub const EVIDENCE_ONLY: &str = "evidence only: the strategy sends nothing";

impl crate::venue::amm::ExecutionGuard for EvidenceOnly {
    fn observed(
        &self,
        _pool: &crate::venue::amm::Pool,
        _order: crate::venue::amm::SwapOrder,
        _quoted: &crate::venue::amm::Quoted,
        _instructions: &[solana_transaction::Instruction],
        _started: Instant,
    ) -> SeatResult {
        Ok(())
    }

    fn authorize(&self, _plan: &TransactionPlan) -> SeatResult<TransactionPlan> {
        Err(EVIDENCE_ONLY.into())
    }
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
    /// Whether Jito bundles carry a whitelisted block-engine key, without
    /// which a BAM leader takes none.
    pub jito_authenticated: bool,
    /// Jito's landed tips now, for tips that aim from them.
    pub tip_floor: TipFloorSource,
    /// The inclusion policy that plans each send ([`super::inclusion`]).
    pub inclusion: super::inclusion::Chosen,
}

/// Jito's latest landed-tip distribution, read when a send is decided.
pub type TipFloorSource = Arc<dyn Fn() -> Option<mtx_core::tip::TipFloor> + Send + Sync + 'static>;

/// A route's tokens: the one it starts and ends in, and the one it holds
/// between its two swaps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pair {
    pub settlement: Pubkey,
    pub intermediate: Pubkey,
}

/// At most one WSOL/USDC pool may ride along a route desk of another pair:
/// the desk's reference for SOL's dollar price, never a leg.
const REFERENCE_POOLS_MAX: usize = 1;
/// A settlement token of WSOL prices fees exactly: lamports are its atoms.
const LAMPORTS_PER_SOL: u64 = 1_000_000_000;

impl Pair {
    /// The first profile: WSOL bought with USDC and sold back.
    pub const FIRST: Pair = Pair {
        settlement: USDC_MINT,
        intermediate: WRAPPED_SOL_MINT,
    };

    pub fn of(policy: &Policy) -> Result<Self, String> {
        match (&policy.settlement_mint, &policy.intermediate_mint) {
            (None, None) => Ok(Self::FIRST),
            (Some(settlement), Some(intermediate)) => {
                let pair = Self {
                    settlement: settlement
                        .parse()
                        .map_err(|_| "round trip settlement mint is not an address")?,
                    intermediate: intermediate
                        .parse()
                        .map_err(|_| "round trip intermediate mint is not an address")?,
                };
                // The risk authority's pool inventory reads WSOL and USDC.
                pair.inventory_index()?;
                Ok(pair)
            }
            _ => Err("round trip pair needs both its settlement and intermediate mint".into()),
        }
    }

    /// Where the settlement balance sits in the risk authority's pool
    /// inventory, `[WSOL, USDC]`.
    fn inventory_index(&self) -> Result<usize, String> {
        if self.settlement == WRAPPED_SOL_MINT {
            Ok(0)
        } else if self.settlement == USDC_MINT {
            Ok(1)
        } else {
            Err("round trip settles in WSOL or USDC only".into())
        }
    }

    /// Settlement units per SOL when exact: WSOL's atoms are lamports.
    /// Otherwise fees convert at the priority configuration's ceiling.
    fn exact_units_per_sol(&self) -> Option<u64> {
        (self.settlement == WRAPPED_SOL_MINT).then_some(LAMPORTS_PER_SOL)
    }

    /// Whether `pool` lists the settlement token as base (`Some(true)`) or
    /// quote (`Some(false)`); `None` if it doesn't pair the two tokens.
    fn settlement_is_base(&self, pool: &Pool) -> Option<bool> {
        let tokens = (pool.base.mint, pool.quote.mint);
        if tokens == (self.settlement, self.intermediate) {
            Some(true)
        } else if tokens == (self.intermediate, self.settlement) {
            Some(false)
        } else {
            None
        }
    }
}

pub struct Guard {
    policy: Policy,
    pair: Pair,
    pools: Vec<Pubkey>,
    wallet: Pubkey,
    risk: Arc<Mutex<super::risk::Authority>>,
    quotes: Mutex<VecDeque<Quote>>,
    priority: Option<Arc<super::priority::Prices>>,
    bundles: Option<Bundles>,
    /// The bundles this desk sent recently: when, and which two swaps.
    sent_bundles: Mutex<VecDeque<(Instant, Vec<Instruction>)>>,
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
        let pair = Pair::of(&policy)?;
        if let Some(priority) = &priority {
            match pair.exact_units_per_sol() {
                None => priority.config.check_cost(policy.cost_atoms_max)?,
                Some(_) => {
                    priority.config.validate()?;
                    let native = priority
                        .config
                        .base_fee_lamports_max
                        .checked_add(priority.config.priority_fee_lamports_max)
                        .ok_or("priority budget overflows")?;
                    if native > policy.cost_atoms_max {
                        return Err("priority budget exceeds round-trip cost allowance".into());
                    }
                }
            }
        }
        let route_pools = validate_pools(pools, &policy)?;
        risk.lock()
            .expect("risk poisoned")
            .serialize_wallet(wallet, policy.clone())?;
        Ok(Arc::new(Self {
            priority,
            policy,
            pair,
            pools: route_pools,
            wallet,
            risk,
            quotes: Mutex::new(VecDeque::with_capacity(QUOTES_MAX)),
            bundles: None,
            sent_bundles: Mutex::new(VecDeque::with_capacity(BUNDLES_REMEMBERED_MAX)),
        }))
    }
}

/// The pools a route of `policy`'s pair may trade, checked: two to twelve
/// distinct Whirlpool or Raydium CLMM pools of classic SPL tokens that pair
/// the settlement and intermediate tokens. The first profile keeps WSOL as
/// base. A desk of another pair may carry one WSOL/USDC pool as its SOL
/// price reference, which is never a leg.
pub fn validate_pools(pools: &[Pool], policy: &Policy) -> Result<Vec<Pubkey>, String> {
    let pair = Pair::of(policy)?;
    if !(2..=POOLS_MAX).contains(&pools.len()) {
        return Err("live round trip requires between two and twelve pools".into());
    }
    let mut route = Vec::with_capacity(pools.len());
    let mut references = 0_usize;
    for (index, pool) in pools.iter().enumerate() {
        if pools[..index]
            .iter()
            .any(|previous| previous.address == pool.address)
        {
            return Err("live round trip requires distinct pools".into());
        }
        if !has_completion_profile(pool.program) {
            return Err("live round trip pool program has no verified completion profile".into());
        }
        if pool.base.token_program != TOKEN_PROGRAM_ID
            || pool.quote.token_program != TOKEN_PROGRAM_ID
        {
            return Err("live round trip supports classic SPL Token only".into());
        }
        let side = pair.settlement_is_base(pool);
        if pair == Pair::FIRST {
            if side != Some(false) {
                return Err("live round trip requires WSOL/USDC pools in canonical order".into());
            }
            route.push(pool.address);
            continue;
        }
        match side {
            Some(_) => route.push(pool.address),
            None if is_sol_usdc(pool) && references < REFERENCE_POOLS_MAX => references += 1,
            None => return Err("live round trip pool doesn't pair the route's tokens".into()),
        }
    }
    if route.len() < 2 {
        return Err("live round trip requires two pools of its pair".into());
    }
    assert!(route.len() + references == pools.len());
    Ok(route)
}

/// The programs whose host-built swaps the guard can verify: each fills its
/// fixed amount entirely or reverts, and keeps its threshold at
/// [`THRESHOLD_BYTES`].
fn has_completion_profile(program: Program) -> bool {
    matches!(
        program,
        Program::Whirlpool
            | Program::RaydiumClmm
            | Program::PumpSwap
            | Program::MeteoraDammV2
            | Program::MeteoraDlmm
    )
}

/// Where a DAMM v2 `swap2` keeps its mode, after the discriminator and the
/// two amounts: 0 exact input, 1 partial fill, 2 exact output.
const DAMM_MODE_BYTE: usize = 24;
/// The `swap2` mode that may stop short: never accepted in a round trip.
const DAMM_PARTIAL_FILL: u8 = 1;
/// A PumpSwap v2 trade's data: discriminator, amount, threshold; it takes
/// no price limit and a constant-product pool fills its amount or reverts.
const PUMPSWAP_TRADE_BYTES: usize = 24;
/// A DLMM `swap2`'s data as the kit builds it: discriminator, amount in,
/// minimum out, and an empty remaining-accounts slice (its u32 length).
const DLMM_SWAP2_BYTES: usize = 28;

/// Whether `swap`, a leg's host-built swap on `program`, must fill its fixed
/// amount entirely: a zero price limit on the CLMM `swap_v2` ABIs, a mode
/// other than partial fill on DAMM v2, a PumpSwap v2 trade.
fn fills_entirely(program: Program, swap: &Instruction) -> bool {
    match program {
        // Both swap_v2 ABIs place the u128 price limit after discriminator,
        // amount and threshold. Zero requires full execution.
        Program::Whirlpool | Program::RaydiumClmm => swap.data.get(24..40) == Some(&[0_u8; 16][..]),
        Program::MeteoraDammV2 => swap
            .data
            .get(DAMM_MODE_BYTE)
            .is_some_and(|mode| *mode != DAMM_PARTIAL_FILL),
        Program::PumpSwap => swap.data.len() == PUMPSWAP_TRADE_BYTES,
        // An exact-input `swap2` with no transfer-hook accounts: the program
        // refuses a swap its bins can't fill rather than filling part of it.
        Program::MeteoraDlmm => swap.data.len() == DLMM_SWAP2_BYTES,
    }
}

fn is_sol_usdc(pool: &Pool) -> bool {
    let tokens = (pool.base.mint, pool.quote.mint);
    tokens == (WRAPPED_SOL_MINT, USDC_MINT) || tokens == (USDC_MINT, WRAPPED_SOL_MINT)
}

impl ExecutionGuard for Guard {
    fn roundtrip_cost(&self, compute_unit_limit: u32) -> SeatResult<mtx_core::roundtrip::Cost> {
        let cost = self
            .priority
            .as_ref()
            .ok_or("priority evidence unavailable")?
            .cost(compute_unit_limit)?;
        // WSOL settles in lamports: the fee bound is its own settlement cost.
        let cost = match self.pair.exact_units_per_sol() {
            Some(_) => mtx_core::roundtrip::Cost {
                settlement_units_max: cost.fee_lamports_max,
                ..cost
            },
            None => cost,
        };
        if cost.settlement_units_max > self.policy.cost_atoms_max {
            return Err("transaction cost exceeds policy ceiling".into());
        }
        Ok(cost)
    }

    fn observed(
        &self,
        pool: &Pool,
        order: SwapOrder,
        quoted: &Quoted,
        instructions: &[Instruction],
        started: Instant,
    ) -> SeatResult {
        if !self.pools.contains(&pool.address) || instructions.len() != 3 {
            return Err("round trip quote outside configured pools or instruction shape".into());
        }
        let settlement_is_base = self
            .pair
            .settlement_is_base(pool)
            .ok_or("round trip quote on a pool outside its pair")?;
        let quoted_atoms = match order.mode {
            Mode::ExactIn => quoted.amount_out,
            Mode::ExactOut => quoted.amount_in,
        };
        if !order.accepts(quoted) {
            return Err("round trip quote past its own threshold".into());
        }
        let swap = &instructions[2];
        if swap.program_id != pool.program.id() || !fills_entirely(pool.program, swap) {
            return Err("round trip requires a swap that fills entirely".into());
        }
        let leg = leg_of(pool, order, quoted_atoms);
        leg.validate()?;
        let mut quotes = self.quotes.lock().expect("round trip quotes poisoned");
        if quotes.len() == QUOTES_MAX {
            quotes.pop_front();
        }
        quotes.push_back(Quote {
            program: pool.program,
            pool: pool.address,
            settlement_is_base,
            order,
            quoted_atoms,
            instructions: instructions.to_vec(),
            started,
            leg,
        });
        assert!(quotes.len() <= QUOTES_MAX);
        Ok(())
    }

    fn admits_inclusion(&self) -> bool {
        self.bundles.is_some()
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
        let Validated {
            plan: mut authorized,
            bounds,
            quoted_return_atoms,
            exit_program,
            legs,
        } = validate_plan(
            plan,
            &quotes,
            &policy,
            inventory[self.pair.inventory_index()?],
        )?;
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
        if let (Some(priority), None) = (&self.priority, self.pair.exact_units_per_sol()) {
            // Fees convert at the configured ceiling: an entry priced above
            // it would make the fee bound understate the fee's real cost.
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
        if plan.inclusion.is_some() && self.bundles.is_none() {
            return Err(
                "a strategy's tip or priority fee needs the pool's bundle delivery to admit it"
                    .into(),
            );
        }
        if let (Some(bundles), Some(priority)) = (&self.bundles, &self.priority) {
            let surplus = |return_atoms: u64| {
                return_atoms
                    .checked_sub(bounds.input_atoms_max)
                    .and_then(|gross| gross.checked_sub(policy.cost_atoms_max))
                    .ok_or("round trip return below its bounded costs")
            };
            let surplus = Surplus {
                quoted_units: surplus(quoted_return_atoms)?,
                guaranteed_units: surplus(bounds.return_atoms_min)?,
            };
            let units_per_sol = self
                .pair
                .exact_units_per_sol()
                .unwrap_or(priority.config.native_price_settlement_units_max);
            let (decision, sent) =
                self.bundle_decision(bundles, surplus, units_per_sol, plan.inclusion)?;
            if decision.tip().is_some() {
                // Before the threshold is raised: the swaps as decided.
                admit_bundle(
                    &mut self.sent_bundles.lock().expect("sent bundles poisoned"),
                    &authorized.instructions,
                    Instant::now(),
                )?;
            }
            let exit = Exit {
                program: exit_program,
                return_atoms_min: bounds.return_atoms_min,
                quoted_return_atoms,
            };
            let raised = apply_bundle(&mut authorized, decision, self.wallet, exit)?;
            let context = authorized
                .submission_context
                .as_mut()
                .expect("validated roundtrip context");
            context.blockhash =
                super::bundle::blockhash(&decision, &bundles.delivery, context.blockhash);
            context.inclusion = Some(sent);
            // The raised minimum only tightens the route the policy admitted.
            policy.check(
                Bounds {
                    return_atoms_min: raised,
                    ..bounds
                },
                inventory[self.pair.inventory_index()?],
                0,
                0,
            )?;
        }
        // The two swaps lead the plan; a bundle's tip, if any, follows them.
        let swaps = &authorized.instructions[..legs.len()];
        assert!(
            swaps.iter().zip(&legs).all(|(swap, leg)| {
                Program::of_id(&swap.program_id).map(Program::protocol) == Some(leg.protocol)
            }),
            "each leg describes the swap it stages"
        );
        self.risk
            .lock()
            .expect("risk poisoned")
            .stage_legs(self.wallet, swaps, legs.to_vec())?;
        Ok(authorized)
    }
}

/// `order` on `pool`, with the pool's quote for its other side, as an
/// execution record describes it.
pub(crate) fn leg_of(pool: &Pool, order: SwapOrder, quoted_atoms: u64) -> mtx_core::execution::Leg {
    use mtx_core::execution::{Leg, Mode as LegMode};
    let (input, output) = match order.direction {
        Direction::BaseIn => (&pool.base, &pool.quote),
        Direction::QuoteIn => (&pool.quote, &pool.base),
    };
    let (mode, input_units, output_units) = match order.mode {
        Mode::ExactIn => (LegMode::ExactIn, order.amount, quoted_atoms),
        Mode::ExactOut => (LegMode::ExactOut, quoted_atoms, order.amount),
    };
    Leg {
        protocol: pool.program.protocol(),
        pool: pool.address.to_string(),
        input_mint: input.mint.to_string(),
        output_mint: output.mint.to_string(),
        mode,
        input_units,
        output_units,
        input_decimals: Some(input.asset.decimals),
        output_decimals: Some(output.asset.decimals),
    }
}

impl Guard {
    /// How this candidate travels, as the strategy's inclusion policy
    /// plans it on the leaders in reach now and its delivery admits it,
    /// logged so lost candidates can be counted by leader.
    fn bundle_decision(
        &self,
        bundles: &Bundles,
        surplus: Surplus,
        native_price_units_max: u64,
        requested: Option<mtx_core::inclusion::Plan>,
    ) -> SeatResult<(super::bundle::Decision, mtx_core::inclusion::Sent)> {
        // A round trip has no rivals of its own pools on record, and its
        // compute limit is set by simulation after: a rivals tip aims at
        // its unseen share.
        let market = super::bundle::market(bundles, mtx_core::tip::TipMarket::default());
        let candidate = mtx_core::inclusion::Candidate {
            origin: mtx_core::inclusion::Origin::RoundTrip,
            surplus_units: surplus.quoted_units,
            profit_units_min: self.policy.profit_atoms_min,
            native_price_units_max,
        };
        let planned = super::bundle::plan(bundles, &candidate, &market, requested);
        let tip_lamports = planned
            .as_ref()
            .ok()
            .and_then(|(decision, _)| decision.tip())
            .map_or(0, |tip| tip.lamports);
        let (label, refusal) = match &planned {
            Ok((decision, _)) => (decision.label(), None),
            Err(reason) => ("refused", Some(*reason)),
        };
        tracing::info!(counter.mtx_bundle_decisions = 1_u64, decision = label, refusal,
            policy = if requested.is_some() { "requested" } else { bundles.inclusion.policy.label() },
            feed_slot = market.slot,
            current_ingress = ?market.leaders[0], next_ingress = ?market.leaders[1],
            tip_lamports, quoted_surplus_units = surplus.quoted_units,
            guaranteed_surplus_units = surplus.guaranteed_units, "bundle delivery decision");
        Ok(planned?)
    }
}

/// A round trip's surplus over its input ceiling and fee cost, in
/// settlement units: at its quoted return, and at its guaranteed minimum.
#[derive(Debug, Clone, Copy)]
struct Surplus {
    quoted_units: u64,
    guaranteed_units: u64,
}

/// The exit swap a tip is funded from.
#[derive(Debug, Clone, Copy)]
struct Exit {
    program: Program,
    return_atoms_min: u64,
    quoted_return_atoms: u64,
}

/// Tip `authorized` and pin it to the bundle route, or leave it plain, as
/// `decision` says. Returns the exit's minimum return after:
/// raised by the tip's settlement cost when tipped, so the transaction (and
/// its bundle) fails unless the trade clears its floor and the tip.
fn apply_bundle(
    authorized: &mut TransactionPlan,
    decision: super::bundle::Decision,
    wallet: Pubkey,
    exit: Exit,
) -> SeatResult<u64> {
    use super::bundle::Decision;
    assert_eq!(authorized.instructions.len(), 2, "the two swaps");
    match decision {
        Decision::Plain => Ok(exit.return_atoms_min),
        Decision::HarmonicBundle { tip } | Decision::Priority { tip } => {
            let raised = raise_for_tip(authorized, exit, tip)?;
            let context = authorized
                .submission_context
                .as_mut()
                .expect("validated roundtrip context");
            // The tip is priority fee: the bid is raised to pay it once the
            // limit is simulated, and every fee bound grows by it alone.
            context.priority_tip_lamports = Some(tip.lamports);
            context.bundle_tip_lamports = Some(tip.lamports);
            context.priority_fee_lamports_max = Some(
                context
                    .priority_fee_lamports_max
                    .ok_or("a priority tip needs priority pricing")?
                    .checked_add(tip.lamports)
                    .ok_or("priority bound overflows")?,
            );
            context.fee_lamports_max = Some(
                context
                    .fee_lamports_max
                    .ok_or("a priority tip needs a fee bound")?
                    .checked_add(tip.lamports)
                    .ok_or("fee bound overflows")?,
            );
            // Harmonic's bundle route, or the strategy's usual routes.
            context.only_route = decision.only_route();
            assert_eq!(authorized.instructions.len(), 2, "no tip instruction");
            Ok(raised)
        }
        Decision::Bundle { tip, account } => {
            let raised = raise_for_tip(authorized, exit, tip)?;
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
            context.bundle_tip_lamports = Some(tip.lamports);
            assert_eq!(authorized.instructions.len(), 3, "two swaps and the tip");
            Ok(raised)
        }
    }
}

/// Count a tipped attempt against a desk's bounds when it's decided, before
/// signing, simulation and admission: refused if the same swaps were
/// attempted within [`BUNDLE_REPEAT_WITHIN`], or if
/// [`BUNDLES_PER_MINUTE_MAX`] were attempted in the last minute. An attempt
/// counts whether or not it was then sent: one a simulation refuses still
/// stops its repeats, so a refusal never reserves and never retries in a
/// loop.
fn admit_bundle(
    sent: &mut VecDeque<(Instant, Vec<Instruction>)>,
    swaps: &[Instruction],
    now: Instant,
) -> SeatResult {
    let minute = std::time::Duration::from_secs(60);
    sent.retain(|(at, _)| now.saturating_duration_since(*at) < minute);
    if sent.iter().any(|(at, same)| {
        same == swaps && now.saturating_duration_since(*at) < BUNDLE_REPEAT_WITHIN
    }) {
        return Err("the same swaps were just attempted: one opportunity, one attempt".into());
    }
    if sent.len() >= BUNDLES_PER_MINUTE_MAX {
        return Err("this desk's tipped-attempt rate limit is reached".into());
    }
    sent.push_back((now, swaps.to_vec()));
    assert!(sent.len() <= BUNDLES_REMEMBERED_MAX, "a bounded memory");
    Ok(())
}

/// Raise the exit's minimum return by `tip`'s settlement cost: the
/// transaction, and its bundle, then fail unless the trade clears its floor
/// and the tip, whichever engine is paid.
fn raise_for_tip(
    authorized: &mut TransactionPlan,
    exit: Exit,
    tip: mtx_core::roundtrip::Tip,
) -> SeatResult<u64> {
    let raised = exit
        .return_atoms_min
        .checked_add(tip.settlement_units)
        .ok_or("raised minimum return overflows")?;
    if raised > exit.quoted_return_atoms {
        return Err("the quote doesn't cover the tip's raised minimum return".into());
    }
    raise_threshold(
        &mut authorized.instructions[1],
        exit.program,
        exit.return_atoms_min,
        raised,
    )?;
    Ok(raised)
}

/// Write `raised` over the `expected` minimum of a host-built swap_v2.
/// Refused unless the bytes hold `expected`: only a threshold the guard
/// matched can be edited, and only upward.
fn raise_threshold(
    swap: &mut Instruction,
    program: Program,
    expected: u64,
    raised: u64,
) -> SeatResult {
    if !has_completion_profile(program) || swap.program_id != program.id() {
        return Err("raising a threshold needs a host-built swap".into());
    }
    if raised < expected {
        return Err("a minimum return is never lowered".into());
    }
    let field = swap
        .data
        .get_mut(THRESHOLD_BYTES)
        .ok_or("swap data too short for its threshold")?;
    if *field != expected.to_le_bytes() {
        return Err("swap threshold differs from the one quoted".into());
    }
    field.copy_from_slice(&raised.to_le_bytes());
    assert_eq!(
        swap.data[THRESHOLD_BYTES],
        raised.to_le_bytes(),
        "the raised threshold is written"
    );
    Ok(())
}

fn validate_plan(
    plan: &TransactionPlan,
    quotes: &VecDeque<Quote>,
    policy: &Policy,
    available_atoms: u64,
) -> SeatResult<Validated> {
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
    assert!(
        second.quoted_atoms >= bounds.return_atoms_min,
        "an observed exit quote clears its own threshold"
    );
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
        returns_at_dispatch: false,
        inclusion: None,
        fee_lamports_max: None,
        priority_fee_lamports_max: None,
        quote_started,
        timing: Default::default(),
        broadcast_until: quote_started + std::time::Duration::from_millis(policy.quote_age_ms_max),
        only_route: None,
        priority_tip_lamports: None,
        bundle_tip_lamports: None,
        simulation: mtx_kit::chain::tx::Simulation::Required,
        blockhash: policy.blockhash,
        last_valid_block_height: None,
    });
    // Setup owns account creation. Missing ATAs must fail instead of
    // spending unreserved rent during trading. Only the two swaps remain.
    authorized.instructions = vec![plan.instructions[2].clone(), plan.instructions[5].clone()];
    assert_eq!(authorized.instructions.len(), 2);
    Ok(Validated {
        plan: authorized,
        bounds,
        quoted_return_atoms: second.quoted_atoms,
        exit_program: second.program,
        legs: [first.leg.clone(), second.leg.clone()],
    })
}

fn route_bounds(first: &Quote, second: &Quote) -> Result<Bounds, &'static str> {
    // Raydium rejects partial exact-input fills with a zero sqrt-price
    // limit; DAMM v2 in exact-input mode, PumpSwap's sell and DLMM's
    // exact-input swap fill their input or revert. Orca permits partial fills at its extreme price
    // boundary, so cannot close this profile.
    if !matches!(
        second.program,
        Program::RaydiumClmm | Program::MeteoraDammV2 | Program::PumpSwap | Program::MeteoraDlmm
    ) {
        return Err("round trip final leg requires full-input enforcement");
    }
    // PumpSwap's exact-quote-in buy may spend a few atoms under its input:
    // only its sell, an exact base input, closes a route.
    if second.program == Program::PumpSwap && second.order.direction != Direction::BaseIn {
        return Err("round trip final leg requires full-input enforcement");
    }
    if first.pool == second.pool {
        return Err("round trip must use distinct pools");
    }
    // Both venues order a pair's mints canonically, so a pair's pools agree.
    if first.settlement_is_base != second.settlement_is_base {
        return Err("round trip legs disagree on the pair's order");
    }
    // The entry buys an exact intermediate amount with bounded settlement
    // tokens; the exit sells exactly that amount for a settlement floor.
    let (entry, exit) = if first.settlement_is_base {
        (Direction::BaseIn, Direction::QuoteIn)
    } else {
        (Direction::QuoteIn, Direction::BaseIn)
    };
    if first.order.mode != Mode::ExactOut || first.order.direction != entry {
        return Err(if first.settlement_is_base {
            "round trip first leg must buy the exact intermediate with bounded settlement"
        } else {
            "round trip first leg must buy exact WSOL with bounded USDC"
        });
    }
    if second.order.mode != Mode::ExactIn || second.order.direction != exit {
        return Err(if second.settlement_is_base {
            "round trip second leg must sell the exact intermediate for bounded settlement"
        } else {
            "round trip second leg must sell exact WSOL for bounded USDC"
        });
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

    async fn accounts(
        &mut self,
        keys: &[Pubkey],
        read_at: &[u64],
        min_context_slot: u64,
    ) -> Result<mtx_kit::AccountReads, String> {
        self.inner.accounts(keys, read_at, min_context_slot).await
    }
}

pub fn now_ms() -> Result<u64, String> {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "clock before epoch")?;
    u64::try_from(duration.as_millis()).map_err(|_| "clock overflow".into())
}

#[cfg(test)]
mod evidence_only_tests {
    use super::*;
    use crate::venue::amm::ExecutionGuard;

    #[test]
    fn an_evidence_only_strategy_authorizes_no_order() {
        let plan = TransactionPlan {
            inclusion: None,
            submission_context: None,
            labels: vec![],
            instructions: vec![],
            compute_unit_limit: 500_000,
            compute_unit_price: None,
            lookup_tables: vec![],
        };
        assert_eq!(EvidenceOnly.authorize(&plan).unwrap_err(), EVIDENCE_ONLY);
    }
}

#[cfg(test)]
mod tests {
    use mtx_core::execution::Mode as LegMode;
    use mtx_kit::chain::InstructionGroup;

    use super::*;

    /// A swap_v2's data as both kits encode it: discriminator, amount,
    /// threshold, a zero price limit, the trailing flags.
    fn swap_data(amount: u64, threshold: u64) -> Vec<u8> {
        let mut data = vec![7_u8; 8];
        data.extend_from_slice(&amount.to_le_bytes());
        data.extend_from_slice(&threshold.to_le_bytes());
        data.extend_from_slice(&[0_u8; 16]);
        data.push(1);
        data
    }

    /// The quoted exit return of the fixture: 3 atoms above its minimum.
    const QUOTED_RETURN: u64 = 106;

    /// The fixture's two legs. Everything that differs between them is
    /// decided once, in [`Side::spec`]: a match the compiler holds
    /// exhaustive, listed in order by `mtx_core::variants!`.
    #[derive(Debug, Clone, Copy)]
    enum Side {
        Entry,
        Exit,
    }

    mtx_core::variants!(Side::ALL = [Entry, Exit]);

    struct Spec {
        program: Program,
        direction: Direction,
        mode: Mode,
        threshold: u64,
        quoted_atoms: u64,
    }

    impl Side {
        fn spec(self) -> Spec {
            match self {
                Self::Entry => Spec {
                    program: Program::Whirlpool,
                    direction: Direction::QuoteIn,
                    mode: Mode::ExactOut,
                    threshold: 100,
                    quoted_atoms: 100,
                },
                Self::Exit => Spec {
                    program: Program::RaydiumClmm,
                    direction: Direction::BaseIn,
                    mode: Mode::ExactIn,
                    threshold: 103,
                    quoted_atoms: QUOTED_RETURN,
                },
            }
        }

        /// This leg's quote: two unrelated instructions, then its swap.
        fn quote(self) -> Quote {
            const AMOUNT: u64 = 50;
            let spec = self.spec();
            let filler = |instruction: u8| Instruction {
                program_id: Pubkey::new_unique(),
                accounts: Vec::new(),
                data: vec![self as u8, instruction],
            };
            let swap = Instruction {
                program_id: spec.program.id(),
                accounts: Vec::new(),
                data: swap_data(AMOUNT, spec.threshold),
            };
            let (leg_mode, input_units, output_units) = match spec.mode {
                Mode::ExactIn => (LegMode::ExactIn, AMOUNT, spec.quoted_atoms),
                Mode::ExactOut => (LegMode::ExactOut, spec.quoted_atoms, AMOUNT),
            };
            Quote {
                settlement_is_base: false,
                program: spec.program,
                quoted_atoms: spec.quoted_atoms,
                pool: Pubkey::new_unique(),
                order: SwapOrder {
                    direction: spec.direction,
                    mode: spec.mode,
                    amount: AMOUNT,
                    other_amount_threshold: spec.threshold,
                },
                instructions: vec![filler(0), filler(1), swap],
                started: Instant::now(),
                leg: mtx_core::execution::Leg {
                    protocol: spec.program.protocol(),
                    pool: Pubkey::new_unique().to_string(),
                    input_mint: Pubkey::new_unique().to_string(),
                    output_mint: Pubkey::new_unique().to_string(),
                    mode: leg_mode,
                    input_units,
                    output_units,
                    input_decimals: None,
                    output_decimals: None,
                },
            }
        }
    }

    fn fixture() -> (TransactionPlan, VecDeque<Quote>, Policy) {
        let quotes: VecDeque<_> = Side::ALL.iter().copied().map(Side::quote).collect();
        assert_eq!(quotes.len(), Side::ALL.len());
        let instructions = quotes
            .iter()
            .flat_map(|quote| quote.instructions.clone())
            .collect();
        let plan =
            TransactionPlan::from_group(&InstructionGroup::new("synthetic", instructions), 400_000);
        let policy = Policy {
            lookup_tables: Vec::new(),
            submissions_max: 40,
            duration_ms_max: Some(300_000),
            input_atoms_max: 100,
            cost_atoms_max: 2,
            profit_atoms_min: 1,
            quote_age_ms_max: 1000,
            settlement_mint: None,
            intermediate_mint: None,
            blockhash: Default::default(),
        };
        (plan, quotes, policy)
    }

    fn token(mint: Pubkey) -> crate::venue::amm::Token {
        crate::venue::amm::Token {
            mint,
            token_program: TOKEN_PROGRAM_ID,
            vault: Pubkey::new_unique(),
            asset: mtx_core::Asset::new(mint.to_string(), "T", 9).unwrap(),
        }
    }

    fn pool() -> Pool {
        let address = Pubkey::new_unique();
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
    fn a_validated_plan_describes_its_entry_then_its_exit() {
        let (plan, quotes, policy) = fixture();
        let legs = validate_plan(&plan, &quotes, &policy, 100).unwrap().legs;
        assert_eq!(legs, [quotes[0].leg.clone(), quotes[1].leg.clone()]);
        assert_eq!(
            legs[1].output_units, QUOTED_RETURN,
            "the exit's quoted return"
        );
    }

    #[test]
    fn a_leg_names_what_it_pays_and_receives_with_the_quote_on_its_free_side() {
        let pool = pool();
        let order = |direction, mode| SwapOrder {
            direction,
            mode,
            amount: 50,
            other_amount_threshold: 40,
        };
        let sell = leg_of(&pool, order(Direction::BaseIn, Mode::ExactIn), 45);
        assert_eq!(
            (sell.input_mint.as_str(), sell.output_mint.as_str()),
            (
                pool.base.mint.to_string().as_str(),
                pool.quote.mint.to_string().as_str()
            )
        );
        assert_eq!((sell.input_units, sell.output_units), (50, 45));
        assert_eq!(sell.mode, mtx_core::execution::Mode::ExactIn);
        let buy = leg_of(&pool, order(Direction::QuoteIn, Mode::ExactOut), 55);
        assert_eq!(buy.input_mint, pool.quote.mint.to_string());
        assert_eq!((buy.input_units, buy.output_units), (55, 50));
        assert_eq!(buy.protocol, pool.program.protocol());
        assert_eq!(buy.pool, pool.address.to_string());
        assert_eq!(
            (buy.input_decimals, buy.output_decimals),
            (
                Some(pool.quote.asset.decimals),
                Some(pool.base.asset.decimals)
            )
        );
        buy.validate().unwrap();
    }

    #[test]
    fn bounded_universe_rejects_duplicates_wrong_assets_and_unverified_programs() {
        let mut pools: Vec<_> = (0..POOLS_MAX).map(|_| pool()).collect();
        assert!(validate_pools(&pools, &fixture().2).is_ok());
        assert!(validate_pools(&pools[..1], &fixture().2).is_err());
        pools.push(pool());
        assert!(validate_pools(&pools, &fixture().2).is_err());
        pools.pop();
        pools[2].address = pools[0].address;
        assert!(validate_pools(&pools, &fixture().2).is_err());
        pools[2] = pool();
        pools[2].base.mint = Pubkey::new_unique();
        assert!(validate_pools(&pools, &fixture().2).is_err());
        pools[2] = pool();
        pools[2].program = Program::MeteoraDammV2;
        assert!(
            validate_pools(&pools, &fixture().2).is_ok(),
            "DAMM v2 fills entirely"
        );
        pools[2].program = Program::PumpSwap;
        assert!(
            validate_pools(&pools, &fixture().2).is_ok(),
            "PumpSwap fills entirely"
        );
        pools[2] = pool();
        pools[2].quote.token_program = Pubkey::new_unique();
        assert!(validate_pools(&pools, &fixture().2).is_err());
    }

    #[test]
    fn only_two_complete_profitable_legs_can_leave_the_host() {
        let (mut plan, mut quotes, policy) = fixture();
        let authorized = validate_plan(&plan, &quotes, &policy, 100).unwrap().plan;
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
        let authorized = validate_plan(&plan, &quotes, &policy, 100).unwrap().plan;
        let wallet = Pubkey::new_unique();
        let tip = mtx_core::roundtrip::Tip {
            lamports: 4_000,
            settlement_units: 2,
        };
        let mut tipped = authorized.clone();
        let raised = apply_bundle(
            &mut tipped,
            Decision::Bundle {
                tip,
                account: TIP_ACCOUNTS[5],
            },
            wallet,
            exit(),
        )
        .unwrap();
        assert_eq!(raised, 105, "the minimum return rises by the tip's cost");
        assert_eq!(tipped.instructions[0], authorized.instructions[0]);
        assert_eq!(
            tipped.instructions[1].data,
            swap_data(50, 105),
            "only the exit's threshold changes"
        );
        assert_eq!(
            tipped.instructions[2],
            super::super::bundle::tip_instruction(wallet, TIP_ACCOUNTS[5], 4_000)
        );
        assert_eq!(
            tipped.submission_context.unwrap().only_route,
            Some(mtx_core::delivery::Transport::JitoBundle)
        );
        let context = tipped.submission_context.unwrap();
        assert_eq!(context.bundle_tip_lamports, Some(4_000));
        assert_eq!(
            context.priority_tip_lamports, None,
            "a Jito tip is a transfer"
        );
        let mut plain = authorized.clone();
        assert_eq!(
            apply_bundle(&mut plain, Decision::Plain, wallet, exit()),
            Ok(103)
        );
        assert_eq!(
            plain.instructions, authorized.instructions,
            "no tip, no raise"
        );
        assert_eq!(plain.submission_context.unwrap().only_route, None);
    }

    fn exit() -> Exit {
        Exit {
            program: Program::RaydiumClmm,
            return_atoms_min: 103,
            quoted_return_atoms: QUOTED_RETURN,
        }
    }

    fn bundled(tip_units: u64) -> super::super::bundle::Decision {
        super::super::bundle::Decision::Bundle {
            tip: mtx_core::roundtrip::Tip {
                lamports: 1_000,
                settlement_units: tip_units,
            },
            account: super::super::bundle::TIP_ACCOUNTS[0],
        }
    }

    #[test]
    fn a_tip_the_quote_cannot_cover_is_refused_and_nothing_is_tipped() {
        let (plan, quotes, policy) = fixture();
        let authorized = validate_plan(&plan, &quotes, &policy, 100).unwrap().plan;
        let wallet = Pubkey::new_unique();
        let mut exact = authorized.clone();
        assert_eq!(
            apply_bundle(&mut exact, bundled(3), wallet, exit()),
            Ok(QUOTED_RETURN),
            "a raise to exactly the quote passes"
        );
        let mut over = authorized.clone();
        assert!(apply_bundle(&mut over, bundled(4), wallet, exit()).is_err());
        assert_eq!(
            over.instructions, authorized.instructions,
            "refused untouched"
        );
    }

    #[test]
    fn a_harmonic_bundle_pays_its_tip_as_priority_fee_with_no_transfer() {
        use super::super::bundle::Decision;
        let (plan, quotes, policy) = fixture();
        let mut authorized = validate_plan(&plan, &quotes, &policy, 100).unwrap().plan;
        let context = authorized.submission_context.as_mut().unwrap();
        context.priority_fee_lamports_max = Some(20_000);
        context.fee_lamports_max = Some(25_000);
        let wallet = Pubkey::new_unique();
        let tip = mtx_core::roundtrip::Tip {
            lamports: 60_000,
            settlement_units: 2,
        };
        let mut tipped = authorized.clone();
        let raised = apply_bundle(
            &mut tipped,
            Decision::HarmonicBundle { tip },
            wallet,
            exit(),
        )
        .unwrap();
        assert_eq!(
            raised, 105,
            "the minimum return rises by the tip's cost, as for Jito"
        );
        assert_eq!(tipped.instructions.len(), 2, "no tip transfer");
        assert_eq!(tipped.instructions[1].data, swap_data(50, 105));
        let context = tipped.submission_context.unwrap();
        assert_eq!(context.priority_tip_lamports, Some(60_000));
        assert_eq!(
            context.bundle_tip_lamports,
            Some(60_000),
            "logged per compute unit"
        );
        assert_eq!(
            context.priority_fee_lamports_max,
            Some(80_000),
            "the cap grows by the tip"
        );
        assert_eq!(context.fee_lamports_max, Some(85_000));
        assert_eq!(
            context.only_route,
            Some(mtx_core::delivery::Transport::HarmonicBundle),
            "no hedge: its engine's route alone"
        );
        // Without priority pricing there's nothing to pay the tip with.
        let mut unpriced = validate_plan(&plan, &quotes, &policy, 100).unwrap().plan;
        assert!(
            apply_bundle(
                &mut unpriced,
                Decision::HarmonicBundle { tip },
                wallet,
                exit()
            )
            .is_err()
        );
    }

    #[test]
    fn one_opportunity_sends_one_bundle_and_a_desk_s_rate_is_capped() {
        let swap = |amount: u64| Instruction {
            program_id: Program::RaydiumClmm.id(),
            accounts: Vec::new(),
            data: swap_data(amount, 103),
        };
        let mut sent = VecDeque::new();
        let start = Instant::now();
        admit_bundle(&mut sent, &[swap(1)], start).unwrap();
        assert!(
            admit_bundle(
                &mut sent,
                &[swap(1)],
                start + std::time::Duration::from_millis(400)
            )
            .is_err(),
            "the same swaps again, a slot later"
        );
        assert_eq!(sent.len(), 1, "a refusal is not counted");
        let later = start + BUNDLE_REPEAT_WITHIN;
        admit_bundle(&mut sent, &[swap(1)], later).unwrap();
        for amount in 2..u64::try_from(BUNDLES_PER_MINUTE_MAX).unwrap() {
            admit_bundle(&mut sent, &[swap(amount)], later).unwrap();
        }
        assert!(
            admit_bundle(&mut sent, &[swap(99)], later).is_err(),
            "past the minute's cap"
        );
        // A minute on, the window has room again.
        admit_bundle(
            &mut sent,
            &[swap(99)],
            later + std::time::Duration::from_secs(60),
        )
        .unwrap();
        assert!(sent.len() <= BUNDLES_REMEMBERED_MAX);
    }

    #[test]
    fn a_threshold_is_raised_on_both_programs_and_never_lowered() {
        for program in [Program::Whirlpool, Program::RaydiumClmm] {
            let mut swap = Instruction {
                program_id: program.id(),
                accounts: Vec::new(),
                data: swap_data(50, 103),
            };
            assert!(
                raise_threshold(&mut swap, program, 103, 102).is_err(),
                "lowered"
            );
            assert!(
                raise_threshold(&mut swap, program, 104, 110).is_err(),
                "not the quoted one"
            );
            assert_eq!(swap.data, swap_data(50, 103), "a refusal writes nothing");
            raise_threshold(&mut swap, program, 103, 110).unwrap();
            assert_eq!(swap.data, swap_data(50, 110), "{program:?}");
        }
        let mut foreign = Instruction {
            program_id: Pubkey::new_unique(),
            accounts: Vec::new(),
            data: swap_data(50, 103),
        };
        assert!(raise_threshold(&mut foreign, Program::RaydiumClmm, 103, 110).is_err());
        let mut short = Instruction {
            program_id: Program::RaydiumClmm.id(),
            accounts: Vec::new(),
            data: vec![0; 20],
        };
        assert!(raise_threshold(&mut short, Program::RaydiumClmm, 103, 110).is_err());
    }

    #[test]
    fn the_tip_is_sized_on_the_quoted_surplus_not_the_guaranteed_one() {
        // A minimum return at the floor guarantees nothing above it; the
        // quote's 30,200 units above input and cost do.
        let bundle = mtx_core::roundtrip::BundleDelivery {
            jito: Some(mtx_core::tip::TipPolicy::share_of_profit(
                5_000, 1_000, 100_000,
            )),
            harmonic: None,
            otherwise: mtx_core::roundtrip::NonBundleLeader::Skip,
            blockhash: None,
            inclusion: None,
        };
        use mtx_core::tip::{Auction, TipMarket};
        let price = 200_000_000;
        assert!(
            bundle
                .tip(Auction::Jito, 10_000, price, 10_000, &TipMarket::default())
                .is_err(),
            "guaranteed surplus"
        );
        let tip = bundle
            .tip(Auction::Jito, 30_200, price, 10_000, &TipMarket::default())
            .unwrap();
        assert_eq!(
            tip.settlement_units, 10_100,
            "half of what clears the floor"
        );
        // The raised minimum then keeps the floor: input + cost + floor + tip.
        assert!(30_200 - tip.settlement_units >= 10_000);
    }

    /// A WSOL-settled pair through a token that sorts after WSOL: WSOL is
    /// the pools' base.
    fn wsol_pair() -> (Policy, Pubkey) {
        let intermediate = Pubkey::new_from_array([0xF0; 32]);
        assert!(
            intermediate > WRAPPED_SOL_MINT,
            "the token sorts after WSOL"
        );
        let policy = Policy {
            settlement_mint: Some(WRAPPED_SOL_MINT.to_string()),
            intermediate_mint: Some(intermediate.to_string()),
            ..fixture().2
        };
        (policy, intermediate)
    }

    #[test]
    fn a_wsol_pair_trades_only_its_pools_and_keeps_one_price_reference() {
        let (policy, intermediate) = wsol_pair();
        let paired = |program| Pool {
            program,
            quote: token(intermediate),
            ..pool()
        };
        let pools = [
            paired(Program::Whirlpool),
            paired(Program::RaydiumClmm),
            pool(),
        ];
        let route = validate_pools(&pools, &policy).unwrap();
        assert_eq!(
            route,
            vec![pools[0].address, pools[1].address],
            "the SOL/USDC pool is no leg"
        );
        let mut two_references = pools.to_vec();
        two_references.push(pool());
        assert!(
            validate_pools(&two_references, &policy).is_err(),
            "one reference at most"
        );
        let mut foreign = pools.to_vec();
        foreign[1].quote = token(Pubkey::new_unique());
        assert!(
            validate_pools(&foreign, &policy).is_err(),
            "another token is refused"
        );
        assert!(validate_pools(&pools[..1], &policy).is_err());
        assert!(
            validate_pools(&[pools[0].clone(), pools[2].clone()], &policy).is_err(),
            "two pools of the pair, not one and a reference"
        );
        // The first profile still refuses a pool of another pair.
        assert!(validate_pools(&pools, &fixture().2).is_err());
    }

    #[test]
    fn a_pair_settles_in_wsol_or_usdc_and_prices_wsol_fees_exactly() {
        let (policy, intermediate) = wsol_pair();
        let pair = Pair::of(&policy).unwrap();
        assert_eq!(pair.exact_units_per_sol(), Some(LAMPORTS_PER_SOL));
        assert_eq!(pair.inventory_index(), Ok(0));
        assert_eq!(Pair::FIRST.exact_units_per_sol(), None);
        assert_eq!(Pair::FIRST.inventory_index(), Ok(1));
        let other = Policy {
            settlement_mint: Some(intermediate.to_string()),
            intermediate_mint: Some(WRAPPED_SOL_MINT.to_string()),
            ..fixture().2
        };
        assert!(
            Pair::of(&other).is_err(),
            "settlement the risk inventory can't read"
        );
        let half = Policy {
            intermediate_mint: None,
            ..policy
        };
        assert!(Pair::of(&half).is_err());
    }

    #[test]
    fn a_base_settled_route_buys_the_intermediate_and_sells_it_back() {
        let (_, mut quotes, _) = fixture();
        for quote in &mut quotes {
            quote.settlement_is_base = true;
        }
        quotes[0].order.direction = Direction::BaseIn;
        quotes[1].order.direction = Direction::QuoteIn;
        let bounds = route_bounds(&quotes[0], &quotes[1]).unwrap();
        assert_eq!(bounds.intermediate_atoms, quotes[0].order.amount);
        assert_eq!(
            bounds.return_atoms_min,
            quotes[1].order.other_amount_threshold
        );
        // The quote-settled directions are refused on a base-settled pair.
        quotes[0].order.direction = Direction::QuoteIn;
        assert!(route_bounds(&quotes[0], &quotes[1]).is_err());
        quotes[0].order.direction = Direction::BaseIn;
        quotes[1].order.direction = Direction::BaseIn;
        assert!(route_bounds(&quotes[0], &quotes[1]).is_err());
        quotes[1].order.direction = Direction::QuoteIn;
        quotes[1].settlement_is_base = false;
        assert!(
            route_bounds(&quotes[0], &quotes[1]).is_err(),
            "legs agree on order"
        );
    }

    #[test]
    fn a_priority_send_pays_its_tip_as_priority_fee_over_the_usual_routes() {
        use super::super::bundle::Decision;
        let (plan, quotes, policy) = fixture();
        let mut authorized = validate_plan(&plan, &quotes, &policy, 100).unwrap().plan;
        let context = authorized.submission_context.as_mut().unwrap();
        context.priority_fee_lamports_max = Some(20_000);
        context.fee_lamports_max = Some(25_000);
        let tip = mtx_core::roundtrip::Tip {
            lamports: 60_000,
            settlement_units: 2,
        };
        let raised = apply_bundle(
            &mut authorized,
            Decision::Priority { tip },
            Pubkey::new_unique(),
            exit(),
        )
        .unwrap();
        assert_eq!(
            raised, 105,
            "a lost race reverts below the floor plus the tip"
        );
        assert_eq!(authorized.instructions.len(), 2, "no tip transfer");
        assert_eq!(authorized.instructions[1].data, swap_data(50, 105));
        let context = authorized.submission_context.unwrap();
        assert_eq!(context.priority_tip_lamports, Some(60_000));
        assert_eq!(context.priority_fee_lamports_max, Some(80_000));
        assert_eq!(context.fee_lamports_max, Some(85_000));
        assert_eq!(context.only_route, None, "the strategy's usual routes");
    }

    fn swap_on(program: Program, data: Vec<u8>) -> Instruction {
        Instruction {
            program_id: program.id(),
            accounts: vec![],
            data,
        }
    }

    #[test]
    fn each_leg_program_proves_it_fills_entirely() {
        let mut damm = swap_data(50, 100)[..24].to_vec();
        damm.push(0);
        assert!(fills_entirely(
            Program::MeteoraDammV2,
            &swap_on(Program::MeteoraDammV2, damm.clone())
        ));
        damm[DAMM_MODE_BYTE] = 2;
        assert!(fills_entirely(
            Program::MeteoraDammV2,
            &swap_on(Program::MeteoraDammV2, damm.clone())
        ));
        damm[DAMM_MODE_BYTE] = DAMM_PARTIAL_FILL;
        assert!(
            !fills_entirely(
                Program::MeteoraDammV2,
                &swap_on(Program::MeteoraDammV2, damm)
            ),
            "partial fill"
        );
        let pump = swap_data(50, 100)[..24].to_vec();
        assert!(fills_entirely(
            Program::PumpSwap,
            &swap_on(Program::PumpSwap, pump.clone())
        ));
        let mut longer = pump;
        longer.push(1);
        assert!(!fills_entirely(
            Program::PumpSwap,
            &swap_on(Program::PumpSwap, longer)
        ));
        let mut dlmm = swap_data(50, 100)[..24].to_vec();
        dlmm.extend_from_slice(&0_u32.to_le_bytes());
        assert!(fills_entirely(
            Program::MeteoraDlmm,
            &swap_on(Program::MeteoraDlmm, dlmm.clone())
        ));
        dlmm.push(0);
        assert!(
            !fills_entirely(Program::MeteoraDlmm, &swap_on(Program::MeteoraDlmm, dlmm)),
            "hook accounts"
        );
        let mut limited = swap_data(50, 100);
        assert!(fills_entirely(
            Program::RaydiumClmm,
            &swap_on(Program::RaydiumClmm, limited.clone())
        ));
        limited[30] = 1;
        assert!(
            !fills_entirely(
                Program::RaydiumClmm,
                &swap_on(Program::RaydiumClmm, limited)
            ),
            "a price limit"
        );
    }

    #[test]
    fn pumpswap_and_damm_close_a_route_and_take_a_raised_minimum() {
        let (_, mut quotes, _) = fixture();
        for exit in [Program::PumpSwap, Program::MeteoraDammV2] {
            quotes[1].program = exit;
            assert!(
                route_bounds(&quotes[0], &quotes[1]).is_ok(),
                "{exit:?} exits"
            );
            let data = if exit == Program::PumpSwap {
                swap_data(50, 103)[..24].to_vec()
            } else {
                let mut data = swap_data(50, 103)[..24].to_vec();
                data.push(0);
                data
            };
            let mut swap = swap_on(exit, data);
            raise_threshold(&mut swap, exit, 103, 110).unwrap();
            assert_eq!(&swap.data[THRESHOLD_BYTES], &110_u64.to_le_bytes());
            assert!(
                raise_threshold(&mut swap, exit, 110, 109).is_err(),
                "never lowered"
            );
        }
        quotes[1].program = Program::Whirlpool;
        assert!(
            route_bounds(&quotes[0], &quotes[1]).is_err(),
            "Orca can stop short"
        );
        // A base-settled route exits by buying the base back: on PumpSwap that
        // is the exact-quote-in buy, which may leave a few atoms unspent.
        for quote in &mut quotes {
            quote.settlement_is_base = true;
        }
        quotes[0].order.direction = Direction::BaseIn;
        quotes[1].order.direction = Direction::QuoteIn;
        quotes[1].program = Program::PumpSwap;
        assert!(
            route_bounds(&quotes[0], &quotes[1]).is_err(),
            "PumpSwap's buy doesn't close"
        );
        quotes[1].program = Program::MeteoraDlmm;
        assert!(route_bounds(&quotes[0], &quotes[1]).is_ok());
    }
}
