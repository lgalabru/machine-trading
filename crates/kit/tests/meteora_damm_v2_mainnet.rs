//! Meteora DAMM v2 quotes against mainnet swaps on pools with a Token-2022
//! transfer-fee mint: each case is a pool's accounts read at one slot and
//! the first transaction that landed on the pool after it, a lone swap, so
//! the snapshot's quote at the swap's own slot, epoch and block time must
//! give what the program's `EvtSwap2` reports, to the atom
//! (`fixtures/meteora-damm-v2-token-2022`).
#![cfg(feature = "meteora-damm-v2")]
use std::{collections::HashMap, io::Read};

use base64::Engine as _;
use mtx_kit::protocols::meteora::damm_v2::{
    self as damm, AccountView, Direction, Observation, Snapshot, read,
};
use serde::Deserialize;
use solana_pubkey::Pubkey;

/// Bytes the fixture may decompress to.
const FIXTURE_BYTES_MAX: u64 = 16_000_000;
/// Mainnet's epochs: a fixed 432,000 slots each, with no warm-up.
const MAINNET_SLOTS_PER_EPOCH: u64 = 432_000;
/// `EvtSwap2`'s bytes after its discriminator: the pool, three flags, the
/// parameters (two amounts and a mode), the result (four amounts, a price,
/// four fees), three transfer-fee amounts, the time and both reserves.
const EVENT_BYTES: usize = 180;

#[derive(Deserialize)]
struct Case {
    pool: String,
    swap_slot: u64,
    block_time: u64,
    signature: String,
    /// `EvtSwap2` in hex, after its discriminator.
    event: String,
    accounts: HashMap<String, Account>,
}

#[derive(Deserialize)]
struct Account {
    owner: String,
    data: String,
}

/// The `EvtSwap2` fields a quote is compared with.
#[derive(Debug)]
struct Event {
    a_to_b: bool,
    amount: u64,
    /// 0 exact in, 1 partial fill, 2 exact out.
    swap_mode: u8,
    /// What reached the pool, after the input's transfer fee.
    pool_in: u64,
    amount_left: u64,
    /// What left the vault, before the output's transfer fee.
    pool_out: u64,
    /// What the trader sent and received.
    trader_in: u64,
    trader_out: u64,
}

impl Event {
    fn decode(hex: &str) -> Self {
        let bytes: Vec<u8> = hex
            .as_bytes()
            .chunks_exact(2)
            .map(|b| u8::from_str_radix(std::str::from_utf8(b).unwrap(), 16).unwrap())
            .collect();
        assert_eq!(bytes.len(), EVENT_BYTES, "an EvtSwap2");
        let u64_at = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
        assert!(bytes[32] <= 1, "a trade direction");
        Self {
            a_to_b: bytes[32] == 0,
            amount: u64_at(35),
            swap_mode: bytes[51],
            pool_in: u64_at(52),
            amount_left: u64_at(68),
            pool_out: u64_at(76),
            trader_in: u64_at(132),
            trader_out: u64_at(148),
        }
    }
}

fn cases() -> Vec<Case> {
    let compressed = include_bytes!("fixtures/meteora-damm-v2-token-2022/swaps.json.gz");
    let mut json = String::new();
    flate2::read::GzDecoder::new(&compressed[..])
        .take(FIXTURE_BYTES_MAX)
        .read_to_string(&mut json)
        .unwrap();
    serde_json::from_str(&json).unwrap()
}

fn data(account: &Account) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(&account.data)
        .unwrap()
}

/// The pool's snapshot as read before the swap, at the snapshot's own clock.
fn snapshot(case: &Case) -> Snapshot {
    let address: Pubkey = case.pool.parse().unwrap();
    let account = |key: &Pubkey| &case.accounts[&key.to_string()];
    let pool_data = data(account(&address));
    let pool = damm::Pool::decode(&damm::PROGRAM_ID, &pool_data).unwrap();
    let observed = read::clock(&data(account(&read::CLOCK))).unwrap();
    let owned: Vec<(Pubkey, Pubkey, Vec<u8>)> = pool
        .mints()
        .into_iter()
        .chain(pool.vaults())
        .map(|key| {
            (
                key,
                account(&key).owner.parse().unwrap(),
                data(account(&key)),
            )
        })
        .collect();
    fn view(owned: &(Pubkey, Pubkey, Vec<u8>), slot: u64) -> AccountView<'_> {
        AccountView {
            address: owned.0,
            owner: owned.1,
            data: &owned.2,
            slot,
        }
    }
    Snapshot::validate(
        AccountView {
            address,
            owner: damm::PROGRAM_ID,
            data: &pool_data,
            slot: observed.slot,
        },
        [
            view(&owned[0], observed.slot),
            view(&owned[1], observed.slot),
        ],
        [
            view(&owned[2], observed.slot),
            view(&owned[3], observed.slot),
        ],
        observed,
    )
    .unwrap_or_else(|e| panic!("{}: {e}", case.signature))
}

#[test]
fn quotes_match_mainnet_swaps_on_transfer_fee_pools_to_the_atom() {
    let (mut exact, mut fee_in, mut fee_out, mut fee_swaps) = (0, 0, 0, 0);
    let mut skipped: HashMap<&str, usize> = HashMap::new();
    for case in &cases() {
        let at = &case.signature;
        let event = Event::decode(&case.event);
        // A partial fill that filled is an exact-in swap; exact-out swaps on
        // a charging mint are refused, so they are counted, not quoted.
        if event.swap_mode == 2 {
            *skipped.entry("exact out").or_default() += 1;
            continue;
        }
        if event.amount_left != 0 {
            *skipped.entry("a partial fill").or_default() += 1;
            continue;
        }
        let snapshot = snapshot(case);
        let direction = if event.a_to_b {
            Direction::AToB
        } else {
            Direction::BToA
        };
        let now = Observation {
            slot: case.swap_slot,
            epoch: case.swap_slot / MAINNET_SLOTS_PER_EPOCH,
            timestamp_s: case.block_time,
        };
        assert_eq!(
            event.trader_in, event.amount,
            "{at}: the event's gross input"
        );
        let swap = snapshot
            .swap_exact_in(direction, event.amount, now)
            .unwrap_or_else(|e| panic!("{at}: {e}"));
        assert_eq!(
            (swap.quote.amount_in, swap.quote.amount_out),
            (event.pool_in, event.pool_out),
            "{at}: the pool's side"
        );
        assert_eq!(swap.amount_out, event.trader_out, "{at}: received");
        exact += 1;
        fee_in += usize::from(event.pool_in < event.trader_in);
        fee_out += usize::from(event.trader_out < event.pool_out);
        fee_swaps +=
            usize::from(event.pool_in < event.trader_in || event.trader_out < event.pool_out);
    }
    println!(
        "{exact} exact, {fee_swaps} paying a transfer fee ({fee_in} on the input, {fee_out} on the output); skipped {skipped:?}"
    );
    assert!(fee_swaps >= 20, "Token-2022 transfer-fee swaps");
    assert!(fee_in >= 5 && fee_out >= 5, "transfer fees on both sides");
}
