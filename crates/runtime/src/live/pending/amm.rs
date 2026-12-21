//! mtx's concentrated-liquidity pools: the Orca Whirlpool and Raydium CLMM
//! decoder (swaps and liquidity changes), and the predictor that quotes
//! swaps on a desk's pools.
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
    pending::{Intent, LiquidityChange, Pending, Swap, SwapDirection},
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

/// Anchor's discriminators, `sha256("global:<name>")[..8]`, of the
/// instructions that add or take a position's liquidity. Both programs name
/// them alike.
const INCREASE_LIQUIDITY: [u8; 8] = [0x2e, 0x9c, 0xf3, 0x76, 0x0d, 0xcd, 0xfb, 0xb2];
const DECREASE_LIQUIDITY: [u8; 8] = [0xa0, 0x26, 0xd0, 0x6f, 0x68, 0x5b, 0x2c, 0x01];
const INCREASE_LIQUIDITY_V2: [u8; 8] = [0x85, 0x1d, 0x59, 0xdf, 0x45, 0xee, 0xb0, 0x0a];
const DECREASE_LIQUIDITY_V2: [u8; 8] = [0x3a, 0x7f, 0xbc, 0x3e, 0x4f, 0x52, 0xc4, 0x60];

/// Whirlpool instructions that name a pool but can't move what a quote
/// reads (its price, liquidity and tick arrays): collecting a position's
/// fees or rewards, and settling their growth, which only moves tokens out
/// of the vaults and updates the position's and ticks' fee accounting; and
/// resetting an empty position's range, which takes the pool read-only and
/// refuses a position holding liquidity (`ClosePositionNotEmpty`).
/// Opening a position (with metadata or token extensions or neither)
/// takes the pool read-only and holds no liquidity yet.
/// `sha256("global:<name>")[..8]` of `collect_fees`, `collect_fees_v2`,
/// `collect_reward`, `collect_reward_v2`, `update_fees_and_rewards`,
/// `reset_position_range`, `open_position`, `open_position_with_metadata`
/// and `open_position_with_token_extensions`.
const WHIRLPOOL_PRICE_NEUTRAL: [[u8; 8]; 9] = [
    [0xa4, 0x98, 0xcf, 0x63, 0x1e, 0xba, 0x13, 0xb6],
    [0xcf, 0x75, 0x5f, 0xbf, 0xe5, 0xb4, 0xe2, 0x0f],
    [0x46, 0x05, 0x84, 0x57, 0x56, 0xeb, 0xb1, 0x22],
    [0xb1, 0x6b, 0x25, 0xb4, 0xa0, 0x13, 0x31, 0xd1],
    [0x9a, 0xe6, 0xfa, 0x0d, 0xec, 0xd1, 0x4b, 0xdf],
    [0xa4, 0x7b, 0xb4, 0x8d, 0xc2, 0x64, 0xa0, 0xaf],
    [0x87, 0x80, 0x2f, 0x4d, 0x0f, 0x98, 0xf0, 0x31],
    [0xf2, 0x1d, 0x86, 0x30, 0x3a, 0x6e, 0x0e, 0x3c],
    [0xd4, 0x2f, 0x5f, 0x5c, 0x72, 0x66, 0x83, 0xfa],
];

/// Whether an instruction of `program` with `data` can't move what a
/// watched pool's quote reads, though it names the pool: a predictor needn't
/// model it, and a desk needn't refuse its trigger. Only instructions known
/// to be so; an unknown one isn't.
pub fn is_price_neutral(program: &Address, data: &[u8]) -> bool {
    let Some(discriminator) = data.get(..8) else {
        return false;
    };
    if *program == mtx_kit::protocols::pumpswap::PROGRAM_ID.to_bytes() {
        return discriminator == PUMPSWAP_SWEEP_CREATOR_FEE
            || discriminator == PUMPSWAP_EXTEND_ACCOUNT;
    }
    *program == whirlpool::PROGRAM_ID.to_bytes()
        && WHIRLPOOL_PRICE_NEUTRAL
            .iter()
            .any(|neutral| neutral == discriminator)
}

/// PumpSwap's `sweep_creator_fee`, `sha256("global:sweep_creator_fee")[..8]`.
/// It moves the creator fees waiting in the quote vault out of it, and the
/// pool's `virtual_quote_reserves` (its boost less the fees waiting) up by
/// the same: the curve's effective quote reserve (vault plus virtual) and
/// the reserve a sell is paid from (vault less the fees waiting) stay as
/// they were. Captured on a mainnet node on 2026-12-21, around eight
/// sweeps: in each, virtual reserves plus waiting creator and protocol
/// fees were the same before and after, to the atom, other trades in the
/// slot included (`sweep_tests`).
const PUMPSWAP_SWEEP_CREATOR_FEE: [u8; 8] = [0x20, 0xf6, 0xbf, 0x34, 0x08, 0xc9, 0x49, 0xba];

/// PumpSwap's `extend_account`, `sha256("global:extend_account")[..8]`:
/// it reallocates an account larger, the payer funding it (its accounts
/// are the account, the payer, the system program and the event
/// authority: no token program, so no vault moves), and a pool's fields
/// keep their places.
const PUMPSWAP_EXTEND_ACCOUNT: [u8; 8] = [0xea, 0x66, 0xc2, 0xcb, 0x96, 0x48, 0x3e, 0xe5];

const PROGRAMS: [Address; 2] = [
    whirlpool::PROGRAM_ID.to_bytes(),
    clmm::PROGRAM_ID.to_bytes(),
];

/// Decodes top-level instructions of Orca Whirlpools and Raydium CLMM
/// pools: `swap` and `swap_v2` into [`Intent::Swap`], and increasing or
/// decreasing a position's liquidity (v1 and v2) into
/// [`Intent::LiquidityChange`].
pub struct ClmmPools;

impl PendingDecoder for ClmmPools {
    fn label(&self) -> &str {
        "clmm-pools"
    }

    fn programs(&self) -> &[Address] {
        &PROGRAMS
    }

    fn decode(&self, keys: &[Address], instruction: &CompiledInstruction) -> Option<Intent> {
        let program = *keys.get(usize::from(instruction.program))?;
        let discriminator: [u8; 8] = instruction.data.get(..8)?.try_into().ok()?;
        match discriminator {
            INCREASE_LIQUIDITY
            | DECREASE_LIQUIDITY
            | INCREASE_LIQUIDITY_V2
            | DECREASE_LIQUIDITY_V2 => {
                decode_liquidity(program, keys, instruction).map(Intent::LiquidityChange)
            }
            // A Whirlpool position's liquidity moved to a new range: what
            // it adds there, for the strategies' view; the desk applies the
            // whole move from the position's account ([`liquidity_move`]).
            REPOSITION_LIQUIDITY_V2 if program == PROGRAMS[0] => {
                let LiquidityMove { pool, change, .. } = liquidity_move(keys, instruction)?;
                let Change::Reposition { liquidity, .. } = change else {
                    unreachable!("a reposition decodes as one")
                };
                Some(Intent::LiquidityChange(LiquidityChange {
                    venue: program,
                    pool,
                    delta: i128::try_from(liquidity).ok()?,
                }))
            }
            _ => decode_swap(program, keys, instruction).map(Intent::Swap),
        }
    }
}

/// `sha256("global:reposition_liquidity_v2")[..8]`.
const REPOSITION_LIQUIDITY_V2: [u8; 8] = [0xbf, 0xa9, 0xe0, 0x0b, 0x83, 0x13, 0x9e, 0xfd];

/// A Whirlpool instruction's change to a position's liquidity, as the desk
/// applies it to the pool's state ([`apply_liquidity`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LiquidityMove {
    pub pool: Address,
    /// The position's account, which holds its range and liquidity.
    pub position: Address,
    pub change: Change,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Change {
    /// Liquidity added over the position's range.
    Add(u128),
    /// Liquidity taken from over the position's range.
    Remove(u128),
    /// All the position's liquidity taken from its range, then
    /// `liquidity` added over `[lower, upper)`.
    Reposition {
        lower: i32,
        upper: i32,
        liquidity: u128,
    },
}

/// The position change a Whirlpool `instruction` makes, if it is one: an
/// increase or decrease (v1 or v2), or a `reposition_liquidity_v2`
/// (Orca's `programs/whirlpool/src/lib.rs`: the pool first, the position
/// fourth in v1, sixth in v2 and seventh in a reposition).
pub(crate) fn liquidity_move(
    keys: &[Address],
    instruction: &CompiledInstruction,
) -> Option<LiquidityMove> {
    let program = *keys.get(usize::from(instruction.program))?;
    if program != PROGRAMS[0] {
        return None;
    }
    let data = &instruction.data;
    let discriminator: [u8; 8] = data.get(..8)?.try_into().ok()?;
    let account = |at: usize| -> Option<Address> {
        keys.get(usize::from(*instruction.accounts.get(at)?))
            .copied()
    };
    let liquidity = || {
        data.get(8..24)
            .map(|b| u128::from_le_bytes(b.try_into().expect("16")))
    };
    let (position_at, change) = match discriminator {
        INCREASE_LIQUIDITY => (3, Change::Add(liquidity()?)),
        DECREASE_LIQUIDITY => (3, Change::Remove(liquidity()?)),
        INCREASE_LIQUIDITY_V2 => (5, Change::Add(liquidity()?)),
        DECREASE_LIQUIDITY_V2 => (5, Change::Remove(liquidity()?)),
        REPOSITION_LIQUIDITY_V2 => {
            let lower = i32::from_le_bytes(data.get(8..12)?.try_into().ok()?);
            let upper = i32::from_le_bytes(data.get(12..16)?.try_into().ok()?);
            // `RepositionLiquidityMethod::ByLiquidity`, its only variant,
            // then `new_liquidity_amount`.
            if *data.get(16)? != 0 {
                return None;
            }
            let liquidity = u128::from_le_bytes(data.get(17..33)?.try_into().ok()?);
            (
                6,
                Change::Reposition {
                    lower,
                    upper,
                    liquidity,
                },
            )
        }
        _ => return None,
    };
    let is_nothing = matches!(change, Change::Add(0) | Change::Remove(0))
        || matches!(change, Change::Reposition { liquidity: 0, .. });
    if is_nothing {
        // The program refuses a change of no liquidity.
        return None;
    }
    Some(LiquidityMove {
        pool: account(0)?,
        position: account(position_at)?,
        change,
    })
}

/// A Whirlpool position account's range and liquidity: after the
/// discriminator, the pool (32) and the position mint (32), `liquidity:
/// u128`, then `tick_lower_index` and `tick_upper_index` (`i32` each).
pub(crate) fn position_range(data: &[u8]) -> Option<(i32, i32, u128)> {
    let liquidity = u128::from_le_bytes(data.get(72..88)?.try_into().ok()?);
    let lower = i32::from_le_bytes(data.get(88..92)?.try_into().ok()?);
    let upper = i32::from_le_bytes(data.get(92..96)?.try_into().ok()?);
    (lower < upper).then_some((lower, upper, liquidity))
}

/// `change` applied to `state`, its position's account read as `position`
/// holds it before the instruction: what the instruction does to the
/// pool's ticks and active liquidity. `None`, the state untouched, when the
/// position doesn't decode or the program would refuse the change (taking
/// more than the position holds).
pub(crate) fn apply_liquidity(
    state: &mut amm::State,
    position: &[u8],
    change: Change,
) -> Option<()> {
    let (lower, upper, held) = position_range(position)?;
    let signed = |liquidity: u128| i128::try_from(liquidity).ok();
    match change {
        Change::Add(liquidity) => state
            .modify_liquidity(lower, upper, signed(liquidity)?)
            .ok(),
        Change::Remove(liquidity) => {
            if liquidity > held {
                return None;
            }
            state
                .modify_liquidity(lower, upper, -signed(liquidity)?)
                .ok()
        }
        Change::Reposition {
            lower: new_lower,
            upper: new_upper,
            liquidity,
        } => {
            let mut moved = state.clone();
            if held > 0 {
                moved.modify_liquidity(lower, upper, -signed(held)?).ok()?;
            }
            moved
                .modify_liquidity(new_lower, new_upper, signed(liquidity)?)
                .ok()?;
            *state = moved;
            Some(())
        }
    }
}

/// The liquidity change `instruction` of `program` makes, if it is one.
/// Its data starts `liquidity: u128` after the discriminator in all four
/// instructions of both programs; a Raydium increase of zero sizes itself
/// from token amounts, which the instruction doesn't fix, and is left out.
fn decode_liquidity(
    program: Address,
    keys: &[Address],
    instruction: &CompiledInstruction,
) -> Option<LiquidityChange> {
    let data = &instruction.data;
    let discriminator: [u8; 8] = data.get(..8)?.try_into().ok()?;
    let liquidity = u128::from_le_bytes(data.get(8..24)?.try_into().ok()?);
    let is_increase = matches!(discriminator, INCREASE_LIQUIDITY | INCREASE_LIQUIDITY_V2);
    // The pool's place among the accounts: a Whirlpool's `ModifyLiquidity`
    // and `ModifyLiquidityV2` name the pool first; Raydium's increases name
    // the owner, its position NFT's account, then the pool, and its
    // decreases the personal position before the pool.
    let pool_at = if program == PROGRAMS[0] {
        0
    } else if program == PROGRAMS[1] {
        if is_increase { 2 } else { 3 }
    } else {
        return None;
    };
    let index = *instruction.accounts.get(pool_at)?;
    let pool = *keys.get(usize::from(index))?;
    if liquidity == 0 {
        return None;
    }
    // Past i128::MAX is no liquidity a pool can hold: both programs keep a
    // pool's total in a u128 that real positions stay far below.
    let magnitude = i128::try_from(liquidity).ok()?;
    Some(LiquidityChange {
        venue: program,
        pool,
        delta: if is_increase { magnitude } else { -magnitude },
    })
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
    let price_limit = u128::from_le_bytes(words[16..32].try_into().ok()?);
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
        price_limit,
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
/// direction and base atoms. A swap with a price limit fills up to it and
/// no further, as the program does. A swap the quote can't fill, whose
/// price limit lies on the wrong side of the pool's price, or whose own
/// slippage bound it breaks, would fail, and leaves the state as it was.
pub(crate) fn apply(
    pool: &amm::Pool,
    state: &mut amm::State,
    swap: &Swap,
) -> Option<(amm::Direction, u64)> {
    let direction = direction(swap, pool)?;
    let mode = match swap.exact_in {
        true => amm::Mode::ExactIn,
        false => amm::Mode::ExactOut,
    };
    // A price limit stops the program's swap there: a swap that names one
    // fills only what the curve gives up to it, however large its amount.
    let quoted = if swap.price_limit == 0 {
        state.quote(&pool.address, direction, mode, swap.amount)
    } else {
        state.quote_limited(
            &pool.address,
            direction,
            mode,
            swap.amount,
            swap.price_limit,
        )
    }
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

#[cfg(test)]
mod liquidity_tests {
    use super::*;
    use crate::venue::amm::tests::{ORCA, chain_of};

    async fn whirlpool() -> (amm::Pool, amm::State) {
        let (chain, instrument) = chain_of(ORCA.0, ORCA.1);
        let pool = amm::Pool::read(&*chain, &instrument).await.unwrap();
        let state = amm::State::read(&*chain, &pool).await.unwrap();
        (pool, state)
    }

    fn parts(state: &amm::State) -> (u128, i32, u16, Vec<whirlpool::TickArray>) {
        let amm::State::Whirlpool {
            pool, tick_arrays, ..
        } = state
        else {
            panic!("a Whirlpool's state");
        };
        (
            pool.liquidity,
            pool.tick_current_index,
            pool.tick_spacing,
            tick_arrays.clone(),
        )
    }

    fn net(arrays: &[whirlpool::TickArray], tick: i32, spacing: u16) -> Option<i128> {
        let span = 88 * i32::from(spacing);
        let start = tick.div_euclid(span) * span;
        let array = arrays.iter().find(|a| a.start_tick_index == start)?;
        array.liquidity_net[usize::try_from((tick - start) / i32::from(spacing)).unwrap()]
    }

    fn sell_out(pool: &amm::Pool, state: &amm::State) -> u64 {
        state
            .quote(
                &pool.address,
                amm::Direction::BaseIn,
                amm::Mode::ExactIn,
                10_000_000_000,
            )
            .unwrap()
            .amount_out
    }

    #[tokio::test]
    async fn liquidity_added_in_range_deepens_the_pool_and_removing_it_restores_it() {
        let (pool, state) = whirlpool().await;
        let (active, current, spacing, arrays) = parts(&state);
        let step = i32::from(spacing);
        let (lower, upper) = (
            current.div_euclid(step) * step - 10 * step,
            current.div_euclid(step) * step + 10 * step,
        );
        let delta = 1_000_000_000_000_i128;
        let mut added = state.clone();
        added.modify_liquidity(lower, upper, delta).unwrap();
        let (active_after, _, _, arrays_after) = parts(&added);
        assert_eq!(
            active_after,
            active + delta as u128,
            "the price lies in the range"
        );
        assert_eq!(
            net(&arrays_after, lower, spacing),
            Some(net(&arrays, lower, spacing).unwrap_or(0) + delta)
        );
        assert_eq!(
            net(&arrays_after, upper, spacing),
            Some(net(&arrays, upper, spacing).unwrap_or(0) - delta)
        );
        assert!(
            sell_out(&pool, &added) > sell_out(&pool, &state),
            "deeper: less slippage"
        );
        let mut removed = added.clone();
        removed.modify_liquidity(lower, upper, -delta).unwrap();
        assert_eq!(
            sell_out(&pool, &removed),
            sell_out(&pool, &state),
            "exactly as before"
        );
        // Out of range: the ticks move, the active liquidity doesn't.
        let far = current.div_euclid(step) * step + 40 * step;
        let mut beyond = state.clone();
        beyond
            .modify_liquidity(far, far + 10 * step, delta)
            .unwrap();
        assert_eq!(parts(&beyond).0, active);
    }

    #[tokio::test]
    async fn a_change_the_program_would_refuse_leaves_the_state_whole() {
        let (pool, state) = whirlpool().await;
        let (active, current, spacing, _) = parts(&state);
        let step = i32::from(spacing);
        let base = current.div_euclid(step) * step;
        let mut changed = state.clone();
        assert!(
            changed.modify_liquidity(base, base, 1).is_err(),
            "an empty range"
        );
        assert!(
            changed.modify_liquidity(base + 1, base + step, 1).is_err(),
            "off the spacing"
        );
        let too_much = -(i128::try_from(active).unwrap() + 1);
        assert!(
            changed
                .modify_liquidity(base - step, base + step, too_much)
                .is_err()
        );
        assert_eq!(sell_out(&pool, &changed), sell_out(&pool, &state));
        let (chain, instrument) = crate::venue::amm::tests::pumpswap_chain();
        let pump = amm::Pool::read(&*chain, &instrument).await.unwrap();
        let mut pump_state = amm::State::read(&*chain, &pump).await.unwrap();
        assert!(
            pump_state.modify_liquidity(0, 1, 1).is_err(),
            "only a Whirlpool's"
        );
    }

    fn position(lower: i32, upper: i32, liquidity: u128) -> Vec<u8> {
        let mut data = vec![0_u8; 216];
        data[72..88].copy_from_slice(&liquidity.to_le_bytes());
        data[88..92].copy_from_slice(&lower.to_le_bytes());
        data[92..96].copy_from_slice(&upper.to_le_bytes());
        data
    }

    fn instruction(data: Vec<u8>, accounts: usize) -> (Vec<Address>, CompiledInstruction) {
        let mut keys: Vec<Address> = (0..accounts).map(|i| [i as u8 + 1; 32]).collect();
        keys.push(whirlpool::PROGRAM_ID.to_bytes());
        let instruction = CompiledInstruction {
            program: u8::try_from(accounts).unwrap(),
            accounts: (0..accounts as u8).collect(),
            data,
        };
        (keys, instruction)
    }

    #[test]
    fn whirlpool_position_changes_decode_with_their_position() {
        let liquidity = 77_u128;
        for (discriminator, position_at, expected) in [
            (INCREASE_LIQUIDITY, 3, Change::Add(liquidity)),
            (DECREASE_LIQUIDITY, 3, Change::Remove(liquidity)),
            (INCREASE_LIQUIDITY_V2, 5, Change::Add(liquidity)),
            (DECREASE_LIQUIDITY_V2, 5, Change::Remove(liquidity)),
        ] {
            let mut data = discriminator.to_vec();
            data.extend_from_slice(&liquidity.to_le_bytes());
            data.extend_from_slice(&[0; 16]);
            let (keys, ix) = instruction(data, 15);
            let decoded = liquidity_move(&keys, &ix).unwrap();
            assert_eq!(decoded.pool, keys[0]);
            assert_eq!(decoded.position, keys[position_at]);
            assert_eq!(decoded.change, expected);
        }
        let mut data = REPOSITION_LIQUIDITY_V2.to_vec();
        data.extend_from_slice(&(-128_i32).to_le_bytes());
        data.extend_from_slice(&256_i32.to_le_bytes());
        data.push(0);
        data.extend_from_slice(&liquidity.to_le_bytes());
        data.extend_from_slice(&[0; 32]);
        let (keys, ix) = instruction(data.clone(), 19);
        let decoded = liquidity_move(&keys, &ix).unwrap();
        assert_eq!(decoded.position, keys[6]);
        assert_eq!(
            decoded.change,
            Change::Reposition {
                lower: -128,
                upper: 256,
                liquidity
            }
        );
        // The decoder names it, so a desk counts it modelled.
        assert!(matches!(
            ClmmPools.decode(&keys, &ix),
            Some(Intent::LiquidityChange(LiquidityChange { delta: 77, .. }))
        ));
        // A method it doesn't know, and a change of nothing, aren't moves.
        let mut unknown = data.clone();
        unknown[16] = 1;
        assert!(liquidity_move(&keys, &instruction(unknown, 19).1).is_none());
        let mut nothing = data;
        nothing[17..33].copy_from_slice(&0_u128.to_le_bytes());
        assert!(liquidity_move(&keys, &instruction(nothing, 19).1).is_none());
    }

    #[tokio::test]
    async fn a_position_change_applies_over_the_positions_range() {
        let (pool, state) = whirlpool().await;
        let (_, current, spacing, _) = parts(&state);
        let step = i32::from(spacing);
        let base = current.div_euclid(step) * step;
        let (lower, upper) = (base - 5 * step, base + 5 * step);
        let held = 2_000_000_000_000_u128;
        let account = position(lower, upper, held);
        // Adding then removing the same over the position's range.
        let mut changed = state.clone();
        apply_liquidity(&mut changed, &account, Change::Add(held)).unwrap();
        let mut expected = state.clone();
        expected
            .modify_liquidity(lower, upper, held as i128)
            .unwrap();
        assert_eq!(sell_out(&pool, &changed), sell_out(&pool, &expected));
        // Taking more than the position holds is refused, untouched.
        let before = sell_out(&pool, &changed);
        assert!(apply_liquidity(&mut changed, &account, Change::Remove(held + 1)).is_none());
        assert_eq!(sell_out(&pool, &changed), before);
        // A reposition takes all it held from the old range, adds the new.
        let mut moved = expected.clone();
        let (new_lower, new_upper) = (base + 20 * step, base + 30 * step);
        apply_liquidity(
            &mut moved,
            &account,
            Change::Reposition {
                lower: new_lower,
                upper: new_upper,
                liquidity: 5,
            },
        )
        .unwrap();
        let mut by_hand = expected.clone();
        by_hand
            .modify_liquidity(lower, upper, -(held as i128))
            .unwrap();
        by_hand.modify_liquidity(new_lower, new_upper, 5).unwrap();
        assert_eq!(sell_out(&pool, &moved), sell_out(&pool, &by_hand));
        assert_eq!(
            sell_out(&pool, &moved),
            sell_out(&pool, &state),
            "back to the pool without it"
        );
        assert!(
            apply_liquidity(&mut moved, &[0; 10], Change::Add(1)).is_none(),
            "an unreadable position"
        );
    }
}

#[cfg(test)]
mod sweep_tests {
    use super::*;

    /// Captured around eight `sweep_creator_fee`s on one pool: before and
    /// after `(virtual_quote_reserves, creator_fees, protocol_fees)`.
    /// `(virtual_quote_reserves, creator_fees, protocol_fees)`.
    type Fees = (i128, u64, u64);

    const CAPTURED: [(Fees, Fees); 8] = [
        (
            (17_570_338_969, 2_300_377, 13_713_349),
            (17_572_372_708, 259_019, 13_720_968),
        ),
        (
            (17_571_327_728, 1_274_142, 13_750_825),
            (17_572_323_893, 270_034, 13_758_768),
        ),
        (
            (17_570_586_953, 1_957_347, 13_808_395),
            (17_571_915_081, 611_241, 13_826_373),
        ),
        (
            (17_570_012_347, 2_459_611, 13_880_737),
            (17_570_845_398, 1_580_086, 13_927_211),
        ),
        (
            (17_570_845_398, 1_580_086, 13_927_211),
            (17_570_759_585, 1_618_301, 13_974_809),
        ),
        (
            (17_570_759_585, 1_618_301, 13_974_809),
            (17_570_481_719, 1_841_990, 14_028_986),
        ),
        (
            (17_570_481_719, 1_841_990, 14_028_986),
            (17_572_167_236, 152_002, 14_033_457),
        ),
        (
            (17_570_221_871, 2_041_783, 14_089_041),
            (17_572_140_268, 119_860, 14_092_567),
        ),
    ];

    #[test]
    fn a_sweep_leaves_the_curves_reserves_as_captured_pools_show() {
        // Virtual reserves track the fees waiting in the vault, to the atom.
        for (before, after) in CAPTURED {
            let boost = |(virtual_quote, creator, protocol): Fees| {
                virtual_quote + i128::from(creator) + i128::from(protocol)
            };
            assert_eq!(boost(before), boost(after), "{before:?} -> {after:?}");
        }
        // So a sweep of the creator fees moves neither reserve the curve
        // reads: the vault falls by them, virtual reserves rise by them.
        let vault = 387_089_731_265_u64;
        let pool = mtx_kit::protocols::pumpswap::Pool {
            virtual_quote_reserves: 17_570_338_969,
            creator_fees: 2_300_377,
            protocol_fees: 13_713_349,
            ..pool_fixture()
        };
        let swept = mtx_kit::protocols::pumpswap::Pool {
            virtual_quote_reserves: pool.virtual_quote_reserves + i128::from(pool.creator_fees),
            creator_fees: 0,
            ..pool.clone()
        };
        let swept_vault = vault - pool.creator_fees;
        use mtx_kit::protocols::pumpswap::{effective_quote_reserve, real_quote_reserve};
        assert_eq!(
            effective_quote_reserve(&pool, vault).unwrap(),
            effective_quote_reserve(&swept, swept_vault).unwrap()
        );
        assert_eq!(
            real_quote_reserve(&pool, vault).unwrap(),
            real_quote_reserve(&swept, swept_vault).unwrap()
        );
        // And the desk ignores it, as it does a Whirlpool fee collection.
        let program = mtx_kit::protocols::pumpswap::PROGRAM_ID.to_bytes();
        assert!(is_price_neutral(&program, &PUMPSWAP_SWEEP_CREATOR_FEE));
        assert!(!is_price_neutral(
            &program,
            &mtx_kit::protocols::pumpswap::ix::SELL_DISCRIMINATOR
        ));
        assert!(is_price_neutral(&program, &PUMPSWAP_EXTEND_ACCOUNT));
        // Opening a Whirlpool position, every way, holds no liquidity yet.
        let orca = whirlpool::PROGRAM_ID.to_bytes();
        for opened in &WHIRLPOOL_PRICE_NEUTRAL[6..] {
            assert!(is_price_neutral(&orca, opened));
        }
        assert!(
            !is_price_neutral(&orca, &INCREASE_LIQUIDITY),
            "an increase moves the pool"
        );
    }

    fn pool_fixture() -> mtx_kit::protocols::pumpswap::Pool {
        let key = solana_pubkey::Pubkey::new_unique;
        mtx_kit::protocols::pumpswap::Pool {
            index: 0,
            creator: key(),
            base_mint: key(),
            quote_mint: key(),
            pool_base_token_account: key(),
            pool_quote_token_account: key(),
            coin_creator: key(),
            is_mayhem_mode: false,
            is_cashback_coin: false,
            virtual_quote_reserves: 0,
            creator_fee_bps: 0,
            protocol_fees: 0,
            creator_fees: 0,
        }
    }
}
