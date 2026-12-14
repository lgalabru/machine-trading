//! The reference's whole step against a fake chain: a lending session built
//! with the kit's `lending::fake`, and, where it sells, the kit's mainnet
//! SOL/USDC Whirlpool fixture, read and quoted by the kit's pool watch.

use std::io::Read as _;

use base64::Engine;
use mtx_bot_liquidation_flash::{
    Reference,
    liquidator::{Inputs, POOLS, RESERVES},
};
use mtx_kit::{
    decide::{
        Address, ChainAccount, Clock, FakeHost, Intent, Intents, Line, Reader, Scale, Session,
        Side, Size, Snapshot, Strategy, Unresolved, VenueId, VenueInfo, VenueKind, VenueView,
        Watch, Window,
        watch::lending::{self, fake},
    },
    serde_json,
};

const MARKET: Address = Address([30; 32]);
const SOL_RESERVE: Address = Address([31; 32]);
const USDC_RESERVE: Address = Address([32; 32]);
const PRICES: Address = Address([33; 32]);
const MAPPINGS: Address = Address([34; 32]);
const AUTHORITY: Address = Address([40; 32]);
const BORROWER: Address = Address([51; 32]);
/// Pool addresses no account is at.
const NO_POOL: Address = Address([37; 32]);
const NO_RAYDIUM_POOL: Address = Address([38; 32]);
const ENTRY: u16 = 7;
const TOKENKEG: &str = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";
const SOL_MINT: &str = "So11111111111111111111111111111111111111112";
const USDC_MINT: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
/// The kit's checked-in fixture of a mainnet Whirlpool and its accounts.
const FIXTURE: &str =
    "../../../../crates/kit/tests/fixtures/orca-whirlpool-sol-usdc/accounts.json.gz";
/// A plausible time for the fixture's static fee.
const TIMESTAMP_S: i64 = 1_763_700_000;

fn key(text: &str) -> Address {
    Address::from_base58(text).expect("a base58 address")
}

fn venue(index: usize, name: &str, kind: VenueKind, address: Option<Address>) -> VenueInfo {
    let id = VenueId::new(index).expect("a venue");
    let symbol = name.split(':').nth(2).unwrap_or_default().into();
    VenueInfo {
        id,
        name: name.into(),
        kind,
        symbol,
        address,
        tradable: true,
        scale: Scale::POOL,
        cap: Size::MAX,
        start_mark: None,
        start_oracle: None,
    }
}

/// SOL's and USDC's reserves, Orca's pool at `pool`, and Raydium's where
/// no account is: every market the reference names.
fn session(pool: Address) -> Session {
    fake::session(
        vec![
            venue(0, RESERVES[0], VenueKind::Lending, Some(SOL_RESERVE)),
            venue(1, RESERVES[1], VenueKind::Lending, Some(USDC_RESERVE)),
            venue(2, POOLS[0], VenueKind::Pool, Some(pool)),
            venue(3, POOLS[1], VenueKind::Pool, Some(NO_RAYDIUM_POOL)),
        ],
        Some(AUTHORITY),
    )
}

/// A lending session at $70 a SOL by Scope and `upstream_usd` upstream,
/// with one borrower's obligation (`collateral_lamports` of SOL against
/// $1,000 of USDC, at a 75% threshold) and the bot's own, which it never
/// liquidates. No pool: [`with_pool`] adds one.
fn chain(upstream_usd: u64, collateral_lamports: u64) -> FakeHost {
    let mut host = FakeHost {
        slot: 100,
        ..FakeHost::default()
    };
    let sol = fake::ReserveSpec {
        market: MARKET,
        mint: key(SOL_MINT),
        decimals: 9,
        price_sf: 70u128 << lending::SF_BITS,
        available_atoms: 1_000_000_000_000,
        borrowed_sf: 0,
        collateral_supply: 1_000_000_000_000,
        liquidation_threshold_pct: 75,
        borrow_factor_pct: 100,
        min_liquidation_bonus_bps: 500,
        protocol_liquidation_fee_pct: 50,
        scope: Some((PRICES, ENTRY)),
    };
    let usdc = fake::ReserveSpec {
        mint: Address([36; 32]),
        decimals: 6,
        price_sf: 1u128 << lending::SF_BITS,
        scope: None,
        ..sol
    };
    host.accounts.insert(SOL_RESERVE, fake::reserve(&sol));
    host.accounts.insert(USDC_RESERVE, fake::reserve(&usdc));
    host.accounts
        .insert(MARKET, fake::market(20, 2, 500_000, &[]));
    let scope = lending::ScopeValue {
        value: 7_000_000_000,
        exponent: 8,
    };
    host.accounts
        .insert(PRICES, fake::scope_prices(MAPPINGS, &[(ENTRY, scope, 99)]));
    let pushed = lending::ScopeValue {
        value: upstream_usd * 100_000_000,
        exponent: 8,
    };
    host.accounts
        .insert(MAPPINGS, fake::scope_mappings(&[(ENTRY, pushed)]));
    let debt = (1_000u128 * 1_000_000) << lending::SF_BITS;
    let borrower = fake::obligation(
        MARKET,
        Address([41; 32]),
        0,
        &[(SOL_RESERVE, collateral_lamports)],
        &[(USDC_RESERVE, debt)],
    );
    let own = fake::obligation(
        MARKET,
        AUTHORITY,
        0,
        &[(SOL_RESERVE, 1)],
        &[(USDC_RESERVE, debt)],
    );
    host.programs.push((
        lending::obligations_query(MARKET),
        vec![(BORROWER, borrower), (Address([52; 32]), own)],
    ));
    host
}

/// The fixture's pool, and its accounts with the clock and the two mints
/// the fixture lacks, added to `host`.
fn with_pool(host: &mut FakeHost) -> Address {
    let path = format!("{}/{FIXTURE}", env!("CARGO_MANIFEST_DIR"));
    let compressed = std::fs::read(path).expect("the kit's fixture is checked in");
    let mut text = String::new();
    flate2::read::GzDecoder::new(&compressed[..])
        .read_to_string(&mut text)
        .expect("gzipped JSON");
    let json: serde_json::Value = serde_json::from_str(&text).expect("JSON");
    let entry = if json.is_array() { &json[0] } else { &json };
    for (address, account) in entry["accounts"].as_object().expect("accounts by address") {
        let data = base64::engine::general_purpose::STANDARD
            .decode(account["data"].as_str().expect("data"))
            .expect("base64");
        host.accounts.insert(
            key(address),
            ChainAccount {
                owner: key(account["owner"].as_str().expect("an owner")),
                data,
            },
        );
    }
    let mint = |decimals: u8| {
        let mut data = vec![0u8; 82];
        data[36..44].copy_from_slice(&1_000_000_000_000u64.to_le_bytes());
        data[44] = decimals;
        data[45] = 1;
        ChainAccount {
            owner: key(TOKENKEG),
            data,
        }
    };
    host.accounts.insert(key(SOL_MINT), mint(9));
    host.accounts.insert(key(USDC_MINT), mint(6));
    let mut clock = vec![0u8; 40];
    clock[0..8].copy_from_slice(&host.slot.to_le_bytes());
    clock[32..40].copy_from_slice(&TIMESTAMP_S.to_le_bytes());
    host.accounts.insert(
        Address::CLOCK,
        ChainAccount {
            owner: key("Sysvar1111111111111111111111111111111111111"),
            data: clock,
        },
    );
    key(entry["pool"].as_str().expect("the pool"))
}

/// One step of the reference against `host`, with the pool at `pool`: its
/// intents' lines.
fn step(host: &mut FakeHost, pool: Address) -> Vec<Line> {
    let mut strategy = Reference::default();
    let session = session(pool);
    let sources = strategy
        .start(&session)
        .expect("the session has every market the reference names");
    let slot = host.slot;
    let view = |index| VenueView {
        id: VenueId::new(index).expect("a venue"),
        best_bid: None,
        best_ask: None,
        depth: None,
        position: None,
        cap: Size::MAX,
        orders: Window::new(),
        liquidity: Window::new(),
        lending: None,
        pool_units: true,
        scale: Scale::POOL,
    };
    let snapshot = Snapshot {
        clock: Clock {
            step: 3,
            steps_left: 10,
            slot,
        },
        venues: Window::of([view(0), view(1), view(2), view(3)]),
        ..Snapshot::default()
    };
    let now = snapshot.now();
    let mut reader = Reader::new(host, &session, slot);
    let watched =
        <Inputs as Watch>::read(&sources, &mut reader).expect("a watches! struct always reads");
    drop(reader);
    let mut intents = Intents::for_snapshot(&snapshot);
    strategy.step(&now, &watched, &mut intents);
    assert!(strategy.holds());
    intents.lines().collect()
}

#[test]
fn an_obligation_under_water_upstream_is_liquidated_in_one_group() {
    // 20 SOL at $60 upstream: $900 of limit against $1,000 of debt.
    let mut host = chain(60, 20_000_000_000);
    let pool = with_pool(&mut host);
    let lines = step(&mut host, pool);
    let intents: Vec<Intent> = lines.iter().map(|line| line.intent).collect();
    assert!(
        matches!(intents[0], Intent::PushPrice),
        "Scope at $70 still reads it healthy: push"
    );
    assert!(matches!(intents[1], Intent::Flash { .. }));
    let Intent::Liquidate {
        obligation, repay, ..
    } = intents[2]
    else {
        panic!("a liquidation: {intents:?}")
    };
    assert_eq!(obligation, BORROWER, "never its own obligation");
    // 20% of $1,000, less the margin: $199.80 in billionths.
    assert_eq!(repay.get(), 199_800_000_000);
    let Intent::Swap {
        side: Side::Ask,
        limit,
        ..
    } = intents[3]
    else {
        panic!("a sale: {intents:?}")
    };
    assert!(limit.get() > 0, "a sale at no less than the quote's price");
    let atomic: Vec<Option<u32>> = lines
        .iter()
        .map(|line| line.options.tx.and_then(|tx| tx.atomic))
        .collect();
    assert!(
        atomic.iter().all(|id| *id == atomic[0] && id.is_some()),
        "one group"
    );
}

#[test]
fn a_healthy_obligation_is_left_alone() {
    // 20 SOL at $80: $1,200 of limit against $1,000.
    let mut host = chain(80, 20_000_000_000);
    let pool = with_pool(&mut host);
    assert!(step(&mut host, pool).is_empty());
}

#[test]
fn a_session_without_an_upstream_does_nothing() {
    let mut host = chain(60, 20_000_000_000);
    let pool = with_pool(&mut host);
    host.accounts.remove(&MAPPINGS);
    assert!(step(&mut host, pool).is_empty());
}

#[test]
fn without_a_pool_that_quotes_there_is_no_sale_and_no_group() {
    // Under water, but no pool reads: nothing to sell the SOL through.
    let mut host = chain(60, 20_000_000_000);
    assert!(step(&mut host, NO_POOL).is_empty());
}

#[test]
fn a_session_without_a_market_it_names_is_refused() {
    let mut session = session(NO_POOL);
    session.venues.truncate(3);
    assert_eq!(
        Reference::default().start(&session).err(),
        Some(Unresolved::NotInUniverse(POOLS[1].into()))
    );
}
