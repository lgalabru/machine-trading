//! PumpSwap's v2 trades: `sell_v2`, `buy_exact_quote_in_v2` and `buy_v2`,
//! with the 17 accounts `idl/pump_amm.json` lists for them
//! (`pump-fun/pump-public-docs@e244b35ba70864c029411e81ed1bbd4dee4d2926`,
//! `docs/instructions/PUMP_SWAP_TRADE_V2.md`).
//!
//! A v2 trade keeps the protocol and creator fees in the pool's quote vault
//! until they are swept, and pays the buyback slice of the protocol fee to
//! one of the global config's buyback recipients' quote token accounts,
//! which must exist (the wrapped-SOL and USDC ones do). It creates the
//! trader's `user_volume_accumulator` on first use, at the trader's
//! expense. The program refuses v2 trades on mayhem-mode pools and
//! cashback coins; so does [`check_supported`].
//!
//! Each builder's last two arguments are its amount and its threshold, at
//! data bytes 8..16 and 16..24, as for the concentrated-liquidity swaps.

#[cfg(feature = "chain")]
use mtx_addon_kit::solana::chain::token::create_ata_idempotent_for;
use mtx_addon_kit::solana::token::associated_token_address;
use solana_instruction::{AccountMeta, Instruction};
use solana_pubkey::Pubkey;

use super::{Error, FEE_PROGRAM_ID, PROGRAM_ID, state::Pool};

/// Anchor discriminators from the IDL.
pub const BUY_DISCRIMINATOR: [u8; 8] = [102, 6, 61, 18, 1, 218, 235, 234];
pub const SELL_DISCRIMINATOR: [u8; 8] = [51, 230, 133, 164, 1, 127, 131, 173];
pub const BUY_EXACT_QUOTE_IN_DISCRIMINATOR: [u8; 8] = [198, 46, 21, 82, 180, 217, 232, 112];
pub const BUY_V2_DISCRIMINATOR: [u8; 8] = [184, 23, 238, 97, 103, 197, 211, 61];
pub const SELL_V2_DISCRIMINATOR: [u8; 8] = [93, 246, 130, 60, 231, 233, 64, 178];
pub const BUY_EXACT_QUOTE_IN_V2_DISCRIMINATOR: [u8; 8] = [194, 171, 28, 70, 104, 77, 91, 47];

/// The system program, which creates the volume accumulator.
const SYSTEM_PROGRAM_ID: Pubkey = solana_pubkey::pubkey!("11111111111111111111111111111111");

/// The program's only global config: seeds `["global_config"]`.
pub fn global_config_address() -> Pubkey {
    mtx_addon_kit::solana::pda::find_program_address(&[b"global_config"], &PROGRAM_ID).0
}

/// The Pump Fees program's schedule for PumpSwap: seeds `["fee_config",
/// PumpSwap's program id]` under the fee program.
pub fn fee_config_address() -> Pubkey {
    mtx_addon_kit::solana::pda::find_program_address(
        &[b"fee_config", PROGRAM_ID.as_ref()],
        &FEE_PROGRAM_ID,
    )
    .0
}

/// Anchor's event authority: seeds `["__event_authority"]`.
pub fn event_authority_address() -> Pubkey {
    mtx_addon_kit::solana::pda::find_program_address(&[b"__event_authority"], &PROGRAM_ID).0
}

/// A trader's volume accumulator: seeds `["user_volume_accumulator",
/// user]`.
pub fn user_volume_accumulator_address(user: &Pubkey) -> Pubkey {
    mtx_addon_kit::solana::pda::find_program_address(
        &[b"user_volume_accumulator", user.as_ref()],
        &PROGRAM_ID,
    )
    .0
}

/// The token program of each of a pool's mints: a mint's owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MintPrograms {
    pub base: Pubkey,
    pub quote: Pubkey,
}

/// Whether a v2 trade can go through `pool`.
pub fn check_supported(pool: &Pool) -> Result<(), Error> {
    if pool.is_mayhem_mode || pool.is_cashback_coin {
        return Err(Error::Unsupported);
    }
    Ok(())
}

/// One of the v2 trades, by what its amount fixes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trade {
    /// `sell_v2(base_amount_in, min_quote_amount_out)`.
    Sell { base_in: u64, min_quote_out: u64 },
    /// `buy_exact_quote_in_v2(spendable_quote_in, min_base_amount_out)`.
    BuyExactQuoteIn { quote_in: u64, min_base_out: u64 },
    /// `buy_v2(base_amount_out, max_quote_amount_in)`.
    Buy { base_out: u64, max_quote_in: u64 },
}

impl Trade {
    fn data(self) -> [u8; 24] {
        let (discriminator, amount, threshold) = match self {
            Self::Sell {
                base_in,
                min_quote_out,
            } => (SELL_V2_DISCRIMINATOR, base_in, min_quote_out),
            Self::BuyExactQuoteIn {
                quote_in,
                min_base_out,
            } => (BUY_EXACT_QUOTE_IN_V2_DISCRIMINATOR, quote_in, min_base_out),
            Self::Buy {
                base_out,
                max_quote_in,
            } => (BUY_V2_DISCRIMINATOR, base_out, max_quote_in),
        };
        let mut data = [0u8; 24];
        data[..8].copy_from_slice(&discriminator);
        data[8..16].copy_from_slice(&amount.to_le_bytes());
        data[16..24].copy_from_slice(&threshold.to_le_bytes());
        data
    }
}

/// The v2 `trade` through `pool` at `pool_address` for `user`, paying from
/// and receiving into its associated token accounts. `buyback_recipient`
/// is one of the global config's buyback fee recipient wallets; the
/// builder passes its associated token account for the quote mint.
pub fn trade_v2(
    user: &Pubkey,
    pool_address: &Pubkey,
    pool: &Pool,
    programs: &MintPrograms,
    buyback_recipient: &Pubkey,
    trade: Trade,
) -> Instruction {
    let data = trade.data();
    assert_ne!(
        u64::from_le_bytes(data[8..16].try_into().expect("8 bytes")),
        0,
        "the program refuses a zero amount"
    );
    let accounts = vec![
        AccountMeta::new(*pool_address, false),
        AccountMeta::new(*user, true),
        AccountMeta::new_readonly(global_config_address(), false),
        AccountMeta::new_readonly(pool.base_mint, false),
        AccountMeta::new_readonly(pool.quote_mint, false),
        AccountMeta::new(
            associated_token_address(user, &pool.base_mint, &programs.base),
            false,
        ),
        AccountMeta::new(
            associated_token_address(user, &pool.quote_mint, &programs.quote),
            false,
        ),
        AccountMeta::new(pool.pool_base_token_account, false),
        AccountMeta::new(pool.pool_quote_token_account, false),
        AccountMeta::new_readonly(programs.base, false),
        AccountMeta::new_readonly(programs.quote, false),
        AccountMeta::new_readonly(SYSTEM_PROGRAM_ID, false),
        AccountMeta::new(user_volume_accumulator_address(user), false),
        AccountMeta::new_readonly(fee_config_address(), false),
        AccountMeta::new(
            associated_token_address(buyback_recipient, &pool.quote_mint, &programs.quote),
            false,
        ),
        AccountMeta::new_readonly(event_authority_address(), false),
        AccountMeta::new_readonly(PROGRAM_ID, false),
    ];
    assert_eq!(accounts.len(), 17, "a v2 trade takes 17 accounts");
    Instruction {
        program_id: PROGRAM_ID,
        accounts,
        data: data.to_vec(),
    }
}

/// Creates `owner`'s associated token accounts for both of the pool's
/// mints, if they don't exist. With the chain only (feature `pumpswap`).
#[cfg(feature = "chain")]
pub fn create_token_accounts(
    payer: &Pubkey,
    owner: &Pubkey,
    pool: &Pool,
    programs: &MintPrograms,
) -> [Instruction; 2] {
    [
        create_ata_idempotent_for(payer, owner, &pool.base_mint, &programs.base),
        create_ata_idempotent_for(payer, owner, &pool.quote_mint, &programs.quote),
    ]
}

#[cfg(test)]
mod tests {
    use mtx_addon_kit::solana::token::TOKEN_PROGRAM_ID;

    use super::*;

    #[test]
    fn derived_addresses_match_the_deployed_program() {
        assert_eq!(
            global_config_address().to_string(),
            "ADyA8hdefvWN2dbGGWFotbzWxrAvLW83WG6QCVXvJKqw",
            "the address the program's docs name"
        );
        // Accounts 13 and 15 of a mainnet `buy_exact_quote_in_v2`
        // (slot 479,887,565).
        assert_eq!(
            fee_config_address().to_string(),
            "5PHirr8joyTMp9JMm6nW7hNDVyEYdkzDqazxPD7RaTjx"
        );
        assert_eq!(
            event_authority_address().to_string(),
            "GS4CU59F31iL7aR2Q8zVS8DRrcRnXX1yjQ66TqNVQnaR"
        );
    }

    #[test]
    fn a_trade_puts_its_amount_and_threshold_where_a_guard_reads_them() {
        let pool = Pool {
            index: 0,
            creator: Pubkey::new_unique(),
            base_mint: Pubkey::new_unique(),
            quote_mint: super::super::WRAPPED_SOL_MINT,
            pool_base_token_account: Pubkey::new_unique(),
            pool_quote_token_account: Pubkey::new_unique(),
            coin_creator: Pubkey::default(),
            is_mayhem_mode: false,
            is_cashback_coin: false,
            virtual_quote_reserves: 0,
            creator_fee_bps: 0,
            protocol_fees: 0,
            creator_fees: 0,
        };
        let programs = MintPrograms {
            base: TOKEN_PROGRAM_ID,
            quote: TOKEN_PROGRAM_ID,
        };
        let ix = trade_v2(
            &Pubkey::new_unique(),
            &Pubkey::new_unique(),
            &pool,
            &programs,
            &Pubkey::new_unique(),
            Trade::Sell {
                base_in: 7,
                min_quote_out: 9,
            },
        );
        assert_eq!(ix.data[..8], SELL_V2_DISCRIMINATOR);
        assert_eq!(u64::from_le_bytes(ix.data[8..16].try_into().unwrap()), 7);
        assert_eq!(u64::from_le_bytes(ix.data[16..24].try_into().unwrap()), 9);
        assert!(ix.accounts[1].is_signer && ix.accounts[0].is_writable);
        let mut mayhem = pool.clone();
        mayhem.is_mayhem_mode = true;
        assert_eq!(check_supported(&mayhem), Err(Error::Unsupported));
    }
}
