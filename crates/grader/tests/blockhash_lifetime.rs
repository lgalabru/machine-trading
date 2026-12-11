//! A blockhash chosen for a short lifetime (`mtx_core::blockhash`) on a
//! surfnet: a transaction signed on it lands while it's recent, and is
//! refused as `BlockhashNotFound` once a few more blocks are produced.
//!
//! Each transaction produces one block (`BlockProductionMode::Transaction`),
//! so blocks advance exactly as the test sends. A surfnet keeps the 150 most
//! recent blockhashes, its tip's included (its `RecentBlockhashes` sysvar),
//! one block fewer than Agave's processing bank accepts; the exact Agave
//! boundary is tested against Agave's rule in `mtx-core` and `mtx-kit`.
//! This test checks that a near-expiry blockhash is accepted in time and
//! refused after.

use std::collections::BTreeMap;

use solana_keypair::Keypair;
use solana_pubkey::Pubkey;
use solana_signer::Signer;
use solana_transaction::{Hash, Transaction};
use surfpool_sdk::{BlockProductionMode, Surfnet};

/// Blocks produced before choosing: past the 150 a surfnet keeps, so the
/// oldest kept blockhash is known by its height.
const WARMUP_BLOCKS: u64 = 170;
/// What each transfer moves: above a system account's rent-exempt minimum,
/// so every transfer to a new account succeeds.
const TRANSFER_LAMPORTS: u64 = 1_000_000;

/// The `nonce`th transfer: each to a new account, so no two are the same.
fn transfer(payer: &Keypair, nonce: u64, blockhash: Hash) -> Transaction {
    let instruction = solana_system_interface::instruction::transfer(
        &payer.pubkey(),
        &Pubkey::new_unique(),
        TRANSFER_LAMPORTS + nonce,
    );
    Transaction::new_signed_with_payer(&[instruction], Some(&payer.pubkey()), &[payer], blockhash)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_near_expiry_blockhash_lands_in_time_and_is_refused_after() {
    let surfnet = Surfnet::builder()
        .offline(true)
        .block_production_mode(BlockProductionMode::Transaction)
        .start()
        .await
        .unwrap();
    let payer = Keypair::new();
    surfnet
        .cheatcodes()
        .fund_sol(&payer.pubkey(), 1_000_000_000_000)
        .unwrap();
    let rpc = surfnet.rpc_client();
    // The blockhash each block height minted, as the surfnet reports it.
    let mut minted: BTreeMap<u64, Hash> = BTreeMap::new();
    for nonce in 1..=WARMUP_BLOCKS {
        let (hash, last_valid) = rpc
            .get_latest_blockhash_with_commitment(rpc.commitment())
            .unwrap();
        minted.insert(last_valid - 150, hash);
        rpc.send_and_confirm_transaction(&transfer(&payer, nonce, hash))
            .unwrap();
    }
    let (newest, last_valid) = rpc
        .get_latest_blockhash_with_commitment(rpc.commitment())
        .unwrap();
    let tip = last_valid - 150;
    minted.insert(tip, newest);
    // mtx's choice for two blocks: the blockhash 149 behind the tip.
    let height = mtx_core::blockhash::BlockhashLifetime::ExpiresWithin { blocks: 2 }
        .blockhash_height(tip)
        .unwrap();
    assert_eq!(tip - height, 149);
    let near_expiry = minted[&height];
    // In time: it lands.
    rpc.send_and_confirm_transaction(&transfer(&payer, 1_000, near_expiry))
        .expect("a near-expiry blockhash lands while it is recent");
    // Three more blocks later, it can't.
    for nonce in 2_000..2_003 {
        rpc.send_and_confirm_transaction(&transfer(
            &payer,
            nonce,
            rpc.get_latest_blockhash().unwrap(),
        ))
        .unwrap();
    }
    let refused = rpc
        .send_and_confirm_transaction(&transfer(&payer, 3_000, near_expiry))
        .expect_err("an expired blockhash is refused");
    assert!(
        refused.to_string().contains("Blockhash not found")
            || refused.to_string().contains("BlockhashNotFound"),
        "refused as BlockhashNotFound: {refused}"
    );
}
