//! Instruction encoding from the pinned SwapCtx/SwapParameters2 ABI.
use mtx_addon_kit::solana::token::associated_token_address;
use solana_instruction::{AccountMeta, Instruction};
use solana_pubkey::Pubkey;

use super::{Direction, PROGRAM_ID, Snapshot};
pub fn authority() -> Pubkey {
    mtx_addon_kit::solana::pda::find_program_address(&[b"pool_authority"], &PROGRAM_ID).0
}
pub fn event_authority() -> Pubkey {
    mtx_addon_kit::solana::pda::find_program_address(&[b"__event_authority"], &PROGRAM_ID).0
}
pub(super) enum Mode {
    ExactIn,
    ExactOut,
}
pub(super) fn swap(
    snapshot: &Snapshot,
    wallet: Pubkey,
    direction: Direction,
    amount: u64,
    minimum: u64,
) -> Instruction {
    swap_mode(snapshot, wallet, direction, amount, minimum, Mode::ExactIn)
}
pub(super) fn swap_mode(
    snapshot: &Snapshot,
    wallet: Pubkey,
    direction: Direction,
    amount: u64,
    minimum: u64,
    mode: Mode,
) -> Instruction {
    assert!(amount > 0);
    assert!(minimum > 0);
    let pool = &snapshot.pool;
    let ata = |i: usize| associated_token_address(&wallet, &pool.mints[i], &snapshot.programs[i]);
    let accounts = vec![
        AccountMeta::new_readonly(authority(), false),
        AccountMeta::new(snapshot.address, false),
        AccountMeta::new(ata(direction.input_index()), false),
        AccountMeta::new(ata(direction.output_index()), false),
        AccountMeta::new(pool.vaults[0], false),
        AccountMeta::new(pool.vaults[1], false),
        AccountMeta::new_readonly(pool.mints[0], false),
        AccountMeta::new_readonly(pool.mints[1], false),
        AccountMeta::new_readonly(wallet, true),
        AccountMeta::new_readonly(snapshot.programs[0], false),
        AccountMeta::new_readonly(snapshot.programs[1], false),
        // Anchor's optional account sentinel: no referral fee recipient.
        AccountMeta::new_readonly(PROGRAM_ID, false),
        AccountMeta::new_readonly(event_authority(), false),
        AccountMeta::new_readonly(PROGRAM_ID, false),
    ];
    // sha256("global:swap2")[..8], followed by amounts and the pinned mode tag.
    let mut data = Vec::with_capacity(25);
    data.extend_from_slice(&[65, 75, 63, 76, 235, 91, 91, 136]);
    data.extend_from_slice(&amount.to_le_bytes());
    data.extend_from_slice(&minimum.to_le_bytes());
    data.push(match mode {
        Mode::ExactIn => 0,
        Mode::ExactOut => 2,
    });
    Instruction {
        program_id: PROGRAM_ID,
        accounts,
        data,
    }
}
#[cfg(feature = "chain")]
pub fn create_token_accounts(
    payer: Pubkey,
    wallet: Pubkey,
    snapshot: &Snapshot,
) -> [Instruction; 2] {
    std::array::from_fn(|i| {
        mtx_addon_kit::solana::chain::token::create_ata_idempotent_for(
            &payer,
            &wallet,
            &snapshot.pool.mints[i],
            &snapshot.programs[i],
        )
    })
}
