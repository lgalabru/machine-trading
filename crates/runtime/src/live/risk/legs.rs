//! What a send was for: the swaps the host built and quoted (its round-trip
//! guard, its reactive desk), staged per wallet before they are sent and
//! attached to the execution record when a transaction carrying exactly
//! those swaps is admitted.
//!
//! The signed transaction alone can't say this: its pool and mint accounts
//! often sit in address lookup tables, and its amounts are the quote's, not
//! the instruction's thresholds. Matching on each swap's program and data
//! ties the staged description to the transaction without trusting it: a
//! transaction that doesn't carry every staged swap gets no legs.
use mtx_core::execution::{LEGS_MAX, Leg, validate_legs};
use solana_pubkey::Pubkey;
use solana_transaction::{Instruction, versioned::VersionedTransaction};

use super::Authority;

/// Swaps staged for one wallet: each one's program and data, beside the leg
/// it makes.
pub(super) struct Staged {
    swaps: Vec<(Pubkey, Vec<u8>)>,
    legs: Vec<Leg>,
}

impl Authority {
    /// Stage the legs `swaps` make, for the next send from `wallet` that
    /// carries them all. Replaces what was staged for the wallet.
    pub fn stage_legs(
        &mut self,
        wallet: Pubkey,
        swaps: &[Instruction],
        legs: Vec<Leg>,
    ) -> Result<(), String> {
        if swaps.len() != legs.len() || swaps.is_empty() {
            return Err("each staged swap describes one leg".into());
        }
        validate_legs(&legs)?;
        if self.staged_legs.len() >= super::SCOPES_MAX && !self.staged_legs.contains_key(&wallet) {
            return Err("staged legs capacity exceeded".into());
        }
        let swaps = swaps
            .iter()
            .map(|swap| (swap.program_id, swap.data.clone()))
            .collect();
        self.staged_legs.insert(wallet, Staged { swaps, legs });
        assert!(self.staged_legs.len() <= super::SCOPES_MAX);
        Ok(())
    }

    /// The legs staged for `wallet` if `transaction` carries every staged
    /// swap; none otherwise. Either way the staging is spent.
    pub(super) fn take_legs(
        &mut self,
        wallet: Pubkey,
        transaction: &VersionedTransaction,
    ) -> Vec<Leg> {
        let Some(staged) = self.staged_legs.remove(&wallet) else {
            return vec![];
        };
        assert!(staged.legs.len() <= LEGS_MAX && staged.legs.len() == staged.swaps.len());
        let carries = |(program, data): &(Pubkey, Vec<u8>)| {
            transaction.message.instructions().iter().any(|compiled| {
                compiled.data == *data
                    && transaction
                        .message
                        .static_account_keys()
                        .get(usize::from(compiled.program_id_index))
                        == Some(program)
            })
        };
        if staged.swaps.iter().all(carries) {
            staged.legs
        } else {
            vec![]
        }
    }
}

#[cfg(test)]
mod tests {
    use mtx_core::{execution::Mode, failure::Protocol};
    use solana_transaction::{AccountMeta, Hash, Message, Signature, Transaction};

    use super::*;

    fn leg(input: u64) -> Leg {
        Leg {
            protocol: Protocol::OrcaWhirlpool,
            pool: Pubkey::new_unique().to_string(),
            input_mint: Pubkey::new_unique().to_string(),
            output_mint: Pubkey::new_unique().to_string(),
            mode: Mode::ExactIn,
            input_units: input,
            output_units: 7,
            input_decimals: Some(9),
            output_decimals: Some(6),
        }
    }
    fn swap(program: Pubkey, data: &[u8]) -> Instruction {
        Instruction {
            program_id: program,
            accounts: vec![AccountMeta::new(Pubkey::new_unique(), false)],
            data: data.to_vec(),
        }
    }
    fn transaction(wallet: &Pubkey, swaps: &[Instruction]) -> VersionedTransaction {
        let message = Message::new_with_blockhash(swaps, Some(wallet), &Hash::default());
        VersionedTransaction::from(Transaction::new_unsigned(message))
    }

    #[test]
    fn a_send_carrying_the_staged_swaps_takes_their_legs_once() {
        let shared = Authority::open(super::super::tests::config()).unwrap();
        let mut authority = shared.lock().unwrap();
        let (wallet, program) = (Pubkey::new_unique(), Pubkey::new_unique());
        let swaps = [swap(program, &[1, 2]), swap(program, &[3, 4])];
        let legs = vec![leg(5), leg(6)];
        authority.stage_legs(wallet, &swaps, legs.clone()).unwrap();
        let sent = transaction(&wallet, &swaps);
        assert_eq!(authority.take_legs(wallet, &sent), legs);
        assert!(
            authority.take_legs(wallet, &sent).is_empty(),
            "spent once taken"
        );
        // A v1 send, as the kit builds them, carries its swaps the same way.
        authority.stage_legs(wallet, &swaps, legs.clone()).unwrap();
        let plan = mtx_kit::chain::TransactionPlan::from_group(
            &mtx_kit::chain::InstructionGroup::new("swaps", swaps.to_vec()),
            200_000,
        )
        .with_compute_unit_price(1_000);
        let v1 = plan.versioned(&wallet, Hash::default()).unwrap();
        assert!(matches!(
            v1.message,
            solana_transaction::VersionedMessage::V1(_)
        ));
        assert_eq!(authority.take_legs(wallet, &v1), legs);
    }

    #[test]
    fn a_send_missing_or_altering_a_staged_swap_takes_no_legs() {
        let shared = Authority::open(super::super::tests::config()).unwrap();
        let mut authority = shared.lock().unwrap();
        let (wallet, program) = (Pubkey::new_unique(), Pubkey::new_unique());
        let swaps = [swap(program, &[1, 2]), swap(program, &[3, 4])];
        for sent in [
            vec![swaps[0].clone()],
            vec![swaps[0].clone(), swap(program, &[3, 5])],
            vec![swaps[0].clone(), swap(Pubkey::new_unique(), &[3, 4])],
        ] {
            authority
                .stage_legs(wallet, &swaps, vec![leg(5), leg(6)])
                .unwrap();
            assert!(
                authority
                    .take_legs(wallet, &transaction(&wallet, &sent))
                    .is_empty()
            );
        }
        assert!(
            authority
                .take_legs(Pubkey::new_unique(), &transaction(&wallet, &swaps))
                .is_empty()
        );
    }

    #[test]
    fn staging_refuses_mismatched_invalid_or_too_many_legs() {
        let shared = Authority::open(super::super::tests::config()).unwrap();
        let mut authority = shared.lock().unwrap();
        let (wallet, program) = (Pubkey::new_unique(), Pubkey::new_unique());
        let one = [swap(program, &[1])];
        assert!(authority.stage_legs(wallet, &one, vec![]).is_err());
        assert!(
            authority
                .stage_legs(wallet, &one, vec![leg(1), leg(2)])
                .is_err()
        );
        assert!(
            authority.stage_legs(wallet, &one, vec![leg(0)]).is_err(),
            "zero input"
        );
        let many: Vec<_> = (0..=LEGS_MAX as u8).map(|i| swap(program, &[i])).collect();
        let legs = (1..=many.len() as u64).map(leg).collect();
        assert!(authority.stage_legs(wallet, &many, legs).is_err());
        assert!(authority.staged_legs.is_empty());
    }

    #[test]
    fn admitted_legs_reach_the_execution_record_and_survive_restart() {
        let config = super::super::tests::config();
        let sent = Signature::from([9_u8; 64]);
        let legs = vec![leg(5), leg(6)];
        {
            let shared = Authority::open(config.clone()).unwrap();
            let identity = super::super::TransactionIdentity {
                legs: legs.clone(),
                ..super::super::TransactionIdentity::from([1; 32])
            };
            shared
                .lock()
                .unwrap()
                .reserve("first", &Pubkey::default(), sent, identity, 7, 100)
                .unwrap();
        }
        let shared = Authority::open(config).unwrap();
        let page = shared.lock().unwrap().executions(0, 64).unwrap();
        let record = page
            .records
            .iter()
            .find(|record| record.signature == sent.to_string())
            .unwrap();
        assert_eq!(record.legs, legs, "replayed from the journal as admitted");
    }
}
