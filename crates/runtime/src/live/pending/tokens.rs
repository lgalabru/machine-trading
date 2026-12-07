//! mtx's token-transfer decoder: SPL Token and Token-2022 `Transfer` and
//! `TransferChecked` into [`Intent::TokenTransfer`].
//!
//! Both programs share the two instructions' layouts: a one-byte tag, then
//! the amount as a little-endian `u64` (and the mint's decimals for a
//! checked transfer). A plain transfer names its source, destination and
//! authority; a checked one names the mint between source and destination.
//! A transfer through another program (a swap's vault movements) is an
//! inner instruction, which a transaction before replay doesn't carry.

use mtx_core::{
    feed::{Address, CompiledInstruction},
    pending::{Intent, TokenTransfer},
};
use mtx_kit::token::{TOKEN_2022_PROGRAM_ID, TOKEN_PROGRAM_ID};

use super::PendingDecoder;

/// `Transfer { amount: u64 }`.
const TRANSFER: u8 = 3;
/// `TransferChecked { amount: u64, decimals: u8 }`.
const TRANSFER_CHECKED: u8 = 12;

const PROGRAMS: [Address; 2] = [
    TOKEN_PROGRAM_ID.to_bytes(),
    TOKEN_2022_PROGRAM_ID.to_bytes(),
];

/// Decodes top-level token transfers of either token program.
pub struct TokenTransfers;

impl PendingDecoder for TokenTransfers {
    fn label(&self) -> &str {
        "token-transfers"
    }

    fn programs(&self) -> &[Address] {
        &PROGRAMS
    }

    fn decode(&self, keys: &[Address], instruction: &CompiledInstruction) -> Option<Intent> {
        let program = *keys.get(usize::from(instruction.program))?;
        let account = |at: usize| -> Option<Address> {
            keys.get(usize::from(*instruction.accounts.get(at)?))
                .copied()
        };
        let (&tag, rest) = instruction.data.split_first()?;
        let amount = u64::from_le_bytes(rest.get(..8)?.try_into().ok()?);
        let (mint, from, to) = match tag {
            TRANSFER if rest.len() == 8 => (None, account(0)?, account(1)?),
            TRANSFER_CHECKED if rest.len() == 9 => (Some(account(1)?), account(0)?, account(2)?),
            _ => return None,
        };
        Some(Intent::TokenTransfer(TokenTransfer {
            program,
            mint,
            from,
            to,
            amount,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: Address = [1; 32];
    const MINT: Address = [2; 32];
    const DESTINATION: Address = [3; 32];
    const AUTHORITY: Address = [4; 32];

    /// Keys: the four accounts, then the program.
    fn decode(program: Address, accounts: Vec<u8>, data: Vec<u8>) -> Option<Intent> {
        TokenTransfers.decode(
            &[SOURCE, MINT, DESTINATION, AUTHORITY, program],
            &CompiledInstruction {
                program: 4,
                accounts,
                data,
            },
        )
    }

    fn data(tag: u8, amount: u64, decimals: Option<u8>) -> Vec<u8> {
        let mut data = vec![tag];
        data.extend_from_slice(&amount.to_le_bytes());
        data.extend(decimals);
        data
    }

    #[test]
    fn both_programs_transfers_decode_by_their_own_account_order() {
        for program in PROGRAMS {
            let plain = decode(program, vec![0, 2, 3], data(TRANSFER, 7, None));
            assert_eq!(
                plain,
                Some(Intent::TokenTransfer(TokenTransfer {
                    program,
                    mint: None,
                    from: SOURCE,
                    to: DESTINATION,
                    amount: 7,
                }))
            );
            let checked = decode(
                program,
                vec![0, 1, 2, 3],
                data(TRANSFER_CHECKED, 9, Some(6)),
            );
            assert_eq!(
                checked,
                Some(Intent::TokenTransfer(TokenTransfer {
                    program,
                    mint: Some(MINT),
                    from: SOURCE,
                    to: DESTINATION,
                    amount: 9,
                }))
            );
        }
    }

    #[test]
    fn what_isnt_a_whole_transfer_is_ignored() {
        let program = PROGRAMS[0];
        // Other instructions: `Approve` (4) has a transfer's shape.
        assert_eq!(decode(program, vec![0, 2, 3], data(4, 7, None)), None);
        // A transfer with a decimals byte, a checked one without.
        assert_eq!(
            decode(program, vec![0, 2, 3], data(TRANSFER, 7, Some(6))),
            None
        );
        assert_eq!(
            decode(program, vec![0, 1, 2, 3], data(TRANSFER_CHECKED, 7, None)),
            None
        );
        // Short data, too few accounts, an account past the keys.
        assert_eq!(decode(program, vec![0, 2, 3], vec![TRANSFER, 1, 2]), None);
        assert_eq!(decode(program, vec![0], data(TRANSFER, 7, None)), None);
        assert_eq!(
            decode(program, vec![0, 9, 3], data(TRANSFER, 7, None)),
            None
        );
        assert_eq!(decode(program, Vec::new(), Vec::new()), None);
    }
}
