//! DLMM addresses and the `swap2` instruction, with the accounts the IDL
//! lists for it (`idls/dlmm.json`, program 0.12.0).
//!
//! `swap2` names the pair, an optional bitmap extension, both reserves, the
//! trader's input and output token accounts, both mints, the oracle, an
//! optional host fee account, the trader, both token programs, the memo
//! program and the event authority; the bin arrays the swap walks follow
//! as remaining accounts, in walking order. Its data is the amount in, the
//! minimum out (bytes 16..24, as for the other venues' swaps) and the
//! transfer-hook slices of `RemainingAccountsInfo`, which this builder
//! leaves empty: mints with transfer hooks aren't supported.

#[cfg(feature = "chain")]
use mtx_addon_kit::solana::chain::token::create_ata_idempotent_for;
use mtx_addon_kit::solana::token::associated_token_address;
use solana_instruction::{AccountMeta, Instruction};
use solana_pubkey::Pubkey;

use super::{PROGRAM_ID, state::LbPair};

/// Anchor discriminators from the IDL.
pub const SWAP_DISCRIMINATOR: [u8; 8] = [248, 198, 158, 145, 225, 117, 135, 200];
pub const SWAP2_DISCRIMINATOR: [u8; 8] = [65, 75, 63, 76, 235, 91, 91, 136];
pub const SWAP_EXACT_OUT_DISCRIMINATOR: [u8; 8] = [250, 73, 101, 33, 38, 207, 75, 184];
pub const SWAP_EXACT_OUT2_DISCRIMINATOR: [u8; 8] = [43, 215, 247, 132, 137, 60, 243, 81];

/// The SPL Memo program, which `swap2` takes.
pub const MEMO_PROGRAM_ID: Pubkey =
    solana_pubkey::pubkey!("MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr");

/// A bin array: seeds `["bin_array", pair, index as i64 little-endian]`.
pub fn bin_array_address(lb_pair: &Pubkey, index: i64) -> Pubkey {
    mtx_addon_kit::solana::pda::find_program_address(
        &[b"bin_array", lb_pair.as_ref(), &index.to_le_bytes()],
        &PROGRAM_ID,
    )
    .0
}

/// A pair's bitmap extension: seeds `["bitmap", pair]`.
pub fn bitmap_extension_address(lb_pair: &Pubkey) -> Pubkey {
    mtx_addon_kit::solana::pda::find_program_address(&[b"bitmap", lb_pair.as_ref()], &PROGRAM_ID).0
}

/// Anchor's event authority: seeds `["__event_authority"]`.
pub fn event_authority_address() -> Pubkey {
    mtx_addon_kit::solana::pda::find_program_address(&[b"__event_authority"], &PROGRAM_ID).0
}

/// The token program of each of a pair's mints: a mint's owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MintPrograms {
    pub x: Pubkey,
    pub y: Pubkey,
}

/// A swap to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Swap2 {
    /// Pays X for Y when true.
    pub swap_for_y: bool,
    pub amount_in: u64,
    pub min_amount_out: u64,
    /// The bin arrays the swap walks, in order
    /// ([`super::bin_array_addresses`]).
    pub bin_arrays: Vec<Pubkey>,
    /// The pair's bitmap extension, if it has one.
    pub bitmap_extension: Option<Pubkey>,
}

/// `swap2` for `user`, paying from and receiving into its associated token
/// accounts.
pub fn swap2(
    user: &Pubkey,
    lb_pair_address: &Pubkey,
    pair: &LbPair,
    programs: &MintPrograms,
    swap: &Swap2,
) -> Instruction {
    assert!(swap.amount_in > 0, "the program refuses a zero amount");
    assert!(
        !swap.bin_arrays.is_empty(),
        "a swap walks at least the active array"
    );
    let ata_x = associated_token_address(user, &pair.token_x_mint, &programs.x);
    let ata_y = associated_token_address(user, &pair.token_y_mint, &programs.y);
    let (input, output) = if swap.swap_for_y {
        (ata_x, ata_y)
    } else {
        (ata_y, ata_x)
    };
    // Anchor's optional-account sentinel: the program's own id.
    let optional = |key: Option<Pubkey>| match key {
        Some(key) => AccountMeta::new(key, false),
        None => AccountMeta::new_readonly(PROGRAM_ID, false),
    };
    let mut accounts = vec![
        AccountMeta::new(*lb_pair_address, false),
        optional(swap.bitmap_extension),
        AccountMeta::new(pair.reserve_x, false),
        AccountMeta::new(pair.reserve_y, false),
        AccountMeta::new(input, false),
        AccountMeta::new(output, false),
        AccountMeta::new_readonly(pair.token_x_mint, false),
        AccountMeta::new_readonly(pair.token_y_mint, false),
        AccountMeta::new(pair.oracle, false),
        optional(None),
        AccountMeta::new_readonly(*user, true),
        AccountMeta::new_readonly(programs.x, false),
        AccountMeta::new_readonly(programs.y, false),
        AccountMeta::new_readonly(MEMO_PROGRAM_ID, false),
        AccountMeta::new_readonly(event_authority_address(), false),
        AccountMeta::new_readonly(PROGRAM_ID, false),
    ];
    accounts.extend(
        swap.bin_arrays
            .iter()
            .map(|key| AccountMeta::new(*key, false)),
    );
    let mut data = Vec::with_capacity(8 + 8 + 8 + 4);
    data.extend_from_slice(&SWAP2_DISCRIMINATOR);
    data.extend_from_slice(&swap.amount_in.to_le_bytes());
    data.extend_from_slice(&swap.min_amount_out.to_le_bytes());
    // `RemainingAccountsInfo { slices: vec![] }`.
    data.extend_from_slice(&0u32.to_le_bytes());
    Instruction {
        program_id: PROGRAM_ID,
        accounts,
        data,
    }
}

/// Creates `owner`'s associated token accounts for both of the pair's
/// mints, if they don't exist. With the chain only (feature
/// `meteora-dlmm`).
#[cfg(feature = "chain")]
pub fn create_token_accounts(
    payer: &Pubkey,
    owner: &Pubkey,
    pair: &LbPair,
    programs: &MintPrograms,
) -> [Instruction; 2] {
    [
        create_ata_idempotent_for(payer, owner, &pair.token_x_mint, &programs.x),
        create_ata_idempotent_for(payer, owner, &pair.token_y_mint, &programs.y),
    ]
}
