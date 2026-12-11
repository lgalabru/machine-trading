//! Meteora DLMM's swaps as pending intents: `swap`, `swap2` (exact in) and
//! `swap_exact_out`, `swap_exact_out2` (exact out).
//!
//! All four take the IDL's swap accounts (`idls/dlmm.json`, program
//! 0.12.0): the pair first, then an optional bitmap extension, both
//! reserves, the trader's input and output token accounts, both mints, the
//! oracle, an optional host fee account, the trader and both token
//! programs. Exact-in swaps carry `amount_in` and `min_amount_out`, exact-
//! out ones `max_in_amount` and `out_amount`.
//!
//! None says which way it goes: the program reads it from the input
//! account's mint. As for DAMM v2, the decoder matches the input and output
//! accounts against the trader's associated token accounts for both mints
//! (two address derivations a swap) and leaves out a swap from any other
//! account. Not decoded: `swap_with_price_impact` (it fixes a price bound,
//! not an output bound) and swaps routed through another program.

use mtx_core::{
    feed::{Address, CompiledInstruction},
    pending::{Intent, Swap, SwapDirection},
};
use mtx_kit::{
    protocols::meteora::dlmm::{self, ix},
    token::associated_token_address,
};
use solana_pubkey::Pubkey;

use super::PendingDecoder;

const PROGRAMS: [Address; 1] = [dlmm::PROGRAM_ID.to_bytes()];

/// The discriminator and two amounts every swap starts with.
const SWAP_DATA_LEN: usize = 8 + 8 + 8;
/// The named accounts up to the second token program.
const SWAP_ACCOUNTS_MIN: usize = 13;

/// Decodes top-level DLMM swaps into [`Intent::Swap`].
pub struct DlmmPairs;

impl PendingDecoder for DlmmPairs {
    fn label(&self) -> &str {
        "dlmm-pairs"
    }

    fn programs(&self) -> &[Address] {
        &PROGRAMS
    }

    fn decode(&self, keys: &[Address], instruction: &CompiledInstruction) -> Option<Intent> {
        let program = *keys.get(usize::from(instruction.program))?;
        if program != PROGRAMS[0] || instruction.accounts.len() < SWAP_ACCOUNTS_MIN {
            return None;
        }
        let data = instruction.data.get(..SWAP_DATA_LEN)?;
        let discriminator: [u8; 8] = data[..8].try_into().ok()?;
        let first = u64::from_le_bytes(data[8..16].try_into().ok()?);
        let second = u64::from_le_bytes(data[16..24].try_into().ok()?);
        // (amount, limit, exact in): an exact-out swap's amount is its
        // output and its limit the most it pays.
        let (amount, limit, exact_in) = match discriminator {
            ix::SWAP_DISCRIMINATOR | ix::SWAP2_DISCRIMINATOR => (first, second, true),
            ix::SWAP_EXACT_OUT_DISCRIMINATOR | ix::SWAP_EXACT_OUT2_DISCRIMINATOR => {
                (second, first, false)
            }
            _ => return None,
        };
        let account = |at: usize| -> Option<Pubkey> {
            let index = *instruction.accounts.get(at)?;
            keys.get(usize::from(index))
                .map(|k| Pubkey::new_from_array(*k))
        };
        let (input, output) = (account(4)?, account(5)?);
        let (mint_x, mint_y, user) = (account(6)?, account(7)?, account(10)?);
        let (program_x, program_y) = (account(11)?, account(12)?);
        let ata_x = associated_token_address(&user, &mint_x, &program_x);
        let ata_y = associated_token_address(&user, &mint_y, &program_y);
        let direction = if (input, output) == (ata_x, ata_y) {
            SwapDirection::BaseIn
        } else if (input, output) == (ata_y, ata_x) {
            SwapDirection::QuoteIn
        } else {
            return None;
        };
        (amount > 0).then_some(Intent::Swap(Swap {
            venue: program,
            pool: account(0)?.to_bytes(),
            direction,
            amount,
            limit,
            exact_in,
            price_limit: 0,
        }))
    }
}

#[cfg(test)]
mod tests {
    use mtx_kit::token::TOKEN_PROGRAM_ID;

    use super::*;

    /// A swap of `user`'s, paying X when `pays_x`, with `data`.
    fn swap(pays_x: bool, data: Vec<u8>) -> (Vec<Address>, Address, CompiledInstruction) {
        let (pair, user) = (Pubkey::new_unique(), Pubkey::new_unique());
        let (mint_x, mint_y) = (Pubkey::new_unique(), Pubkey::new_unique());
        let ata_x = associated_token_address(&user, &mint_x, &TOKEN_PROGRAM_ID);
        let ata_y = associated_token_address(&user, &mint_y, &TOKEN_PROGRAM_ID);
        let (input, output) = if pays_x {
            (ata_x, ata_y)
        } else {
            (ata_y, ata_x)
        };
        let keys: Vec<Address> = [
            dlmm::PROGRAM_ID,
            pair,
            Pubkey::new_unique(),
            Pubkey::new_unique(),
            Pubkey::new_unique(),
            input,
            output,
            mint_x,
            mint_y,
            Pubkey::new_unique(),
            user,
            TOKEN_PROGRAM_ID,
        ]
        .iter()
        .map(Pubkey::to_bytes)
        .collect();
        // The optional extension and host fee accounts name the program.
        let accounts = vec![1, 0, 2, 3, 5, 6, 7, 8, 9, 0, 10, 11, 11];
        (
            keys,
            pair.to_bytes(),
            CompiledInstruction {
                program: 0,
                accounts,
                data,
            },
        )
    }

    fn data(discriminator: [u8; 8], first: u64, second: u64) -> Vec<u8> {
        let mut data = discriminator.to_vec();
        data.extend_from_slice(&first.to_le_bytes());
        data.extend_from_slice(&second.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        data
    }

    #[test]
    fn swaps_decode_with_their_direction_mode_and_bounds() {
        for (pays_x, discriminator, direction, exact_in, amount, limit) in [
            (
                true,
                ix::SWAP_DISCRIMINATOR,
                SwapDirection::BaseIn,
                true,
                5,
                7,
            ),
            (
                false,
                ix::SWAP2_DISCRIMINATOR,
                SwapDirection::QuoteIn,
                true,
                5,
                7,
            ),
            (
                true,
                ix::SWAP_EXACT_OUT_DISCRIMINATOR,
                SwapDirection::BaseIn,
                false,
                7,
                5,
            ),
            (
                false,
                ix::SWAP_EXACT_OUT2_DISCRIMINATOR,
                SwapDirection::QuoteIn,
                false,
                7,
                5,
            ),
        ] {
            let (keys, pair, instruction) = swap(pays_x, data(discriminator, 5, 7));
            let Some(Intent::Swap(decoded)) = DlmmPairs.decode(&keys, &instruction) else {
                panic!("a swap");
            };
            assert_eq!(decoded.pool, pair);
            assert_eq!((decoded.direction, decoded.exact_in), (direction, exact_in));
            assert_eq!((decoded.amount, decoded.limit), (amount, limit));
        }
    }

    #[test]
    fn foreign_accounts_other_instructions_and_empty_swaps_are_left_out() {
        let (mut keys, _, instruction) = swap(true, data(ix::SWAP2_DISCRIMINATOR, 5, 7));
        keys[5] = Pubkey::new_unique().to_bytes();
        assert!(
            DlmmPairs.decode(&keys, &instruction).is_none(),
            "not an ATA"
        );
        let (keys, _, instruction) = swap(true, data([9; 8], 5, 7));
        assert!(
            DlmmPairs.decode(&keys, &instruction).is_none(),
            "another instruction"
        );
        let (keys, _, instruction) = swap(true, data(ix::SWAP_DISCRIMINATOR, 0, 7));
        assert!(
            DlmmPairs.decode(&keys, &instruction).is_none(),
            "nothing in"
        );
        let (keys, _, mut instruction) = swap(true, data(ix::SWAP_DISCRIMINATOR, 5, 7));
        instruction.accounts.truncate(SWAP_ACCOUNTS_MIN - 1);
        assert!(DlmmPairs.decode(&keys, &instruction).is_none(), "short");
    }
}
