//! The best two-pool cycle through one token: buy it on one pool with the
//! settlement token, sell what was bought on another for the settlement
//! token. Pure: exact quotes on the states it is given, no reads, no sends.
//!
//! An entry buys one of two ways ([`Entry`]):
//! - an exact intermediate amount (exact output), so the exit sells
//!   exactly what was bought and leaves nothing behind;
//! - with an exact settlement input, where the venue can't quote an exact
//!   output (Meteora DLMM) or refuses one (a Token-2022 mint charging a
//!   transfer fee on Meteora DAMM v2). Its quote's output is what arrives,
//!   net of the token's transfer fee; the entry's minimum output is that
//!   amount and the exit sells exactly it. A fill better than quoted leaves
//!   the difference behind in the token account.
//!
//! Both sizings run where both apply and the better cycle wins, the exact
//! output on a tie. The exit's program must fill its whole input or revert,
//! which is why an Orca Whirlpool (partial fills at its price boundary)
//! never closes a cycle and a PumpSwap pool closes one only by selling its
//! base.

use crate::venue::amm::{Direction, Mode, Pool, Program, Quoted, State};

/// Profit evaluations one cycle's sizing takes at most: a golden-section
/// search narrows the range by 0.618 each step, so 40 steps resolve a
/// trade of up to 2^64 atoms to under one part in 10^8 of its range.
pub const SIZING_STEPS_MAX: u32 = 40;
/// The smallest intermediate amount sized: below a few atoms rounding
/// dominates every venue's math.
pub const INTERMEDIATE_ATOMS_MIN: u64 = 16;
/// The search starts this many times below the largest affordable amount:
/// past 2^20 down, a cycle's profit is dust at any price.
const RANGE_SPAN_LOG2: u32 = 20;
/// Sizing stops once the range is within this share of its upper end: one
/// part in 100,000 (0.1 bp of the input), where a further step changes the
/// profit by less than the price moves between two quotes. Golden-section
/// steps to it are about 24, against 40 to resolve the whole range.
const SIZING_RESOLUTION: u64 = 100_000;
/// The probe a route's edge is judged at before it is sized: this many
/// times below the budget. A round trip's cost is convex in its size, so its
/// profit is concave from 0: if it loses at the probe it loses at every
/// larger size, and smaller ones are dust.
const EDGE_PROBE_SHIFT: u32 = 10;
/// The probe's floor in settlement atoms, so rounding (an atom of the
/// intermediate token) doesn't decide it.
const EDGE_PROBE_ATOMS_MIN: u64 = 10_000;

thread_local! {
    /// Quotes taken on this thread, for a trigger's count ([`quotes_taken`]).
    static QUOTES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Quotes this thread's sizing has taken since the last call: a trigger's
/// search runs on one thread, so the desk reads it around the search.
pub fn quotes_taken() -> u64 {
    QUOTES.with(|quotes| quotes.replace(0))
}

/// `state`'s quote, counted.
fn quote(
    state: &State,
    address: &solana_pubkey::Pubkey,
    direction: Direction,
    mode: Mode,
    amount: u64,
) -> crate::venue::SeatResult<Quoted> {
    QUOTES.with(|quotes| quotes.set(quotes.get().saturating_add(1)));
    state.quote(address, direction, mode, amount)
}

/// One pool of a cycle, on the state it is quoted at.
#[derive(Clone, Copy)]
pub struct Leg<'a> {
    pub pool: &'a Pool,
    pub state: &'a State,
    /// Whether the pool lists the settlement token as its base.
    pub settlement_is_base: bool,
}

/// How a cycle's entry buys the intermediate token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    /// An exact intermediate amount, paying at most a settlement amount.
    ExactOut,
    /// An exact settlement amount, receiving at least an intermediate one.
    ExactIn,
}

/// A sized cycle and its two quotes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cycle {
    /// How the entry buys.
    pub entry_mode: Entry,
    /// Intermediate atoms bought, then sold.
    pub intermediate_atoms: u64,
    /// Settlement atoms the entry pays.
    pub input_atoms: u64,
    /// Settlement atoms the exit returns.
    pub return_atoms: u64,
    pub entry: Quoted,
    pub exit: Quoted,
}

impl Cycle {
    /// What the cycle makes before fees, in settlement atoms.
    pub fn gross(&self) -> u64 {
        self.return_atoms.saturating_sub(self.input_atoms)
    }
}

/// The direction an entry pays the settlement token in.
fn entry_direction(leg: Leg<'_>) -> Direction {
    if leg.settlement_is_base {
        Direction::BaseIn
    } else {
        Direction::QuoteIn
    }
}

/// The direction an exit pays the intermediate token in.
fn exit_direction(leg: Leg<'_>) -> Direction {
    if leg.settlement_is_base {
        Direction::QuoteIn
    } else {
        Direction::BaseIn
    }
}

/// Whether a pool of `program` refuses a partial fill of the exact input a
/// cycle's exit pays, so it can close a cycle. A PumpSwap pool fills an
/// exact input entirely only selling its base.
pub fn closes(program: Program, settlement_is_base: bool) -> bool {
    fills_exact_in(program, !settlement_is_base)
}

/// Whether a pool of `program` fills an exact input entirely or reverts,
/// selling its base when `sells_base`: what every hop after the first must
/// do, because the next hop's amount is fixed when the transaction is
/// built. An Orca Whirlpool may stop at its price boundary; a PumpSwap
/// pool fills an exact input entirely only selling its base.
pub fn fills_exact_in(program: Program, sells_base: bool) -> bool {
    match program {
        Program::RaydiumClmm | Program::MeteoraDammV2 | Program::MeteoraDlmm => true,
        Program::PumpSwap => sells_base,
        Program::Whirlpool => false,
    }
}

/// Hops a chained cycle takes at most: settlement, a token, a bridge
/// token, settlement. A fourth hop wouldn't fit a transaction.
pub const HOPS_MAX: usize = 3;

/// One swap of a chained cycle: `direction` on `pool` at `state`.
#[derive(Clone, Copy)]
pub struct Hop<'a> {
    pub pool: &'a Pool,
    pub state: &'a State,
    pub direction: Direction,
}

/// A sized chain of exact-input swaps from the settlement token back to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chain {
    /// What each hop pays in, then what the last returns: one more than
    /// the hops.
    pub amounts: Vec<u64>,
    /// Each hop's quote.
    pub quotes: Vec<Quoted>,
}

impl Chain {
    pub fn input_atoms(&self) -> u64 {
        self.amounts[0]
    }

    pub fn return_atoms(&self) -> u64 {
        *self.amounts.last().expect("a chain has amounts")
    }

    /// What the chain makes before fees, in settlement atoms.
    pub fn gross(&self) -> u64 {
        self.return_atoms().saturating_sub(self.input_atoms())
    }
}

/// `input` settlement atoms paid into `hops` in turn, each hop selling all
/// that the one before delivered.
fn evaluate_chain(hops: &[Hop<'_>], input: u64) -> Option<Chain> {
    assert!((2..=HOPS_MAX).contains(&hops.len()), "a chain's length");
    let mut amounts = Vec::with_capacity(hops.len() + 1);
    let mut quotes = Vec::with_capacity(hops.len());
    amounts.push(input);
    for hop in hops {
        let paid = *amounts.last().expect("pushed above");
        let quoted = quote(
            hop.state,
            &hop.pool.address,
            hop.direction,
            Mode::ExactIn,
            paid,
        )
        .ok()?;
        assert_eq!(quoted.amount_in, paid, "an exact input fills exactly");
        if quoted.amount_out < INTERMEDIATE_ATOMS_MIN {
            return None;
        }
        amounts.push(quoted.amount_out);
        quotes.push(quoted);
    }
    Some(Chain { amounts, quotes })
}

/// The most profitable chain through `hops` that pays at most
/// `input_atoms_max`, if any makes money before fees. Every hop after the
/// first must fill its exact input entirely ([`fills_exact_in`]).
pub fn best_chain(hops: &[Hop<'_>], input_atoms_max: u64) -> Option<Chain> {
    assert!((2..=HOPS_MAX).contains(&hops.len()), "a chain's length");
    if input_atoms_max == 0 {
        return None;
    }
    let fills = hops[1..]
        .iter()
        .all(|hop| fills_exact_in(hop.pool.program, hop.direction == Direction::BaseIn));
    if !fills {
        return None;
    }
    if !has_edge(input_atoms_max, |probe| {
        evaluate_chain(hops, probe).map(|chain| (chain.input_atoms(), chain.return_atoms()))
    }) {
        return None;
    }
    let low = (input_atoms_max >> RANGE_SPAN_LOG2).max(1);
    search(
        low,
        input_atoms_max,
        |input| evaluate_chain(hops, input),
        |chain| i128::from(chain.return_atoms()) - i128::from(chain.input_atoms()),
    )
}

/// The most an intermediate hop's minimum gives up, in parts per million:
/// past 5% a cycle's margin is gone many times over.
pub const TOLERANCE_PPM_MAX: u64 = 50_000;
/// Steps of the bisection that finds the tolerance: 16 halvings of
/// [`TOLERANCE_PPM_MAX`] resolve it to under one part per million.
const TOLERANCE_STEPS_MAX: u32 = 16;
const PPM: u64 = 1_000_000;

/// A chain of exact-input hops whose intermediate hops accept a little
/// less than quoted: each hop after the first sells the minimum the one
/// before must deliver, not its quote. A trade ahead of the cycle that
/// moves an entry or middle pool by a hair then still lets the cycle
/// land; at quoted prices the difference stays behind in the
/// intermediate token's account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tolerant {
    /// What each hop pays in: the input, then each intermediate minimum.
    pub sells: Vec<u64>,
    /// The least each hop but the last must deliver.
    pub minimums: Vec<u64>,
    /// What the last hop returns at quoted prices, selling the last
    /// minimum.
    pub return_atoms: u64,
    /// Each hop's quote for what it sells.
    pub quotes: Vec<Quoted>,
    /// Each intermediate minimum's share below its hop's quote.
    pub tolerance_ppm: u64,
}

/// `hops` paid `input`, each intermediate hop's minimum `tolerance_ppm`
/// below its quote and the next hop selling that minimum.
fn with_tolerance(hops: &[Hop<'_>], input: u64, tolerance_ppm: u64) -> Option<Tolerant> {
    assert!(tolerance_ppm <= TOLERANCE_PPM_MAX, "a bounded tolerance");
    let last = hops.len() - 1;
    let mut sells = Vec::with_capacity(hops.len());
    let mut minimums = Vec::with_capacity(last);
    let mut quotes = Vec::with_capacity(hops.len());
    sells.push(input);
    for (at, hop) in hops.iter().enumerate() {
        let paid = sells[at];
        let quoted = quote(
            hop.state,
            &hop.pool.address,
            hop.direction,
            Mode::ExactIn,
            paid,
        )
        .ok()?;
        assert_eq!(quoted.amount_in, paid, "an exact input fills exactly");
        let delivered = quoted.amount_out;
        quotes.push(quoted);
        if at == last {
            return Some(Tolerant {
                sells,
                minimums,
                return_atoms: delivered,
                quotes,
                tolerance_ppm,
            });
        }
        let kept = u128::from(delivered) * u128::from(PPM - tolerance_ppm) / u128::from(PPM);
        let minimum = u64::try_from(kept).expect("at most the quote");
        if minimum < INTERMEDIATE_ATOMS_MIN {
            return None;
        }
        minimums.push(minimum);
        sells.push(minimum);
    }
    unreachable!("the last hop returns")
}

/// The chain `hops` paid `input` with the largest intermediate tolerance
/// that still returns `return_target` at quoted prices: a cycle's margin
/// over its floor shared between a move ahead of an intermediate hop and
/// one ahead of the last. With no room, no tolerance: every intermediate
/// hop must deliver its quote, as the chain was found. `None` when the
/// hops don't quote `input`.
pub fn tolerant(hops: &[Hop<'_>], input: u64, return_target: u64) -> Option<Tolerant> {
    assert!((2..=HOPS_MAX).contains(&hops.len()), "a chain's length");
    let exact = with_tolerance(hops, input, 0)?;
    if exact.return_atoms <= return_target {
        return Some(exact);
    }
    let fits = |tolerance_ppm| {
        with_tolerance(hops, input, tolerance_ppm)
            .filter(|chain| chain.return_atoms >= return_target)
    };
    if let Some(widest) = fits(TOLERANCE_PPM_MAX) {
        return Some(widest);
    }
    // The return falls as the tolerance grows: bisect between one that
    // fits (`low`) and one that doesn't (`high`).
    let (mut low, mut high, mut best) = (0, TOLERANCE_PPM_MAX, exact);
    for _ in 0..TOLERANCE_STEPS_MAX {
        if high - low <= 1 {
            break;
        }
        let middle = low + (high - low) / 2;
        match fits(middle) {
            Some(chain) => {
                low = middle;
                best = chain;
            }
            None => high = middle,
        }
    }
    assert!(best.return_atoms >= return_target, "the target is kept");
    assert!(best.tolerance_ppm <= TOLERANCE_PPM_MAX);
    Some(best)
}

/// `amount` intermediate atoms bought on `entry` and sold on `exit`.
fn evaluate(entry: Leg<'_>, exit: Leg<'_>, amount: u64) -> Option<Cycle> {
    let bought = quote(
        entry.state,
        &entry.pool.address,
        entry_direction(entry),
        Mode::ExactOut,
        amount,
    )
    .ok()?;
    let sold = quote(
        exit.state,
        &exit.pool.address,
        exit_direction(exit),
        Mode::ExactIn,
        amount,
    )
    .ok()?;
    assert_eq!(bought.amount_out, amount, "an exact output fills exactly");
    assert_eq!(sold.amount_in, amount, "an exact input fills exactly");
    Some(Cycle {
        entry_mode: Entry::ExactOut,
        intermediate_atoms: amount,
        input_atoms: bought.amount_in,
        return_atoms: sold.amount_out,
        entry: bought,
        exit: sold,
    })
}

/// `input` settlement atoms paid on `entry` for the intermediate token,
/// and all that arrives sold on `exit`.
fn evaluate_in(entry: Leg<'_>, exit: Leg<'_>, input: u64) -> Option<Cycle> {
    let bought = quote(
        entry.state,
        &entry.pool.address,
        entry_direction(entry),
        Mode::ExactIn,
        input,
    )
    .ok()?;
    if bought.amount_out < INTERMEDIATE_ATOMS_MIN {
        return None;
    }
    let sold = quote(
        exit.state,
        &exit.pool.address,
        exit_direction(exit),
        Mode::ExactIn,
        bought.amount_out,
    )
    .ok()?;
    assert_eq!(bought.amount_in, input, "an exact input fills exactly");
    assert_eq!(
        sold.amount_in, bought.amount_out,
        "the exit sells what arrived"
    );
    Some(Cycle {
        entry_mode: Entry::ExactIn,
        intermediate_atoms: bought.amount_out,
        input_atoms: input,
        return_atoms: sold.amount_out,
        entry: bought,
        exit: sold,
    })
}

/// A round trip of exactly `probe` settlement atoms, buying on `entry` and
/// selling on `exit`: what it returns over its input, in bps, negative for
/// a loss. A scan's measure of how close a pair is to paying when no cycle
/// does. `None` when either leg doesn't quote or the exit can't close.
pub fn margin_bps(entry: Leg<'_>, exit: Leg<'_>, probe: u64) -> Option<i64> {
    assert!(probe > 0, "a probe pays something");
    if !closes(exit.pool.program, exit.settlement_is_base) {
        return None;
    }
    let cycle = evaluate_in(entry, exit, probe)?;
    let gain = i128::from(cycle.return_atoms) - i128::from(cycle.input_atoms);
    let bps = gain * 10_000 / i128::from(probe);
    Some(i64::try_from(bps).expect("a probe's margin in bps fits"))
}

/// The signed profit of a cycle, or the worst value for one that costs
/// more than `input_atoms_max`.
fn profit(cycle: &Cycle, input_atoms_max: u64) -> i128 {
    if cycle.input_atoms <= input_atoms_max {
        i128::from(cycle.return_atoms) - i128::from(cycle.input_atoms)
    } else {
        i128::MIN
    }
}

/// The most profitable cycle buying on `entry` and selling on `exit` that
/// pays at most `input_atoms_max`, if any makes money before fees: the
/// better of an exact-output and an exact-input entry where both quote,
/// the exact output on a tie.
pub fn best(entry: Leg<'_>, exit: Leg<'_>, input_atoms_max: u64) -> Option<Cycle> {
    assert_ne!(
        entry.pool.address, exit.pool.address,
        "a cycle crosses two pools"
    );
    if !closes(exit.pool.program, exit.settlement_is_base) || input_atoms_max == 0 {
        return None;
    }
    if !has_edge(input_atoms_max, |probe| {
        evaluate_in(entry, exit, probe).map(|cycle| (cycle.input_atoms, cycle.return_atoms))
    }) {
        return None;
    }
    let exact_out = best_exact_out(entry, exit, input_atoms_max);
    // The exact-input entry only where the exact output can't stand alone:
    // a venue that doesn't quote it, a DLMM pair, or a Token-2022 mint whose
    // transfer fee an exact output prices differently.
    let needs_exact_in = exact_out.is_none()
        || entry.pool.program == Program::MeteoraDlmm
        || [entry.pool, exit.pool].iter().any(|pool| {
            [&pool.base, &pool.quote]
                .iter()
                .any(|token| token.token_program == mtx_kit::token::TOKEN_2022_PROGRAM_ID)
        });
    let exact_in = if needs_exact_in {
        best_exact_in(entry, exit, input_atoms_max)
    } else {
        None
    };
    match (exact_out, exact_in) {
        (Some(out), Some(inp)) => Some(if inp.gross() > out.gross() { inp } else { out }),
        (out, inp) => out.or(inp),
    }
}

/// Whether a route can gain at all: a round trip of a small probe
/// ([`EDGE_PROBE_SHIFT`], [`EDGE_PROBE_ATOMS_MIN`]) returns more than it
/// paid. `round_trip` pays `probe` and gives what it paid and what came
/// back, `None` when it can't be quoted, which keeps the route: only a
/// quoted loss prunes it.
fn has_edge(input_atoms_max: u64, round_trip: impl Fn(u64) -> Option<(u64, u64)>) -> bool {
    let probe = (input_atoms_max >> EDGE_PROBE_SHIFT)
        .max(EDGE_PROBE_ATOMS_MIN)
        .min(input_atoms_max);
    assert!(probe > 0, "a probe pays something");
    match round_trip(probe) {
        Some((paid, returned)) => returned > paid,
        None => true,
    }
}

/// The amount in `[low, high]` that maximises `profit` of what `evaluate`
/// returns, by golden-section search over at most [`SIZING_STEPS_MAX`]
/// evaluations, with the upper edge tried too: a curve's best is often at
/// the budget. Only a positive profit is returned.
fn search<T>(
    low: u64,
    high: u64,
    evaluate: impl Fn(u64) -> Option<T>,
    profit: impl Fn(&T) -> i128,
) -> Option<T> {
    search_to(low, high, SIZING_RESOLUTION, evaluate, profit)
}

/// [`search`], stopping once the range is within `1 / resolution` of its
/// upper end (and at 2 atoms, and at [`SIZING_STEPS_MAX`] at most).
fn search_to<T>(
    low: u64,
    high: u64,
    resolution: u64,
    evaluate: impl Fn(u64) -> Option<T>,
    profit: impl Fn(&T) -> i128,
) -> Option<T> {
    assert!(low <= high, "a search range");
    assert!(resolution > 0, "a resolution");
    let close_enough = (high / resolution).max(2);
    let score = |found: &Option<T>| found.as_ref().map_or(i128::MIN, &profit);
    let (mut low, mut high) = (low, high);
    const INVERSE_PHI: f64 = 0.618_033_988_749_894_9;
    let probe = |low: u64, high: u64, share: f64| {
        let span = (high - low) as f64;
        low + (span * share) as u64
    };
    let mut a = probe(low, high, 1.0 - INVERSE_PHI);
    let mut b = probe(low, high, INVERSE_PHI);
    let mut at_a = evaluate(a);
    let mut at_b = evaluate(b);
    let mut steps = 2u32;
    while high - low > close_enough && steps < SIZING_STEPS_MAX {
        if score(&at_a) >= score(&at_b) {
            high = b;
            b = a;
            at_b = at_a;
            a = probe(low, high, 1.0 - INVERSE_PHI);
            at_a = evaluate(a);
        } else {
            low = a;
            a = b;
            at_a = at_b;
            b = probe(low, high, INVERSE_PHI);
            at_b = evaluate(b);
        }
        steps += 1;
    }
    assert!(steps <= SIZING_STEPS_MAX, "sizing is bounded");
    [at_a, at_b, evaluate(high)]
        .into_iter()
        .flatten()
        .filter(|found| profit(found) > 0)
        .max_by_key(|found| profit(found))
}

/// The best cycle whose entry buys an exact intermediate amount, if the
/// entry's venue quotes exact outputs.
fn best_exact_out(entry: Leg<'_>, exit: Leg<'_>, input_atoms_max: u64) -> Option<Cycle> {
    // The largest affordable amount: what the whole budget buys.
    let affordable = quote(
        entry.state,
        &entry.pool.address,
        entry_direction(entry),
        Mode::ExactIn,
        input_atoms_max,
    )
    .ok()?
    .amount_out;
    if affordable < INTERMEDIATE_ATOMS_MIN {
        return None;
    }
    // A venue that can't buy an exact output (or not of this mint) refuses
    // its quote: no exact-output cycle there.
    quote(
        entry.state,
        &entry.pool.address,
        entry_direction(entry),
        Mode::ExactOut,
        INTERMEDIATE_ATOMS_MIN,
    )
    .ok()?;
    let low = (affordable >> RANGE_SPAN_LOG2).max(INTERMEDIATE_ATOMS_MIN);
    search(
        low,
        affordable,
        |amount| evaluate(entry, exit, amount),
        |cycle| profit(cycle, input_atoms_max),
    )
}

/// The best cycle whose entry pays an exact settlement amount.
fn best_exact_in(entry: Leg<'_>, exit: Leg<'_>, input_atoms_max: u64) -> Option<Cycle> {
    let low = (input_atoms_max >> RANGE_SPAN_LOG2).max(1);
    search(
        low,
        input_atoms_max,
        |input| evaluate_in(entry, exit, input),
        |cycle| profit(cycle, input_atoms_max),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::venue::amm::tests::{damm_chains, dlmm_chain, pumpswap_chain};

    const WSOL: solana_pubkey::Pubkey =
        solana_pubkey::pubkey!("So11111111111111111111111111111111111111112");

    async fn read(
        chain: &dyn mtx_kit::chain::ChainClient,
        instrument: &mtx_core::mandate::MarketRef,
    ) -> (Pool, State) {
        let pool = Pool::read(chain, instrument).await.expect("pool");
        let state = State::read(chain, &pool).await.expect("state");
        (pool, state)
    }

    /// The same pool twice, the copy moved by a large swap paying `pays`:
    /// two venues disagreeing on the price, as a trigger leaves them.
    fn moved(pool: &Pool, state: &State, pays: Direction, atoms: u64) -> (Pool, State) {
        let mut copy = pool.clone();
        copy.address = solana_pubkey::Pubkey::new_unique();
        let mut moved = state.clone();
        let quoted = moved
            .quote(&pool.address, pays, Mode::ExactIn, atoms)
            .expect("trigger");
        moved.advance(&quoted).expect("advance");
        (copy, moved)
    }

    #[tokio::test]
    async fn a_pumpswap_dislocation_is_sized_to_its_best_under_the_budget() {
        let (chain, instrument) = pumpswap_chain();
        let (pool, state) = read(&*chain, &instrument).await;
        assert_eq!(pool.quote.mint, WSOL, "a SOL-quoted pool");
        let settlement_is_base = false;
        // A large sale of the token makes the copy cheap: buy there, sell here.
        let base_atoms = 10u64.pow(u32::from(pool.base.asset.decimals)) * 1_000_000;
        let (cheap_pool, cheap) = moved(&pool, &state, Direction::BaseIn, base_atoms);
        let entry = Leg {
            pool: &cheap_pool,
            state: &cheap,
            settlement_is_base,
        };
        let exit = Leg {
            pool: &pool,
            state: &state,
            settlement_is_base,
        };
        let budget = 100_000_000; // 0.1 SOL
        let cycle = best(entry, exit, budget).expect("a profitable cycle");
        assert!(cycle.input_atoms <= budget, "never past the budget");
        assert!(cycle.return_atoms > cycle.input_atoms, "it makes money");
        // No grid point beats the search by more than a hair.
        let grid_best = (1..=64u64)
            .filter_map(|i| evaluate(entry, exit, cycle.intermediate_atoms.max(1) / 32 * i))
            .filter(|c| c.input_atoms <= budget)
            .map(|c| i128::from(c.return_atoms) - i128::from(c.input_atoms))
            .max()
            .expect("grid");
        let found = i128::from(cycle.gross());
        assert!(
            found * 1_000 >= grid_best * 999,
            "search {found} vs grid {grid_best}"
        );
        // The other way round loses: no cycle.
        assert!(best(exit, entry, budget).is_none());
        assert!(best(entry, exit, 0).is_none(), "no budget, no cycle");
        // A probe measures both: a gain one way, a loss the other.
        let gain = margin_bps(entry, exit, 10_000_000).expect("quotes");
        let loss = margin_bps(exit, entry, 10_000_000).expect("quotes");
        assert!(gain > 0 && loss < 0, "gain {gain} bps, loss {loss} bps");
    }

    /// The coarser sizing stops early and stays within its resolution of a
    /// search run to the atom, with fewer quotes; a route with no edge is
    /// pruned before any sizing, and one with an edge never is.
    #[tokio::test]
    #[ignore = "a benchmark: run it in release"]
    async fn sizing_cost() {
        const ROUNDS: u32 = 2_000;
        let (chain, instrument) = pumpswap_chain();
        let (pool, state) = read(&*chain, &instrument).await;
        let base_atoms = 10u64.pow(u32::from(pool.base.asset.decimals)) * 1_000_000;
        let (cheap_pool, cheap) = moved(&pool, &state, Direction::BaseIn, base_atoms);
        let leg = |pool, state| Leg {
            pool,
            state,
            settlement_is_base: false,
        };
        let (entry, exit) = (leg(&cheap_pool, &cheap), leg(&pool, &state));
        let budget = 100_000_000_000;
        let low = (budget >> RANGE_SPAN_LOG2).max(1);
        let time = |label: &str, work: &dyn Fn()| {
            quotes_taken();
            let started = std::time::Instant::now();
            for _ in 0..ROUNDS {
                work();
            }
            let micros = started.elapsed().as_secs_f64() * 1e6 / f64::from(ROUNDS);
            let quotes = quotes_taken() / u64::from(ROUNDS);
            println!("{label}: {micros:.1} us, {quotes} quotes");
        };
        let size = |resolution: u64, entry: Leg, exit: Leg| {
            search_to(
                low,
                budget,
                resolution,
                |input| evaluate_in(entry, exit, input),
                |cycle| profit(cycle, budget),
            )
        };
        time("sized to the atom", &|| {
            std::hint::black_box(size(u64::MAX, entry, exit));
        });
        time("sized to 0.1 bp", &|| {
            std::hint::black_box(size(SIZING_RESOLUTION, entry, exit));
        });
        time("no edge, sized to the atom", &|| {
            std::hint::black_box(size(u64::MAX, exit, entry));
        });
        time("no edge, probed", &|| {
            std::hint::black_box(has_edge(budget, |probe| {
                evaluate_in(exit, entry, probe).map(|c| (c.input_atoms, c.return_atoms))
            }));
        });
    }

    #[tokio::test]
    async fn sizing_stops_at_its_resolution_and_a_route_without_edge_is_pruned() {
        let (chain, instrument) = pumpswap_chain();
        let (pool, state) = read(&*chain, &instrument).await;
        let settlement_is_base = false;
        let base_atoms = 10u64.pow(u32::from(pool.base.asset.decimals)) * 1_000_000;
        let (cheap_pool, cheap) = moved(&pool, &state, Direction::BaseIn, base_atoms);
        let entry = Leg {
            pool: &cheap_pool,
            state: &cheap,
            settlement_is_base,
        };
        let exit = Leg {
            pool: &pool,
            state: &state,
            settlement_is_base,
        };
        let budget = 100_000_000_000;
        let low = (budget >> RANGE_SPAN_LOG2).max(1);
        let run = |resolution: u64| {
            quotes_taken();
            let found = search_to(
                low,
                budget,
                resolution,
                |input| evaluate_in(entry, exit, input),
                |cycle| profit(cycle, budget),
            )
            .expect("a profitable cycle");
            (found.gross(), quotes_taken())
        };
        let (coarse, coarse_quotes) = run(SIZING_RESOLUTION);
        let (fine, fine_quotes) = run(u64::MAX);
        assert!(
            coarse_quotes < fine_quotes,
            "{coarse_quotes} vs {fine_quotes} quotes"
        );
        let allowed = budget / SIZING_RESOLUTION;
        assert!(
            fine.saturating_sub(coarse) <= allowed,
            "coarse {coarse} within {allowed} of the atom's {fine}"
        );
        // An edge: kept and sized. The other way round: pruned, and indeed
        // nothing pays there at any size.
        assert!(has_edge(budget, |probe| evaluate_in(entry, exit, probe)
            .map(|c| (c.input_atoms, c.return_atoms))));
        assert!(!has_edge(budget, |probe| evaluate_in(exit, entry, probe)
            .map(|c| (c.input_atoms, c.return_atoms))));
        let unpruned = search_to(
            low,
            budget,
            u64::MAX,
            |input| evaluate_in(exit, entry, input),
            |cycle| profit(cycle, budget),
        );
        assert!(
            unpruned.is_none(),
            "the pruned route had no profitable size"
        );
        // A route that can't be quoted isn't pruned: only a quoted loss is.
        assert!(has_edge(budget, |_| None));
    }

    #[tokio::test]
    async fn a_damm_dislocation_cycles_and_an_orca_exit_never_closes() {
        let (chain, instrument) = damm_chains().remove(0);
        let (pool, state) = read(&*chain, &instrument).await;
        let settlement_is_base = pool.base.mint == WSOL;
        let other_in = if settlement_is_base {
            Direction::QuoteIn
        } else {
            Direction::BaseIn
        };
        let token = if settlement_is_base {
            &pool.quote
        } else {
            &pool.base
        };
        let atoms = 10u64.pow(u32::from(token.asset.decimals)) * 1_000;
        let (cheap_pool, cheap) = moved(&pool, &state, other_in, atoms);
        let entry = Leg {
            pool: &cheap_pool,
            state: &cheap,
            settlement_is_base,
        };
        let exit = Leg {
            pool: &pool,
            state: &state,
            settlement_is_base,
        };
        if let Some(cycle) = best(entry, exit, 1_000_000_000) {
            assert!(cycle.return_atoms > cycle.input_atoms);
            assert!(cycle.input_atoms <= 1_000_000_000);
        }
        let mut orca = pool.clone();
        orca.program = Program::Whirlpool;
        let exit = Leg {
            pool: &orca,
            state: &state,
            settlement_is_base,
        };
        assert!(
            !closes(orca.program, settlement_is_base),
            "an Orca exit may fill partly"
        );
        assert!(best(entry, exit, 1_000_000_000).is_none());
    }

    #[tokio::test]
    async fn a_dlmm_pair_opens_a_cycle_with_an_exact_input() {
        let (chain, instrument) = dlmm_chain();
        let (pool, state) = read(&*chain, &instrument).await;
        // Settle in the quote: the base is the cycle's token.
        let settlement_is_base = false;
        let base_atoms = 10u64.pow(u32::from(pool.base.asset.decimals));
        // A large sale of the base makes the copy cheap: buy there, sell here.
        let (cheap_pool, cheap) = moved(&pool, &state, Direction::BaseIn, base_atoms * 5_000);
        let entry = Leg {
            pool: &cheap_pool,
            state: &cheap,
            settlement_is_base,
        };
        let exit = Leg {
            pool: &pool,
            state: &state,
            settlement_is_base,
        };
        assert!(
            cheap
                .quote(&cheap_pool.address, Direction::QuoteIn, Mode::ExactOut, 16)
                .is_err(),
            "a DLMM pair buys no exact output"
        );
        let budget = 10u64.pow(u32::from(pool.quote.asset.decimals));
        let cycle = best(entry, exit, budget).expect("a profitable cycle");
        assert_eq!(cycle.entry_mode, Entry::ExactIn);
        assert!(cycle.input_atoms <= budget, "never past the budget");
        assert_eq!(cycle.entry.amount_in, cycle.input_atoms);
        assert_eq!(
            cycle.exit.amount_in, cycle.intermediate_atoms,
            "the exit sells what arrived"
        );
        assert!(cycle.return_atoms > cycle.input_atoms, "it makes money");
        // No grid point beats the search by more than a hair.
        let grid_best = (1..=64u64)
            .filter_map(|i| evaluate_in(entry, exit, budget / 64 * i))
            .map(|c| i128::from(c.return_atoms) - i128::from(c.input_atoms))
            .max()
            .expect("grid");
        let found = i128::from(cycle.gross());
        assert!(
            found * 1_000 >= grid_best * 999,
            "search {found} vs grid {grid_best}"
        );
        assert!(best(exit, entry, budget).is_none(), "the other way loses");
    }

    #[tokio::test]
    async fn the_better_entry_wins_and_an_exact_output_wins_a_tie() {
        let (chain, instrument) = pumpswap_chain();
        let (pool, state) = read(&*chain, &instrument).await;
        let base_atoms = 10u64.pow(u32::from(pool.base.asset.decimals)) * 1_000_000;
        let (cheap_pool, cheap) = moved(&pool, &state, Direction::BaseIn, base_atoms);
        let entry = Leg {
            pool: &cheap_pool,
            state: &cheap,
            settlement_is_base: false,
        };
        let exit = Leg {
            pool: &pool,
            state: &state,
            settlement_is_base: false,
        };
        let budget = 100_000_000;
        let out = best_exact_out(entry, exit, budget).expect("exact output");
        let inp = best_exact_in(entry, exit, budget).expect("exact input");
        let chosen = best(entry, exit, budget).expect("a cycle");
        let expected = if inp.gross() > out.gross() { inp } else { out };
        assert_eq!(chosen, expected);
    }

    #[tokio::test]
    async fn an_intermediate_minimum_takes_what_the_margin_spares_and_no_more() {
        let (chain, instrument) = pumpswap_chain();
        let (pool, state) = read(&*chain, &instrument).await;
        let base_atoms = 10u64.pow(u32::from(pool.base.asset.decimals)) * 1_000_000;
        let (cheap_pool, cheap) = moved(&pool, &state, Direction::BaseIn, base_atoms);
        let hops = [
            Hop {
                pool: &cheap_pool,
                state: &cheap,
                direction: Direction::QuoteIn,
            },
            Hop {
                pool: &pool,
                state: &state,
                direction: Direction::BaseIn,
            },
        ];
        let input = 100_000_000;
        let exact = with_tolerance(&hops, input, 0).expect("quotes");
        assert!(exact.return_atoms > input, "a profitable cycle");
        assert_eq!(exact.minimums[0], exact.quotes[0].amount_out, "no room");
        // A target at or past the exact return leaves no room.
        let none = tolerant(&hops, input, exact.return_atoms).expect("quotes");
        assert_eq!(none, exact);
        // Half the margin over the input: some room, the target kept.
        let target = input + (exact.return_atoms - input) / 2;
        let some = tolerant(&hops, input, target).expect("quotes");
        assert!(some.tolerance_ppm > 0 && some.tolerance_ppm < TOLERANCE_PPM_MAX);
        assert!(some.return_atoms >= target);
        assert!(some.minimums[0] < exact.minimums[0]);
        assert_eq!(
            some.sells[1], some.minimums[0],
            "the exit sells the minimum"
        );
        // One part per million more would miss the target.
        let wider = with_tolerance(&hops, input, some.tolerance_ppm + 1).expect("quotes");
        assert!(wider.return_atoms < target, "the widest that fits");
        // No target: the bound.
        let widest = tolerant(&hops, input, 0).expect("quotes");
        assert_eq!(widest.tolerance_ppm, TOLERANCE_PPM_MAX);
    }

    /// Times one cycle's sizing per venue, on the fixtures above. Run with
    /// `cargo test --release -p mtx-runtime --features live --lib
    /// cycle_sizing_cost -- --ignored --nocapture`: debug timings mean nothing.
    #[tokio::test]
    #[ignore = "a benchmark: run it in release"]
    async fn cycle_sizing_cost() {
        const ROUNDS: u32 = 2_000;
        let (chain, instrument) = pumpswap_chain();
        let (pump, pump_state) = read(&*chain, &instrument).await;
        let pump_atoms = 10u64.pow(u32::from(pump.base.asset.decimals)) * 1_000_000;
        let (pump_cheap, pump_cheap_state) =
            moved(&pump, &pump_state, Direction::BaseIn, pump_atoms);
        let (chain, instrument) = dlmm_chain();
        let (dlmm, dlmm_state) = read(&*chain, &instrument).await;
        let dlmm_atoms = 10u64.pow(u32::from(dlmm.base.asset.decimals)) * 5_000;
        let (dlmm_cheap, dlmm_cheap_state) =
            moved(&dlmm, &dlmm_state, Direction::BaseIn, dlmm_atoms);
        let dlmm_budget = 10u64.pow(u32::from(dlmm.quote.asset.decimals));
        let cases = [
            (
                "pumpswap",
                &pump_cheap,
                &pump_cheap_state,
                &pump,
                &pump_state,
                100_000_000u64,
            ),
            (
                "meteora-dlmm",
                &dlmm_cheap,
                &dlmm_cheap_state,
                &dlmm,
                &dlmm_state,
                dlmm_budget,
            ),
        ];
        for (venue, entry_pool, entry_state, exit_pool, exit_state, budget) in cases {
            let entry = Leg {
                pool: entry_pool,
                state: entry_state,
                settlement_is_base: false,
            };
            let exit = Leg {
                pool: exit_pool,
                state: exit_state,
                settlement_is_base: false,
            };
            let quotes = std::cell::Cell::new(0u32);
            let counted = |amount: u64| {
                quotes.set(quotes.get() + 1);
                evaluate(entry, exit, amount)
            };
            let _ = search(1, budget, counted, |c| profit(c, budget));
            let started = std::time::Instant::now();
            let mut found = 0u64;
            for _ in 0..ROUNDS {
                found += std::hint::black_box(best(entry, exit, budget)).map_or(0, |c| c.gross());
            }
            let per = started.elapsed() / ROUNDS;
            assert!(found > 0, "{venue}: a profitable cycle to size");
            let started = std::time::Instant::now();
            for _ in 0..ROUNDS {
                std::hint::black_box(entry.state.quote(
                    &entry.pool.address,
                    Direction::QuoteIn,
                    Mode::ExactIn,
                    budget / 2,
                ))
                .ok();
            }
            let quote = started.elapsed() / ROUNDS;
            println!(
                "{venue}: one cycle sized in {per:?} ({} evaluations a search), one quote {quote:?}",
                quotes.get()
            );
        }
    }
}
