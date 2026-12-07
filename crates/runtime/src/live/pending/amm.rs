//! mtx's concentrated-liquidity swaps: the Orca Whirlpool and Raydium CLMM
//! decoder, and the predictor that quotes them on a desk's pools.
//!
//! A deshredded `swap` or `swap_v2` says how much it pays or wants, which
//! way, and the worst price it takes. Quoted in order on the pools' last
//! observed states, with the quote math the desk's own swaps use
//! (`amm::State::advance` carries each swap's end price, tick and
//! liquidity to the next), such swaps say where each pool is headed: one
//! that moves a pool by the desk's `trigger_bps` is a prediction.
//!
//! What it can't see: a swap routed through another program (an
//! aggregator's) is an inner instruction, which a transaction before replay
//! doesn't carry; other writes to the pool in the same slot; whether the
//! transaction lands at all. A swap whose own slippage bound the quote
//! breaks is left out, as the program would fail it.

use mtx_core::{
    Side,
    feed::{Address, CompiledInstruction},
    pending::{Intent, Pending, Swap, SwapDirection},
};
use mtx_kit::protocols::{orca::whirlpool, raydium::clmm};

use super::{Observed, PendingDecoder, Prediction, Predictor};
use crate::venue::amm;

/// Swaps quoted in one prediction at most: each quote walks a pool's ticks,
/// and a step's budget is a few milliseconds. The desk's pools see tens of
/// direct swaps a second at the busiest, so this is many slots' worth.
pub const PREDICTED_SWAPS_MAX: usize = 512;

/// Anchor's `swap` discriminator, `sha256("global:swap")[..8]`: both
/// programs name their first swap instruction alike.
const SWAP_DISCRIMINATOR: [u8; 8] = [0xf8, 0xc6, 0x9e, 0x91, 0xe1, 0x75, 0x87, 0xc8];

/// Both programs' swap data: the discriminator, `amount: u64`,
/// `other_amount_threshold: u64`, `sqrt_price_limit_x64: u128` and
/// `is_exact_in: bool`; a Whirlpool's then `a_to_b: bool`.
const SWAP_DATA_LEN: usize = 8 + 8 + 8 + 16 + 1;

const PROGRAMS: [Address; 2] = [
    whirlpool::PROGRAM_ID.to_bytes(),
    clmm::PROGRAM_ID.to_bytes(),
];

/// Decodes top-level `swap` and `swap_v2` of Orca Whirlpools and Raydium
/// CLMM pools into [`Intent::Swap`].
pub struct ClmmSwaps;

impl PendingDecoder for ClmmSwaps {
    fn label(&self) -> &str {
        "clmm-swaps"
    }

    fn programs(&self) -> &[Address] {
        &PROGRAMS
    }

    fn decode(&self, keys: &[Address], instruction: &CompiledInstruction) -> Option<Intent> {
        let program = *keys.get(usize::from(instruction.program))?;
        decode_swap(program, keys, instruction).map(Intent::Swap)
    }
}

/// The swap `instruction` of `program` makes, if it is one.
fn decode_swap(
    program: Address,
    keys: &[Address],
    instruction: &CompiledInstruction,
) -> Option<Swap> {
    let data = &instruction.data;
    let discriminator: [u8; 8] = data.get(..8)?.try_into().ok()?;
    let is_v2 = match discriminator {
        SWAP_DISCRIMINATOR => false,
        // Both programs' `swap_v2` share a discriminator, as their `swap`
        // does (tested below).
        whirlpool::ix::SWAP_V2_DISCRIMINATOR => true,
        _ => return None,
    };
    let account = |at: usize| -> Option<Address> {
        let index = *instruction.accounts.get(at)?;
        keys.get(usize::from(index)).copied()
    };
    let words = data.get(8..SWAP_DATA_LEN)?;
    let amount = u64::from_le_bytes(words[..8].try_into().ok()?);
    let limit = u64::from_le_bytes(words[8..16].try_into().ok()?);
    let exact_in = match words[32] {
        0 => false,
        1 => true,
        _ => return None,
    };
    let (pool, direction) = if program == PROGRAMS[0] {
        // `swap`: token program, authority, pool. `swap_v2`: two token
        // programs, memo, authority, pool.
        let pool = account(if is_v2 { 4 } else { 2 })?;
        let direction = match *data.get(SWAP_DATA_LEN)? {
            0 => SwapDirection::QuoteIn,
            1 => SwapDirection::BaseIn,
            _ => return None,
        };
        (pool, direction)
    } else if program == PROGRAMS[1] {
        // Both: payer, config, pool, the payer's two accounts, then the
        // vault paid into.
        (account(2)?, SwapDirection::PaysInto(account(5)?))
    } else {
        return None;
    };
    // The programs refuse a swap of nothing.
    (amount > 0).then_some(Swap {
        venue: program,
        pool,
        direction,
        amount,
        limit,
        exact_in,
    })
}

/// Which way `swap` goes through `pool`, or `None` if the vault it pays
/// into isn't the pool's.
fn direction(swap: &Swap, pool: &amm::Pool) -> Option<amm::Direction> {
    assert_eq!(
        swap.pool,
        pool.address.to_bytes(),
        "a swap through its own pool"
    );
    match swap.direction {
        SwapDirection::BaseIn => Some(amm::Direction::BaseIn),
        SwapDirection::QuoteIn => Some(amm::Direction::QuoteIn),
        SwapDirection::PaysInto(vault) if vault == pool.base.vault.to_bytes() => {
            Some(amm::Direction::BaseIn)
        }
        SwapDirection::PaysInto(vault) if vault == pool.quote.vault.to_bytes() => {
            Some(amm::Direction::QuoteIn)
        }
        SwapDirection::PaysInto(_) => None,
    }
}

/// Quotes pending swaps through a desk's pools, in order, on copies of the
/// pools' observed states.
pub struct AmmPredictor;

impl Predictor for AmmPredictor {
    fn label(&self) -> &str {
        "amm"
    }

    fn predict(&self, observed: &Observed<'_>, pending: &[Pending]) -> Option<Prediction> {
        let Observed::Pools(view) = observed;
        assert!(
            view.pools.len() == view.states.len() && view.pools.len() == view.mids.len(),
            "a view's pools, states and mids line up"
        );
        assert!(view.trigger_bps > 0.0, "validated: a trigger is a move");
        // A pool's state is copied the first time a swap touches it; the
        // observed one is only read.
        let mut states: Vec<Option<amm::State>> = vec![None; view.pools.len()];
        let mut quoted_count = 0usize;
        for pending in pending {
            let Intent::Swap(swap) = &pending.intent else {
                continue;
            };
            let Some(at) = view
                .pools
                .iter()
                .position(|pool| pool.address.to_bytes() == swap.pool)
            else {
                continue;
            };
            if quoted_count == PREDICTED_SWAPS_MAX {
                tracing::warn!(
                    swaps = PREDICTED_SWAPS_MAX,
                    "more pending swaps than a prediction quotes; the rest are left out"
                );
                return None;
            }
            quoted_count += 1;
            let pool = &view.pools[at];
            let state = states[at].get_or_insert_with(|| view.states[at].clone());
            let Some((direction, base_atoms)) = apply(pool, state, swap) else {
                continue;
            };
            let move_bps = (state.mid(pool) / view.mids[at]).ln() * 10_000.0;
            // A move that isn't a number (a price of nothing) triggers nothing.
            if move_bps.abs() >= view.trigger_bps {
                let scale = 10f64.powi(i32::from(pool.base.asset.decimals));
                return Some(Prediction {
                    slot: pending.slot,
                    signature: pending.signature,
                    market: pool.instrument.clone(),
                    side: match direction {
                        amm::Direction::BaseIn => Side::Sell,
                        amm::Direction::QuoteIn => Side::Buy,
                    },
                    base: base_atoms as f64 / scale,
                    move_bps,
                });
            }
        }
        None
    }
}

/// `swap` executed on `state`, if the program would execute it: its
/// direction and base atoms. A swap the quote can't fill, or whose own
/// slippage bound it breaks, would fail, and leaves the state as it was.
fn apply(pool: &amm::Pool, state: &mut amm::State, swap: &Swap) -> Option<(amm::Direction, u64)> {
    let direction = direction(swap, pool)?;
    let mode = match swap.exact_in {
        true => amm::Mode::ExactIn,
        false => amm::Mode::ExactOut,
    };
    let quoted = state
        .quote(&pool.address, direction, mode, swap.amount)
        .ok()?;
    let is_within_bound = match mode {
        amm::Mode::ExactIn => quoted.amount_out >= swap.limit,
        amm::Mode::ExactOut => quoted.amount_in <= swap.limit,
    };
    if !is_within_bound {
        return None;
    }
    state.advance(&quoted).ok()?;
    let base_atoms = match direction {
        amm::Direction::BaseIn => quoted.amount_in,
        amm::Direction::QuoteIn => quoted.amount_out,
    };
    Some((direction, base_atoms))
}

#[cfg(test)]
pub(crate) mod tests;
