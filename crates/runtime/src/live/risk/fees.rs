//! Local fee calculation for supported legacy/v0/v1 messages and a quoted
//! blockhash. A v1 message states its priority fee in lamports in its config
//! and ignores ComputeBudget instructions (SIMD-0385).
use solana_pubkey::{Pubkey, pubkey};
use solana_transaction::versioned::VersionedTransaction;

const COMPUTE: Pubkey = pubkey!("ComputeBudget111111111111111111111111111111");
const PRECOMPILES: [Pubkey; 3] = [
    pubkey!("Ed25519SigVerify111111111111111111111111111"),
    pubkey!("KeccakSecp256k11111111111111111111111111111"),
    pubkey!("Secp256r1SigVerify1111111111111111111111111"),
];
/// Protocol CU ceiling. Unknown fee shapes require a new reviewed implementation.
const COMPUTE_UNITS_MAX: u32 = 1_400_000;
const MICROLAMPORTS_PER_LAMPORT: u128 = 1_000_000;

pub(super) fn calculate(
    transaction: &VersionedTransaction,
    base_fee: u64,
) -> Result<u64, &'static str> {
    let message = &transaction.message;
    let keys = message.static_account_keys();
    if let solana_transaction::VersionedMessage::V1(v1) = message {
        return v1_fee(v1, keys, base_fee);
    }
    let mut limit = None;
    let mut price = 0_u64;
    let mut seen = 0_u8;
    for instruction in message.instructions() {
        let program = keys
            .get(instruction.program_id_index as usize)
            .ok_or("unresolved fee program")?;
        if PRECOMPILES.contains(program) {
            return Err("precompile fee shape unsupported");
        }
        if *program == Pubkey::default() && instruction.data.get(..4) == Some(&[4, 0, 0, 0]) {
            return Err("durable nonce fee shape unsupported");
        }
        if *program == COMPUTE {
            let data = instruction.data.as_slice();
            let tag = *data.first().ok_or("empty compute instruction")?;
            if !(1..=4).contains(&tag) {
                return Err("unknown compute instruction");
            }
            let mask = 1_u8 << tag;
            if seen & mask != 0 {
                return Err("duplicate compute instruction");
            }
            seen |= mask;
            let expected = if tag == 3 { 9 } else { 5 };
            if data.len() != expected {
                return Err("invalid compute instruction length");
            }
            match tag {
                2 => {
                    limit = Some(u32::from_le_bytes(
                        data[1..5].try_into().expect("validated size"),
                    ));
                }
                3 => {
                    price = u64::from_le_bytes(data[1..9].try_into().expect("validated size"));
                }
                1 | 4 => {} // Heap and loaded-data requests do not change this fee formula.
                _ => unreachable!("validated compute instruction tag"),
            }
        }
    }
    let units = limit.unwrap_or(0);
    if units > COMPUTE_UNITS_MAX {
        return Err("compute unit ceiling exceeded");
    }
    if price > 0 && units == 0 {
        return Err("priced compute requires explicit nonzero limit");
    }
    let priority = (u128::from(price) * u128::from(units)).div_ceil(MICROLAMPORTS_PER_LAMPORT);
    let signatures = u64::from(message.header().num_required_signatures);
    let priority = u64::try_from(priority).map_err(|_| "priority fee overflow")?;
    base_fee
        .checked_mul(signatures)
        .and_then(|base| base.checked_add(priority))
        .ok_or("total fee overflow")
}

/// A v1 message's fee: the base fee per signature and the priority fee its
/// config states. Its ComputeBudget instructions configure nothing.
fn v1_fee(
    message: &solana_message::v1::Message,
    keys: &[Pubkey],
    base_fee: u64,
) -> Result<u64, &'static str> {
    for instruction in &message.instructions {
        let program = keys
            .get(usize::from(instruction.program_id_index))
            .ok_or("unresolved fee program")?;
        if PRECOMPILES.contains(program) {
            return Err("precompile fee shape unsupported");
        }
        if *program == Pubkey::default() && instruction.data.get(..4) == Some(&[4, 0, 0, 0]) {
            return Err("durable nonce fee shape unsupported");
        }
    }
    if message.config.compute_unit_limit.unwrap_or(0) > COMPUTE_UNITS_MAX {
        return Err("compute unit ceiling exceeded");
    }
    let priority = message.config.priority_fee.unwrap_or(0);
    let signatures = u64::from(message.header.num_required_signatures);
    base_fee
        .checked_mul(signatures)
        .and_then(|base| base.checked_add(priority))
        .ok_or("total fee overflow")
}

#[cfg(test)]
mod tests {
    use solana_transaction::{Instruction, Message};

    use super::*;

    fn transaction(instructions: Vec<Instruction>) -> VersionedTransaction {
        VersionedTransaction {
            signatures: vec![],
            message: solana_transaction::VersionedMessage::Legacy(Message::new(
                &instructions,
                Some(&Pubkey::new_unique()),
            )),
        }
    }
    fn compute(tag: u8, bytes: &[u8]) -> Instruction {
        let mut data = vec![tag];
        data.extend_from_slice(bytes);
        Instruction {
            program_id: COMPUTE,
            accounts: vec![],
            data,
        }
    }
    #[test]
    fn exact_integer_fee_rounding_and_boundaries() {
        let tx = transaction(vec![
            compute(2, &1_u32.to_le_bytes()),
            compute(3, &1_u64.to_le_bytes()),
        ]);
        assert_eq!(calculate(&tx, 5000), Ok(5001));
        assert!(calculate(&tx, u64::MAX).is_err());
        assert!(calculate(&transaction(vec![compute(3, &1_u64.to_le_bytes())]), 5000).is_err());
        assert!(
            calculate(
                &transaction(vec![compute(2, &(COMPUTE_UNITS_MAX + 1).to_le_bytes())]),
                5000
            )
            .is_err()
        );
    }
    /// A v1 fee is the base fee and the config's priority fee: its
    /// ComputeBudget instructions configure nothing (SIMD-0385).
    #[test]
    fn a_v1_fee_is_its_config_s() {
        let payer = Pubkey::new_unique();
        let plan = mtx_kit::chain::TransactionPlan::from_group(
            &mtx_kit::chain::InstructionGroup::new(
                "v1",
                vec![compute(3, &1_000_000_u64.to_le_bytes())],
            ),
            200_000,
        )
        .with_compute_unit_price(5_000);
        let tx = plan
            .versioned(&payer, solana_transaction::Hash::default())
            .unwrap();
        // 5,000 µ-lamports over 200,000 units: 1,000 lamports; the stray
        // price instruction asks for nothing.
        assert_eq!(calculate(&tx, 5_000), Ok(6_000));
        assert!(calculate(&tx, u64::MAX).is_err());
        let mut over = plan.clone();
        over.compute_unit_limit = COMPUTE_UNITS_MAX + 1;
        let tx = over
            .versioned(&payer, solana_transaction::Hash::default())
            .unwrap();
        assert!(calculate(&tx, 5_000).is_err());
    }
    #[test]
    fn unknown_and_duplicate_fee_inputs_are_refused() {
        for instructions in [
            vec![
                compute(2, &1_u32.to_le_bytes()),
                compute(2, &1_u32.to_le_bytes()),
            ],
            vec![compute(0, &[])],
            vec![compute(3, &[1])],
            vec![Instruction {
                program_id: PRECOMPILES[0],
                accounts: vec![],
                data: vec![1],
            }],
            vec![Instruction {
                program_id: Pubkey::default(),
                accounts: vec![],
                data: vec![4, 0, 0, 0],
            }],
        ] {
            assert!(calculate(&transaction(instructions), 5000).is_err());
        }
    }
}
