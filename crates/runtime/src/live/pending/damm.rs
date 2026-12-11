//! Meteora DAMM v2's swaps as pending intents: `swap` and `swap2`.
//!
//! Both take the same accounts (`SwapCtx` at
//! `MeteoraAg/damm-v2@ca5cc75a691520751e0942808a2ec02602ce5380`): the pool
//! second, then the trader's input and output token accounts, both vaults,
//! both mints, the payer and both token programs. `swap` carries
//! `amount_in` and `minimum_amount_out`; `swap2` carries two amounts and a
//! mode: exact in (0) and partial fill (1) pay `amount_0` for at least
//! `amount_1`, exact out (2) receives `amount_0` for at most `amount_1`.
//!
//! Neither says which way it goes: the program reads it from the input
//! account's mint, which a transaction before replay doesn't carry. The
//! decoder derives the payer's associated token accounts for both mints
//! and matches them against the input and output accounts (two address
//! derivations a swap). A swap from an account that isn't an associated
//! token account is left out. A partial-fill swap is decoded as exact in:
//! the predictor quotes it as a full fill, and leaves it out if the pool
//! can't fill it.

use mtx_core::{
    feed::{Address, CompiledInstruction},
    pending::{Intent, Swap, SwapDirection},
};
use mtx_kit::{protocols::meteora::damm_v2 as damm, token::associated_token_address};
use solana_pubkey::Pubkey;

use super::PendingDecoder;

const PROGRAMS: [Address; 1] = [damm::PROGRAM_ID.to_bytes()];

/// `sha256("global:swap")[..8]` and `sha256("global:swap2")[..8]`.
const SWAP_DISCRIMINATOR: [u8; 8] = [0xf8, 0xc6, 0x9e, 0x91, 0xe1, 0x75, 0x87, 0xc8];
const SWAP2_DISCRIMINATOR: [u8; 8] = [65, 75, 63, 76, 235, 91, 91, 136];

/// `swap`: discriminator and two amounts. `swap2` adds its mode.
const SWAP_DATA_LEN: usize = 8 + 8 + 8;
/// `SwapCtx`'s accounts up to the second token program.
const SWAP_ACCOUNTS_MIN: usize = 11;

/// Decodes top-level DAMM v2 swaps into [`Intent::Swap`].
pub struct DammV2Pools;

impl PendingDecoder for DammV2Pools {
    fn label(&self) -> &str {
        "damm-v2-pools"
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
        let exact_in = match discriminator {
            SWAP_DISCRIMINATOR => true,
            SWAP2_DISCRIMINATOR => match *instruction.data.get(SWAP_DATA_LEN)? {
                0 | 1 => true,
                2 => false,
                _ => return None,
            },
            _ => return None,
        };
        let account = |at: usize| -> Option<Pubkey> {
            let index = *instruction.accounts.get(at)?;
            keys.get(usize::from(index))
                .map(|k| Pubkey::new_from_array(*k))
        };
        let (input, output) = (account(2)?, account(3)?);
        let (mint_a, mint_b, payer) = (account(6)?, account(7)?, account(8)?);
        let (program_a, program_b) = (account(9)?, account(10)?);
        let direction = if input == associated_token_address(&payer, &mint_a, &program_a)
            && output == associated_token_address(&payer, &mint_b, &program_b)
        {
            SwapDirection::BaseIn
        } else if input == associated_token_address(&payer, &mint_b, &program_b)
            && output == associated_token_address(&payer, &mint_a, &program_a)
        {
            SwapDirection::QuoteIn
        } else {
            return None;
        };
        let amount = u64::from_le_bytes(data[8..16].try_into().ok()?);
        let limit = u64::from_le_bytes(data[16..24].try_into().ok()?);
        (amount > 0).then_some(Intent::Swap(Swap {
            venue: program,
            pool: account(1)?.to_bytes(),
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

    struct Built {
        keys: Vec<Address>,
        pool: Address,
        instruction: CompiledInstruction,
    }

    /// A swap of `payer`'s, paying `pays_a` (A in) or B, with `data`.
    fn swap(pays_a: bool, data: Vec<u8>) -> Built {
        let (pool, payer) = (Pubkey::new_unique(), Pubkey::new_unique());
        let (mint_a, mint_b) = (Pubkey::new_unique(), Pubkey::new_unique());
        let ata_a = associated_token_address(&payer, &mint_a, &TOKEN_PROGRAM_ID);
        let ata_b = associated_token_address(&payer, &mint_b, &TOKEN_PROGRAM_ID);
        let (input, output) = if pays_a {
            (ata_a, ata_b)
        } else {
            (ata_b, ata_a)
        };
        let keys: Vec<Address> = [
            damm::PROGRAM_ID,
            Pubkey::new_unique(),
            pool,
            input,
            output,
            Pubkey::new_unique(),
            Pubkey::new_unique(),
            mint_a,
            mint_b,
            payer,
            TOKEN_PROGRAM_ID,
        ]
        .iter()
        .map(Pubkey::to_bytes)
        .collect();
        // Both token programs are the one key at index 10.
        let accounts = vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 10];
        Built {
            keys,
            pool: pool.to_bytes(),
            instruction: CompiledInstruction {
                program: 0,
                accounts,
                data,
            },
        }
    }

    fn data(discriminator: [u8; 8], amount: u64, limit: u64, mode: Option<u8>) -> Vec<u8> {
        let mut data = discriminator.to_vec();
        data.extend_from_slice(&amount.to_le_bytes());
        data.extend_from_slice(&limit.to_le_bytes());
        data.extend(mode);
        data
    }

    #[test]
    fn swaps_decode_with_the_direction_their_token_accounts_say() {
        for (pays_a, payload, direction, exact_in) in [
            (
                true,
                data(SWAP_DISCRIMINATOR, 5, 7, None),
                SwapDirection::BaseIn,
                true,
            ),
            (
                false,
                data(SWAP2_DISCRIMINATOR, 5, 7, Some(0)),
                SwapDirection::QuoteIn,
                true,
            ),
            (
                true,
                data(SWAP2_DISCRIMINATOR, 5, 7, Some(1)),
                SwapDirection::BaseIn,
                true,
            ),
            (
                false,
                data(SWAP2_DISCRIMINATOR, 5, 7, Some(2)),
                SwapDirection::QuoteIn,
                false,
            ),
        ] {
            let built = swap(pays_a, payload);
            let Some(Intent::Swap(decoded)) = DammV2Pools.decode(&built.keys, &built.instruction)
            else {
                panic!("a swap");
            };
            assert_eq!(decoded.pool, built.pool);
            assert_eq!((decoded.direction, decoded.exact_in), (direction, exact_in));
            assert_eq!((decoded.amount, decoded.limit), (5, 7));
        }
    }

    #[test]
    fn unknown_modes_foreign_accounts_and_empty_swaps_are_left_out() {
        let built = swap(true, data(SWAP2_DISCRIMINATOR, 5, 7, Some(3)));
        assert!(
            DammV2Pools
                .decode(&built.keys, &built.instruction)
                .is_none(),
            "mode 3"
        );
        let built = swap(true, data(SWAP_DISCRIMINATOR, 0, 7, None));
        assert!(
            DammV2Pools
                .decode(&built.keys, &built.instruction)
                .is_none(),
            "nothing in"
        );
        let mut built = swap(true, data(SWAP_DISCRIMINATOR, 5, 7, None));
        // An input account that isn't the payer's associated one.
        built.keys[3] = Pubkey::new_unique().to_bytes();
        assert!(
            DammV2Pools
                .decode(&built.keys, &built.instruction)
                .is_none(),
            "not an ATA"
        );
        let mut built = swap(true, data(SWAP_DISCRIMINATOR, 5, 7, None));
        built.instruction.accounts.truncate(SWAP_ACCOUNTS_MIN - 1);
        assert!(
            DammV2Pools
                .decode(&built.keys, &built.instruction)
                .is_none(),
            "short"
        );
    }
}
