//! The best two-pool cycle through one token: buy an exact amount of it on
//! one pool with the settlement token, sell exactly that amount on another
//! for the settlement token. Pure: exact quotes on the states it is given,
//! no reads, no sends.
//!
//! The entry buys an exact intermediate amount (exact output), so the exit
//! sells exactly what was bought and leaves nothing behind; the exit's
//! program must fill its whole input or revert, which is why an Orca
//! Whirlpool (partial fills at its price boundary) never closes a cycle and
//! a PumpSwap pool closes one only by selling its base. A venue that can't
//! quote an exact output (Meteora DLMM) can't open one: its quote refuses.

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

/// One pool of a cycle, on the state it is quoted at.
#[derive(Clone, Copy)]
pub struct Leg<'a> {
    pub pool: &'a Pool,
    pub state: &'a State,
    /// Whether the pool lists the settlement token as its base.
    pub settlement_is_base: bool,
}

/// A sized cycle and its two quotes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cycle {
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
    match program {
        Program::RaydiumClmm | Program::MeteoraDammV2 | Program::MeteoraDlmm => true,
        Program::PumpSwap => !settlement_is_base,
        Program::Whirlpool => false,
    }
}

/// `amount` intermediate atoms bought on `entry` and sold on `exit`.
fn evaluate(entry: Leg<'_>, exit: Leg<'_>, amount: u64) -> Option<Cycle> {
    let bought = entry
        .state
        .quote(
            &entry.pool.address,
            entry_direction(entry),
            Mode::ExactOut,
            amount,
        )
        .ok()?;
    let sold = exit
        .state
        .quote(
            &exit.pool.address,
            exit_direction(exit),
            Mode::ExactIn,
            amount,
        )
        .ok()?;
    assert_eq!(bought.amount_out, amount, "an exact output fills exactly");
    assert_eq!(sold.amount_in, amount, "an exact input fills exactly");
    Some(Cycle {
        intermediate_atoms: amount,
        input_atoms: bought.amount_in,
        return_atoms: sold.amount_out,
        entry: bought,
        exit: sold,
    })
}

/// The signed profit of a cycle, or the worst value for one that can't run
/// or costs more than `input_atoms_max`.
fn score(cycle: &Option<Cycle>, input_atoms_max: u64) -> i128 {
    match cycle {
        Some(c) if c.input_atoms <= input_atoms_max => {
            i128::from(c.return_atoms) - i128::from(c.input_atoms)
        }
        _ => i128::MIN,
    }
}

/// The most profitable cycle buying on `entry` and selling on `exit` that
/// pays at most `input_atoms_max`, if any makes money before fees.
pub fn best(entry: Leg<'_>, exit: Leg<'_>, input_atoms_max: u64) -> Option<Cycle> {
    assert_ne!(
        entry.pool.address, exit.pool.address,
        "a cycle crosses two pools"
    );
    if !closes(exit.pool.program, exit.settlement_is_base) || input_atoms_max == 0 {
        return None;
    }
    // The largest affordable amount: what the whole budget buys.
    let affordable = entry
        .state
        .quote(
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
    let mut low = (affordable >> RANGE_SPAN_LOG2).max(INTERMEDIATE_ATOMS_MIN);
    let mut high = affordable;
    const INVERSE_PHI: f64 = 0.618_033_988_749_894_9;
    let probe = |low: u64, high: u64, share: f64| {
        let span = (high - low) as f64;
        low + (span * share) as u64
    };
    let mut a = probe(low, high, 1.0 - INVERSE_PHI);
    let mut b = probe(low, high, INVERSE_PHI);
    let mut at_a = evaluate(entry, exit, a);
    let mut at_b = evaluate(entry, exit, b);
    let mut steps = 2u32;
    while high - low > 2 && steps < SIZING_STEPS_MAX {
        if score(&at_a, input_atoms_max) >= score(&at_b, input_atoms_max) {
            high = b;
            b = a;
            at_b = at_a;
            a = probe(low, high, 1.0 - INVERSE_PHI);
            at_a = evaluate(entry, exit, a);
        } else {
            low = a;
            a = b;
            at_a = at_b;
            b = probe(low, high, INVERSE_PHI);
            at_b = evaluate(entry, exit, b);
        }
        steps += 1;
    }
    assert!(steps <= SIZING_STEPS_MAX, "sizing is bounded");
    // The edges are candidates too: a curve's best is often at the budget.
    let candidates = [at_a, at_b, evaluate(entry, exit, affordable)];
    candidates
        .into_iter()
        .filter(|c| score(c, input_atoms_max) > 0)
        .max_by_key(|c| score(c, input_atoms_max))
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::venue::amm::tests::{damm_chains, pumpswap_chain};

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
}
