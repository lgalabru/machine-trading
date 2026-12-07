//! A pool desk's trigger, predicted from the deshred feed
//! (`PoolsSpec::predict_from_deshred`, `docs/adr/0003-strategy-lifecycle.md`).
//!
//! A deshredded transaction is known before it runs. One that calls
//! `swap` or `swap_v2` on an Orca Whirlpool or a Raydium CLMM pool a desk
//! trades says how much it pays or wants, which way, and the worst price it
//! takes. Quoted in order on the pools' last observed states, with the
//! quote math the desk's own swaps use, such swaps say where each pool is
//! headed: one that moves a pool by the desk's `trigger_bps` is the step's
//! trigger, early and marked predicted.
//!
//! What it can't see: a swap routed through another program (an
//! aggregator's) is an inner instruction, which a transaction before replay
//! doesn't carry; other writes to the pool in the same slot; whether the
//! transaction lands at all. A swap whose own slippage bound the quote
//! breaks is left out, as the program would fail it.
//!
//! The predicted states live only here, for one step: the desk's wallet,
//! its marks and the next step's reference prices come from observed
//! reads, and risk admission quotes on the chain, never on these.

use mtx_core::feed::{Address, CompiledInstruction, DeshredTransaction};
use mtx_kit::protocols::{orca::whirlpool, raydium::clmm};
use solana_pubkey::Pubkey;

use crate::venue::amm;

/// Swaps quoted in one step at most: each quote walks a pool's ticks, and a
/// step's budget is a few milliseconds. The desk's pools see tens of
/// direct swaps a second at the busiest, so this is many slots' worth.
pub const PREDICTED_SWAPS_MAX: usize = 512;

/// Anchor's `swap` discriminator, `sha256("global:swap")[..8]`: both
/// programs name their first swap instruction alike.
const SWAP_DISCRIMINATOR: [u8; 8] = [0xf8, 0xc6, 0x9e, 0x91, 0xe1, 0x75, 0x87, 0xc8];

/// Both programs' swap data: the discriminator, `amount: u64`,
/// `other_amount_threshold: u64`, `sqrt_price_limit_x64: u128` and
/// `is_exact_in: bool`; a Whirlpool's then `a_to_b: bool`.
const SWAP_DATA_LEN: usize = 8 + 8 + 8 + 16 + 1;

/// A swap read from an instruction, before its pool is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Swap {
    pub pool: Pubkey,
    pub way: Way,
    pub mode: amm::Mode,
    /// Atoms in for exact in, out for exact out.
    pub amount: u64,
    /// The least it takes out (exact in) or the most it pays in (exact
    /// out).
    pub threshold: u64,
}

/// Which way a swap goes, as its instruction says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// A Whirlpool's `a_to_b`: token A is the desk's base.
    Known(amm::Direction),
    /// A Raydium swap names the vault it pays into.
    PaysInto(Pubkey),
}

impl Swap {
    /// Which way it goes through `pool`, or `None` if the vault it pays
    /// into isn't the pool's.
    pub fn direction(&self, pool: &amm::Pool) -> Option<amm::Direction> {
        assert_eq!(self.pool, pool.address, "a swap through its own pool");
        match self.way {
            Way::Known(direction) => Some(direction),
            Way::PaysInto(vault) if vault == pool.base.vault => Some(amm::Direction::BaseIn),
            Way::PaysInto(vault) if vault == pool.quote.vault => Some(amm::Direction::QuoteIn),
            Way::PaysInto(_) => None,
        }
    }
}

/// The swaps `transaction` makes at its top level, in order. Instructions of
/// other programs, or of these with other data, are not swaps.
pub fn swaps(transaction: &DeshredTransaction) -> Vec<Swap> {
    let keys = &transaction.account_keys;
    transaction
        .instructions
        .iter()
        .filter_map(|instruction| {
            let program = Pubkey::new_from_array(*keys.get(usize::from(instruction.program))?);
            decode(&program, keys, instruction)
        })
        .collect()
}

/// The swap `instruction` makes, if it is one of the programs' swaps.
fn decode(program: &Pubkey, keys: &[Address], instruction: &CompiledInstruction) -> Option<Swap> {
    let data = &instruction.data;
    let discriminator: [u8; 8] = data.get(..8)?.try_into().ok()?;
    let is_v2 = match discriminator {
        SWAP_DISCRIMINATOR => false,
        // Both programs' `swap_v2` share a discriminator, as their `swap`
        // does (tested below).
        whirlpool::ix::SWAP_V2_DISCRIMINATOR => true,
        _ => return None,
    };
    let account = |at: usize| -> Option<Pubkey> {
        let index = *instruction.accounts.get(at)?;
        Some(Pubkey::new_from_array(*keys.get(usize::from(index))?))
    };
    let words = data.get(8..SWAP_DATA_LEN)?;
    let amount = u64::from_le_bytes(words[..8].try_into().ok()?);
    let threshold = u64::from_le_bytes(words[8..16].try_into().ok()?);
    let mode = match words[32] {
        0 => amm::Mode::ExactOut,
        1 => amm::Mode::ExactIn,
        _ => return None,
    };
    let (pool, way) = if *program == whirlpool::PROGRAM_ID {
        // `swap`: token program, authority, pool. `swap_v2`: two token
        // programs, memo, authority, pool.
        let pool = account(if is_v2 { 4 } else { 2 })?;
        let direction = match *data.get(SWAP_DATA_LEN)? {
            0 => amm::Direction::QuoteIn,
            1 => amm::Direction::BaseIn,
            _ => return None,
        };
        (pool, Way::Known(direction))
    } else if *program == clmm::PROGRAM_ID {
        // Both: payer, config, pool, the payer's two accounts, then the
        // vault paid into.
        (account(2)?, Way::PaysInto(account(5)?))
    } else {
        return None;
    };
    // The programs refuse a swap of nothing.
    (amount > 0).then_some(Swap {
        pool,
        way,
        mode,
        amount,
        threshold,
    })
}

/// A trigger predicted from a deshredded swap.
#[derive(Debug, Clone, PartialEq)]
pub struct Predicted {
    /// The transaction whose swap took a pool past the trigger.
    pub signature: [u8; 64],
    pub slot: u64,
    /// The pool's index in the desk's pools.
    pub at: usize,
    pub direction: amm::Direction,
    /// That swap's base, in atoms.
    pub base_atoms: u64,
    /// The pool's move from its observed price to its predicted one.
    pub move_bps: f64,
}

/// The first swap in `transactions` that, quoted in order on `states` (the
/// pools' observed states, advanced swap by swap), takes a pool's price
/// `trigger_bps` or more from `mids`, its observed price. `states` is left
/// as predicted; the caller drops it.
pub fn predict(
    pools: &[amm::Pool],
    states: &mut [amm::State],
    mids: &[f64],
    transactions: &[DeshredTransaction],
    trigger_bps: f64,
) -> Option<Predicted> {
    assert!(pools.len() == states.len() && pools.len() == mids.len());
    assert!(trigger_bps > 0.0, "validated: a trigger is a move");
    let mut quoted_count = 0usize;
    for transaction in transactions {
        for swap in swaps(transaction) {
            let Some(at) = pools.iter().position(|pool| pool.address == swap.pool) else {
                continue;
            };
            if quoted_count == PREDICTED_SWAPS_MAX {
                tracing::warn!(
                    swaps = PREDICTED_SWAPS_MAX,
                    "more deshredded swaps than a step quotes; the rest are left out"
                );
                return None;
            }
            quoted_count += 1;
            let Some((direction, base_atoms)) = apply(&pools[at], &mut states[at], &swap) else {
                continue;
            };
            let move_bps = (states[at].mid(&pools[at]) / mids[at]).ln() * 10_000.0;
            // A move that isn't a number (a price of nothing) triggers nothing.
            if move_bps.abs() >= trigger_bps {
                return Some(Predicted {
                    signature: transaction.signature,
                    slot: transaction.slot,
                    at,
                    direction,
                    base_atoms,
                    move_bps,
                });
            }
        }
    }
    None
}

/// `swap` executed on `state`, if the program would execute it: its
/// direction and base atoms. A swap the quote can't fill, or whose own
/// slippage bound it breaks, would fail, and leaves the state as it was.
fn apply(pool: &amm::Pool, state: &mut amm::State, swap: &Swap) -> Option<(amm::Direction, u64)> {
    let direction = swap.direction(pool)?;
    let quoted = state
        .quote(&pool.address, direction, swap.mode, swap.amount)
        .ok()?;
    let is_within_bound = match swap.mode {
        amm::Mode::ExactIn => quoted.amount_out >= swap.threshold,
        amm::Mode::ExactOut => quoted.amount_in <= swap.threshold,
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
pub(crate) mod tests {
    use solana_transaction::{AccountMeta, Instruction};

    use super::*;
    use crate::venue::amm::tests::{ORCA, RAYDIUM, chain_of};

    const SOL_ATOMS: u64 = 1_000_000_000;

    /// One of the kit's mainnet fixture pools and its observed state.
    async fn fixture((name, program): (&str, amm::Program)) -> (amm::Pool, amm::State) {
        let (chain, instrument) = chain_of(name, program);
        let pool = amm::Pool::read(&*chain, &instrument).await.expect("pool");
        let state = amm::State::read(&*chain, &pool).await.expect("state");
        (pool, state)
    }

    /// `instructions` as a transaction before replay carries them: one key
    /// list, instructions indexing into it.
    pub(crate) fn compiled(
        instructions: &[Instruction],
        slot: u64,
        mark: u8,
    ) -> DeshredTransaction {
        let mut keys: Vec<Address> = Vec::new();
        let mut index = |key: &Pubkey| -> u8 {
            let bytes = key.to_bytes();
            let at = keys.iter().position(|k| *k == bytes).unwrap_or_else(|| {
                keys.push(bytes);
                keys.len() - 1
            });
            u8::try_from(at).expect("a small transaction")
        };
        let instructions = instructions
            .iter()
            .map(|instruction| CompiledInstruction {
                program: index(&instruction.program_id),
                accounts: instruction
                    .accounts
                    .iter()
                    .map(|a| index(&a.pubkey))
                    .collect(),
                data: instruction.data.clone(),
            })
            .collect();
        DeshredTransaction {
            slot,
            signature: [mark; 64],
            account_keys: keys,
            instructions,
            shreds: None,
        }
    }

    /// `swap_v2` through `pool`, as the kit builds it for a trader.
    pub(crate) fn swap_v2(
        pool: &amm::Pool,
        state: &amm::State,
        direction: amm::Direction,
        mode: amm::Mode,
        amount: u64,
        threshold: u64,
    ) -> Instruction {
        let owner = Pubkey::new_unique();
        match state {
            amm::State::Whirlpool { pool: decoded, .. } => whirlpool::ix::swap_v2(
                &owner,
                &pool.address,
                decoded,
                &whirlpool::ix::MintPrograms::default(),
                &[Pubkey::new_unique(); whirlpool::SWAP_TICK_ARRAYS_MAX],
                &whirlpool::ix::SwapV2Args {
                    direction: match direction {
                        amm::Direction::BaseIn => whirlpool::SwapDirection::AToB,
                        amm::Direction::QuoteIn => whirlpool::SwapDirection::BToA,
                    },
                    mode: match mode {
                        amm::Mode::ExactIn => whirlpool::SwapMode::ExactIn,
                        amm::Mode::ExactOut => whirlpool::SwapMode::ExactOut,
                    },
                    amount,
                    other_amount_threshold: threshold,
                    sqrt_price_limit_x64: 0,
                },
            ),
            amm::State::RaydiumClmm { pool: decoded, .. } => clmm::ix::swap_v2(
                &owner,
                &pool.address,
                decoded,
                &clmm::ix::MintPrograms::default(),
                None,
                &[Pubkey::new_unique()],
                &clmm::ix::SwapV2Args {
                    direction: match direction {
                        amm::Direction::BaseIn => clmm::SwapDirection::ZeroForOne,
                        amm::Direction::QuoteIn => clmm::SwapDirection::OneForZero,
                    },
                    mode: match mode {
                        amm::Mode::ExactIn => clmm::SwapMode::ExactIn,
                        amm::Mode::ExactOut => clmm::SwapMode::ExactOut,
                    },
                    amount,
                    other_amount_threshold: threshold,
                    sqrt_price_limit_x64: 0,
                },
            ),
            amm::State::MeteoraDammV2 { .. } => unreachable!("the fixtures are CLMMs"),
        }
    }

    /// The legacy `swap` data: what `swap_v2` encodes, under `swap`'s
    /// discriminator.
    fn swap_data(amount: u64, threshold: u64, exact_in: u8, a_to_b: Option<u8>) -> Vec<u8> {
        let mut data = SWAP_DISCRIMINATOR.to_vec();
        data.extend_from_slice(&amount.to_le_bytes());
        data.extend_from_slice(&threshold.to_le_bytes());
        data.extend_from_slice(&0u128.to_le_bytes());
        data.push(exact_in);
        data.extend(a_to_b);
        data
    }

    fn legacy(program: Pubkey, accounts: Vec<Pubkey>, data: Vec<u8>) -> Instruction {
        Instruction {
            program_id: program,
            accounts: accounts
                .into_iter()
                .map(|key| AccountMeta::new(key, false))
                .collect(),
            data,
        }
    }

    #[test]
    fn both_programs_name_their_swaps_alike() {
        assert_eq!(
            whirlpool::ix::SWAP_V2_DISCRIMINATOR,
            clmm::ix::SWAP_V2_DISCRIMINATOR
        );
        assert_eq!(SWAP_DATA_LEN, 41);
    }

    #[tokio::test]
    async fn a_swap_v2_decodes_as_the_kit_encodes_it() {
        for venue in [ORCA, RAYDIUM] {
            let (pool, state) = fixture(venue).await;
            for (direction, mode) in [
                (amm::Direction::BaseIn, amm::Mode::ExactIn),
                (amm::Direction::QuoteIn, amm::Mode::ExactOut),
            ] {
                let instruction = swap_v2(&pool, &state, direction, mode, 7 * SOL_ATOMS, 42);
                let decoded = swaps(&compiled(&[instruction], 1, 1));
                assert_eq!(decoded.len(), 1, "{}", venue.0);
                let swap = decoded[0];
                assert_eq!(
                    (swap.pool, swap.mode, swap.amount, swap.threshold),
                    (pool.address, mode, 7 * SOL_ATOMS, 42)
                );
                assert_eq!(swap.direction(&pool), Some(direction), "{}", venue.0);
            }
        }
    }

    #[tokio::test]
    async fn a_legacy_swap_decodes_by_its_own_account_order() {
        let (orca, _) = fixture(ORCA).await;
        let (raydium, _) = fixture(RAYDIUM).await;
        let any = Pubkey::new_unique;
        // Whirlpool `swap`: token program, authority, pool, then accounts.
        let whirlpool_swap = legacy(
            whirlpool::PROGRAM_ID,
            vec![any(), any(), orca.address, any(), orca.base.vault],
            swap_data(5, 6, 1, Some(0)),
        );
        // Raydium `swap`: payer, config, pool, two accounts, the vault paid
        // into.
        let raydium_swap = legacy(
            clmm::PROGRAM_ID,
            vec![
                any(),
                any(),
                raydium.address,
                any(),
                any(),
                raydium.base.vault,
            ],
            swap_data(8, 9, 0, None),
        );
        let decoded = swaps(&compiled(&[whirlpool_swap, raydium_swap], 1, 1));
        assert_eq!(decoded.len(), 2);
        assert_eq!(decoded[0].pool, orca.address);
        assert_eq!(decoded[0].direction(&orca), Some(amm::Direction::QuoteIn));
        assert_eq!(
            (decoded[0].mode, decoded[0].amount),
            (amm::Mode::ExactIn, 5)
        );
        assert_eq!(decoded[1].pool, raydium.address);
        assert_eq!(decoded[1].direction(&raydium), Some(amm::Direction::BaseIn));
        assert_eq!(
            (decoded[1].mode, decoded[1].threshold),
            (amm::Mode::ExactOut, 9)
        );
    }

    #[tokio::test]
    async fn what_isnt_a_swap_of_these_programs_is_ignored() {
        let (raydium, state) = fixture(RAYDIUM).await;
        let any = Pubkey::new_unique;
        let real = swap_v2(
            &raydium,
            &state,
            amm::Direction::BaseIn,
            amm::Mode::ExactIn,
            SOL_ATOMS,
            0,
        );
        let mut other_program = real.clone();
        other_program.program_id = any();
        let mut unknown = real.clone();
        unknown.data[0] ^= 0xff;
        let mut truncated = real.clone();
        truncated.data.truncate(SWAP_DATA_LEN - 1);
        let mut not_a_bool = real.clone();
        not_a_bool.data[40] = 2;
        let mut nothing = real.clone();
        nothing.data[8..16].copy_from_slice(&0u64.to_le_bytes());
        let mut too_few_accounts = real.clone();
        too_few_accounts.accounts.truncate(5);
        let whirlpool_without_direction = legacy(
            whirlpool::PROGRAM_ID,
            vec![any(), any(), any()],
            swap_data(5, 6, 1, None),
        );
        let ignored = [
            other_program,
            unknown,
            truncated,
            not_a_bool,
            nothing,
            too_few_accounts,
            whirlpool_without_direction,
        ];
        assert!(swaps(&compiled(&ignored, 1, 1)).is_empty());
        // A Raydium swap paying into a vault that isn't the pool's goes no
        // known way.
        let mut stranger = real;
        stranger.accounts[5].pubkey = any();
        let transactions = [compiled(&[stranger], 1, 1)];
        assert_eq!(swaps(&transactions[0])[0].direction(&raydium), None);
        let mut states = vec![state];
        let mid = states[0].mid(&raydium);
        assert_eq!(
            predict(&[raydium], &mut states, &[mid], &transactions, 0.01),
            None
        );
    }

    #[tokio::test]
    async fn swaps_are_quoted_in_order_on_the_state_each_one_leaves() {
        for venue in [ORCA, RAYDIUM] {
            let (pool, observed) = fixture(venue).await;
            let mid = observed.mid(&pool);
            // How far one sell moves the pool alone.
            let sell = |state: &amm::State| {
                swap_v2(
                    &pool,
                    state,
                    amm::Direction::BaseIn,
                    amm::Mode::ExactIn,
                    200 * SOL_ATOMS,
                    0,
                )
            };
            let mut alone = observed.clone();
            let quoted = alone
                .quote(
                    &pool.address,
                    amm::Direction::BaseIn,
                    amm::Mode::ExactIn,
                    200 * SOL_ATOMS,
                )
                .expect("a sell");
            alone.advance(&quoted).expect("advanced");
            let one_bps = (alone.mid(&pool) / mid).ln().abs() * 10_000.0;
            assert!(one_bps > 0.0, "{}", venue.0);
            // A trigger between one sell's move and two's: the second
            // sell, quoted where the first left the pool, fires it.
            let trigger_bps = one_bps * 1.5;
            let transactions = [
                compiled(&[sell(&observed)], 10, 1),
                compiled(&[sell(&observed)], 10, 2),
            ];
            let mut states = vec![observed.clone()];
            let predicted = predict(
                std::slice::from_ref(&pool),
                &mut states,
                &[mid],
                &transactions,
                trigger_bps,
            )
            .expect("the second sell triggers");
            assert_eq!(predicted.signature, [2; 64], "{}", venue.0);
            assert_eq!((predicted.slot, predicted.at), (10, 0));
            assert_eq!(predicted.direction, amm::Direction::BaseIn);
            assert_eq!(predicted.base_atoms, 200 * SOL_ATOMS);
            assert!(predicted.move_bps <= -trigger_bps);
            // A buy back in between undoes the first: nothing triggers.
            let buy_back = swap_v2(
                &pool,
                &observed,
                amm::Direction::QuoteIn,
                amm::Mode::ExactIn,
                quoted.amount_out,
                0,
            );
            let transactions = [
                compiled(&[sell(&observed), buy_back], 10, 1),
                compiled(&[sell(&observed)], 10, 2),
            ];
            let mut states = vec![observed.clone()];
            assert_eq!(
                predict(
                    std::slice::from_ref(&pool),
                    &mut states,
                    &[mid],
                    &transactions,
                    trigger_bps
                ),
                None,
                "{}",
                venue.0
            );
        }
    }

    #[tokio::test]
    async fn a_swap_its_own_slippage_bound_would_fail_is_left_out() {
        let (pool, observed) = fixture(ORCA).await;
        let mid = observed.mid(&pool);
        let quoted = observed
            .quote(
                &pool.address,
                amm::Direction::BaseIn,
                amm::Mode::ExactIn,
                200 * SOL_ATOMS,
            )
            .expect("a sell");
        let greedy = swap_v2(
            &pool,
            &observed,
            amm::Direction::BaseIn,
            amm::Mode::ExactIn,
            200 * SOL_ATOMS,
            quoted.amount_out + 1,
        );
        let mut states = vec![observed.clone()];
        let transactions = [compiled(&[greedy], 10, 1)];
        assert_eq!(
            predict(
                std::slice::from_ref(&pool),
                &mut states,
                &[mid],
                &transactions,
                0.01
            ),
            None
        );
        assert_eq!(states[0].sqrt_price_x64(), observed.sqrt_price_x64());
    }
}
