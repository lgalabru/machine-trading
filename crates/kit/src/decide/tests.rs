use super::*;
use crate::Intent;

fn lots(count: u64) -> Lots {
    Lots::new(count).unwrap()
}

fn ticks(count: u64) -> Ticks {
    Ticks::new(count).unwrap()
}

fn venue(index: usize) -> VenueId {
    VenueId::new(index).unwrap()
}

fn market(cap: u64, position: i64, resting_bids: u64, resting_asks: u64) -> Market {
    Market {
        prices: Prices {
            mark: ticks(10_000),
            ..Prices::default()
        },
        account: Account {
            position: SignedLots::new(position).unwrap(),
            resting_bids: lots(resting_bids),
            resting_asks: lots(resting_asks),
            ..Account::default()
        },
        limits: Limits {
            cap: lots(cap),
            ..Limits::default()
        },
        ..Market::default()
    }
}

/// A market with a pool at venue 1, capped at `cap`, holding `position`.
fn with_pool(mut market: Market, cap: u64, position: i64) -> Market {
    market.venues = Window::of([VenueView {
        id: venue(1),
        best_bid: Some(ticks(149)),
        best_ask: Some(ticks(151)),
        depth: None,
        position: Some(SignedLots::new(position).unwrap()),
        cap: lots(cap),
        orders: Window::new(),
        liquidity: Window::new(),
        lending: None,
        pool_units: true,
    }]);
    market
}

#[test]
fn a_take_is_cut_to_the_cap_counting_what_rests() {
    let mut sheet = Sheet::for_market(&market(100, 60, 30, 0));
    assert_eq!(sheet.buy(lots(50), ticks(1)), Ok(lots(10)));
    assert_eq!(sheet.buy(lots(1), ticks(1)), Err(Refusal::NoRoom));
    assert_eq!(
        sheet.sell(lots(500), ticks(1)),
        Ok(lots(170)),
        "from 70 long to 100 short"
    );
    assert_eq!(sheet.len(), 2, "a refusal adds no line");
}

#[test]
fn the_float_counterexample_is_exact() {
    // RFD 0009: a target of 1.662 under a cap of 1.662 sent 1.6620000000000001.
    // In thousandths it is 1,662 lots of 1,662.
    let mut sheet = Sheet::for_market(&market(1_662, 0, 0, 0));
    assert_eq!(
        sheet.target(SignedLots::new(1_662).unwrap(), Pace::default()),
        Ok(lots(1_662))
    );
    assert_eq!(sheet.worst_long(VenueId::OWN), Some(1_662));
}

#[test]
fn a_reduce_only_take_stops_at_flat() {
    let mut sheet = Sheet::for_market(&market(100, 60, 0, 20));
    // 60 long with 20 resting to sell: at most 40 more can be sold before flat.
    assert_eq!(sheet.reduce(Side::Ask, lots(100), ticks(1)), Ok(lots(40)));
    assert_eq!(
        sheet.reduce(Side::Ask, lots(1), ticks(1)),
        Err(Refusal::NoRoom)
    );
    assert_eq!(
        sheet.reduce(Side::Bid, lots(1), ticks(1)),
        Err(Refusal::NoRoom),
        "a long doesn't reduce by buying"
    );
}

#[test]
fn a_quote_cancels_first_and_cuts_each_side() {
    let mut sheet = Sheet::for_market(&market(100, 90, 50, 50));
    // Resting orders are cancelled: 10 left to buy, 190 to sell.
    assert_eq!(
        sheet.quote(ticks(99), ticks(101), lots(20)),
        Ok((lots(10), lots(20)))
    );
    let lines: Vec<Line> = sheet.lines().collect();
    assert_eq!(lines[0].order, Order::CancelAll);
    assert_eq!(
        lines[1].order,
        Order::Rest {
            side: Side::Bid,
            price: ticks(99),
            size: lots(10)
        }
    );
    assert_eq!(lines[1].options.time_in_force, TimeInForce::PostOnly);
    assert_eq!(
        sheet.quote(ticks(101), ticks(101), lots(1)),
        Err(Refusal::Crossed)
    );
}

#[test]
fn a_full_sheet_refuses_and_stays_as_it_was() {
    let mut sheet = Sheet::for_market(&market(1_000, 0, 0, 0));
    for _ in 0..LINES_MAX {
        sheet.bid(ticks(1), lots(1)).unwrap();
    }
    let before = sheet;
    assert_eq!(sheet.bid(ticks(1), lots(1)), Err(Refusal::Full));
    assert_eq!(sheet.cancel_all(), Err(Refusal::Full));
    assert_eq!(sheet, before);
}

#[test]
fn zero_sizes_prices_and_unknown_venues_are_refused() {
    let mut sheet = Sheet::for_market(&market(100, 0, 0, 0));
    assert_eq!(sheet.buy(Lots::ZERO, ticks(1)), Err(Refusal::ZeroSize));
    assert_eq!(sheet.buy(lots(1), Ticks::ZERO), Err(Refusal::ZeroPrice));
    assert_eq!(sheet.bid(Ticks::ZERO, lots(1)), Err(Refusal::ZeroPrice));
    assert_eq!(
        sheet.on(venue(3)).buy(lots(1), ticks(1)),
        Err(Refusal::UnknownVenue)
    );
    assert_eq!(sheet.on(venue(3)).deposit(None), Err(Refusal::UnknownVenue));
    assert!(sheet.is_empty());
}

#[test]
fn a_target_is_paced_sliced_banded_and_never_passes_itself() {
    let mut sheet = Sheet::for_market(&market(1_000, 100, 0, 0));
    let pace = Pace {
        per_step_max: lots(30),
        min_trade: lots(5),
        slippage: Bps::of(50),
        slice: Some(lots(12)),
        participation: None,
    };
    assert_eq!(
        sheet.target(SignedLots::new(-500).unwrap(), pace),
        Ok(lots(30))
    );
    let sizes: Vec<Order> = sheet.lines().map(|line| line.order).collect();
    let take = |size| Order::Take {
        side: Side::Ask,
        size: lots(size),
        limit: ticks(9_950),
    };
    assert_eq!(
        sizes,
        vec![take(12), take(12), take(6)],
        "30 in slices of 12, at the mark less 0.5%"
    );
    assert_eq!(
        sheet.target(SignedLots::new(72).unwrap(), pace),
        Err(Refusal::AtTarget),
        "2 lots short of it"
    );
    assert_eq!(
        sheet.target(
            SignedLots::new(80).unwrap(),
            Pace {
                slice: None,
                ..pace
            }
        ),
        Ok(lots(10)),
        "to 80, not past it"
    );
}

#[test]
fn a_target_takes_its_share_of_the_tape() {
    let mut market = market(1_000, 0, 0, 0);
    let trade = |size| Trade {
        venue: VenueId::OWN,
        slot: 1,
        taker_side: Side::Bid,
        price: ticks(10_000),
        size: lots(size),
        own: None,
    };
    market.tape = Window::of([trade(300), trade(100)]);
    let pace = Pace {
        participation: Some(Bps::of(2_500)),
        ..Pace::default()
    };
    let mut sheet = Sheet::for_market(&market);
    assert_eq!(
        sheet.target(SignedLots::new(500).unwrap(), pace),
        Ok(lots(100)),
        "a quarter of 400 traded"
    );
    let quiet = Sheet::for_market(&self::market(1_000, 0, 0, 0))
        .target(SignedLots::new(500).unwrap(), pace);
    assert_eq!(quiet, Err(Refusal::NoRoom), "no volume, no share");
}

#[test]
fn each_venue_counts_against_its_own_cap() {
    let mut sheet = Sheet::for_market(&with_pool(market(100, 0, 0, 0), 2_000, 500));
    let pool = venue(1);
    assert_eq!(
        sheet
            .on(pool)
            .swap(Side::Bid, SwapAmount::Base(lots(5_000)), ticks(151)),
        Ok(lots(1_500))
    );
    assert_eq!(
        sheet.buy(lots(100), ticks(1)),
        Ok(lots(100)),
        "the own market's room is its own"
    );
    // 300 quote atoms at one tick is 300 billion lots: past the pool's room, cut in proportion.
    assert_eq!(
        sheet.on(pool).swap(
            Side::Ask,
            SwapAmount::Quote(QuoteAtoms::new(300).unwrap()),
            ticks(1)
        ),
        Ok(lots(4_000))
    );
    let last = sheet.lines().last().unwrap();
    assert_eq!(
        last.order,
        Order::Swap {
            side: Side::Ask,
            amount: SwapAmount::Quote(QuoteAtoms::new(0).unwrap()),
            limit: ticks(1)
        }
    );
}

#[test]
fn an_atomic_group_lands_whole_or_leaves_the_sheet_as_it_was() {
    let market = with_pool(market(100, 0, 0, 0), 2_000, 0);
    let pool = venue(1);
    let mut sheet = Sheet::for_market(&market);
    sheet.buy(lots(10), ticks(1)).unwrap();
    let before = sheet;
    let refused = sheet.atomic(None, |route| {
        route.on(pool).flash(lots(1_000))?;
        route
            .on(pool)
            .swap(Side::Ask, SwapAmount::Base(lots(1_000)), ticks(150))?;
        // Past the cap: a route needs exact amounts, so the group goes.
        route
            .on(pool)
            .swap(Side::Ask, SwapAmount::Base(lots(5_000)), ticks(150))?;
        Ok(())
    });
    assert_eq!(refused, Err(Refusal::WouldCut));
    assert_eq!(sheet, before);

    let tx = TxOptions {
        tip: Some(5_000),
        ..TxOptions::default()
    };
    sheet
        .atomic(Some(tx), |route| {
            route.on(pool).flash(lots(1_000))?;
            route
                .on(pool)
                .swap(Side::Ask, SwapAmount::Base(lots(1_000)), ticks(150))?;
            Ok(())
        })
        .unwrap();
    let grouped: Vec<Option<TxOptions>> = sheet.lines().map(|line| line.options.tx).collect();
    let in_group = Some(TxOptions {
        atomic: Some(1),
        ..tx
    });
    assert_eq!(grouped, vec![None, in_group, in_group]);
    assert_eq!(
        sheet.on(pool).flash(lots(1)),
        Err(Refusal::FlashOutsideGroup)
    );
    assert_eq!(
        sheet.atomic(None, |_| Ok(())),
        Err(Refusal::BadGroup),
        "an empty group"
    );
    let two_flashes = sheet.atomic(None, |route| {
        route.on(pool).flash(lots(1))?;
        route.on(pool).flash(lots(1))
    });
    assert_eq!(two_flashes, Err(Refusal::BadGroup));
}

#[test]
fn a_raw_transaction_is_bounded() {
    let mut sheet = Sheet::for_market(&market(100, 0, 0, 0));
    let mut instruction = RawInstruction {
        program: RawKey::Address(Address([7; 32])),
        accounts: List::default(),
        data: Bytes::of(&[1, 2, 3]).unwrap(),
    };
    instruction
        .accounts
        .push(RawMeta {
            key: RawKey::Authority,
            signer: true,
            writable: true,
        })
        .unwrap();
    let mut transaction = RawTransaction::default();
    transaction.instructions.push(instruction).unwrap();
    assert!(Bytes::<4>::of(&[0; 5]).is_err(), "past its capacity");
    for _ in 0..RAW_MAX {
        sheet.raw(transaction).unwrap();
    }
    assert_eq!(sheet.raw(transaction), Err(Refusal::Full));
    let host = sheet.raws().next().unwrap().host();
    assert_eq!(host.instructions[0].data, vec![1, 2, 3]);
    assert_eq!(
        host.instructions[0].accounts[0].key,
        crate::raw::AccountKey::Authority
    );
}

#[derive(Clone, Copy)]
struct Steps(u32);

impl Invariant for Steps {
    fn holds(&self) -> bool {
        self.0 < 1_000
    }
}

/// Buys the cap's room on the first step, then quotes around the mark.
struct BuyThenQuote;

impl Strategy for BuyThenQuote {
    type State = Steps;
    type Feeds = ();

    fn init(&self, _session: &Session) -> (Steps, ()) {
        (Steps(0), ())
    }

    fn decide(&self, steps: &Steps, market: &Market, _feeds: &(), sheet: &mut Sheet) -> Steps {
        let mark = market.prices.mark;
        if steps.0 == 0 {
            let _ = sheet.buy(Lots::MAX, mark.up_by_floor(Bps::of(10)));
        } else {
            let _ = sheet.quote(
                mark.down_by_ceil(Bps::of(5)),
                mark.up_by_floor(Bps::of(5)),
                lots(250),
            );
        }
        Steps(steps.0 + 1)
    }
}

fn scale() -> Scale {
    Scale::new(1_000.0, 100.0, 1_000_000.0).unwrap()
}

fn session() -> crate::Session {
    crate::Session {
        steps: 10,
        slots_per_step: 1,
        start_slot: 0,
        end_slot: 10,
        symbol: "SOL".into(),
        start_mark: 100.0,
        start_oracle: 100.0,
        cap: 1.662,
        max_drawdown: 50.0,
        mandate: crate::Mandate::perp("phoenix", "SOL", 1.662, 50.0),
        venue: String::new(),
        authority: String::new(),
        vars: Vec::new(),
        seed: 7,
        venues: Vec::new(),
        reports: crate::Reports::default(),
        applies_tx_options: false,
    }
}

#[test]
fn a_strategy_runs_on_the_hosts_through_its_driver() {
    let mut driver = Driver::with_scale(BuyThenQuote, scale());
    let host = crate::Market {
        mark: 100.0,
        cap: 1.662,
        ..crate::Market::default()
    };
    assert!(
        step_offline(&mut driver, &host).is_err(),
        "a step before start is refused"
    );
    driver.start(&session()).unwrap();
    let intents = step_offline(&mut driver, &host).unwrap();
    assert_eq!(
        intents,
        vec![Intent::Market {
            side: Side::Bid,
            size: 1.662,
            limit: 100.1
        }]
    );
    let intents = step_offline(&mut driver, &host).unwrap();
    assert_eq!(intents.len(), 3, "a quote is a cancel and two sides");
    assert_eq!(driver.state().map(|steps| steps.0), Some(2));
}

#[test]
fn a_market_without_exact_units_skips_the_step() {
    let mut driver = Driver::with_scale(BuyThenQuote, scale());
    driver.start(&session()).unwrap();
    let host = crate::Market {
        mark: f64::NAN,
        ..crate::Market::default()
    };
    assert!(step_offline(&mut driver, &host).is_err());
    assert_eq!(
        driver.state().map(|steps| steps.0),
        Some(0),
        "the state doesn't move"
    );
}

#[test]
fn a_session_without_venue_metadata_uses_the_pools_units() {
    let mut driver = Driver::new(BuyThenQuote);
    driver.start(&session()).unwrap();
    let host = crate::Market {
        mark: 100.0,
        cap: 1.662,
        ..crate::Market::default()
    };
    let intents = step_offline(&mut driver, &host).unwrap();
    assert_eq!(
        intents,
        vec![Intent::Market {
            side: Side::Bid,
            size: 1.662,
            limit: 100.1
        }]
    );
}

/// Swaps on the session's pool, named in `init`, and answers its requests.
struct OnTheSecondVenue;

impl Strategy for OnTheSecondVenue {
    type State = Option<VenueId>;
    type Feeds = ();

    fn init(&self, session: &Session) -> (Option<VenueId>, ()) {
        (session.venue("orca:amm:SOL-USDC"), ())
    }

    fn decide(
        &self,
        pool: &Option<VenueId>,
        market: &Market,
        _: &(),
        sheet: &mut Sheet,
    ) -> Option<VenueId> {
        let pool = (*pool)?;
        let _ = sheet.on(pool).swap(
            Side::Bid,
            SwapAmount::Base(lots(2_000_000_000)),
            ticks(151_000_000_000),
        );
        if let Some(rfq) = market.rfqs.iter().next() {
            let _ = sheet
                .on(rfq.venue)
                .respond(rfq.id, Some(ticks(149_000_000_000)), None, None);
        }
        Some(pool)
    }
}

impl Invariant for VenueId {}

#[test]
fn venues_requests_and_names_cross_the_edge() {
    let mut session = session();
    session
        .mandate
        .universe
        .push(crate::mandate::Allowance::new(
            "orca:amm:SOL-USDC".parse().unwrap(),
            1.5,
        ));
    session.venues = vec![
        crate::VenueInfo {
            id: "phoenix:perp:SOL".into(),
            kind: crate::InterfaceKind::Perp,
            address: None,
            tradable: true,
        },
        crate::VenueInfo {
            id: "orca:amm:SOL-USDC".into(),
            kind: crate::InterfaceKind::Amm,
            address: None,
            tradable: true,
        },
    ];
    let mut driver = Driver::with_scale(OnTheSecondVenue, scale());
    driver.start(&session).unwrap();
    let host = crate::Market {
        mark: 100.0,
        cap: 1.662,
        venues: vec![crate::VenueView {
            id: "orca:amm:SOL-USDC".into(),
            best_bid: Some(149.0),
            best_ask: Some(151.0),
            ..Default::default()
        }],
        rfqs: vec![crate::Rfq {
            id: "rfq-7".into(),
            venue: "orca:amm:SOL-USDC".into(),
            side: Some(Side::Bid),
            size: 1.0,
            deadline_slot: 9,
        }],
        ..crate::Market::default()
    };
    let mut orders = Orders::new();
    driver.step(&host, &mut orders).unwrap();
    let lines = orders.into_lines();
    let (swap, options) = &lines[0];
    // Two SOL asked, the mandate's 1.5 SOL cap on the pool cuts it.
    assert_eq!(
        *swap,
        Intent::Swap {
            side: Side::Bid,
            amount: 1.5,
            unit: crate::AmountUnit::Base,
            limit: 151.0
        }
    );
    assert_eq!(options.venue.as_deref(), Some("orca:amm:SOL-USDC"));
    assert_eq!(
        lines[1].0,
        Intent::Respond {
            id: "rfq-7".into(),
            bid: Some(149.0),
            ask: None,
            size: None
        }
    );
}

crate::feeds! {
    struct Inputs, sources InputsSources {
        treasury: TokenBalance,
        raw: RawAccount<8>,
    }
}

fn sources() -> InputsSources {
    InputsSources {
        treasury: Source::at(Address([1; 32])),
        raw: Source::at(Address([2; 32])),
    }
}

/// The first request a feed's source makes.
fn first_request<F: Feed>(source: &F::Source) -> Request {
    let mut first = None;
    F::requests(source, &mut |request| {
        first.get_or_insert(request);
    });
    first.expect("a source requests something")
}

const TOKENKEG: &str = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";

fn token_account(amount: u64) -> Vec<u8> {
    let mut data = vec![0u8; 165];
    data[0..32].copy_from_slice(&[1; 32]);
    data[32..64].copy_from_slice(&[2; 32]);
    data[64..72].copy_from_slice(&amount.to_le_bytes());
    data
}

#[test]
fn feeds_are_read_in_field_order_and_typed() {
    let token = Address::from_base58(TOKENKEG).unwrap();
    let balance = token_account(1_500);
    let raw = [7u8; 4];
    let accounts = [
        Ok(Read::Account(Some(AccountData {
            owner: token,
            data: &balance,
        }))),
        Ok(Read::Account(Some(AccountData {
            owner: Address([9; 32]),
            data: &raw,
        }))),
    ];
    let inputs = Inputs::read(&sources(), &mut Reads::new(42, &accounts));
    let treasury = inputs.treasury.value.unwrap();
    assert_eq!(treasury.amount.get(), 1_500);
    assert_eq!(treasury.mint, Address([1; 32]));
    assert_eq!(inputs.treasury.slot, 42);
    assert_eq!(inputs.raw.value.unwrap().data(), &raw);
}

#[test]
fn a_feed_says_why_it_has_no_value() {
    let token = Address::from_base58(TOKENKEG).unwrap();
    let short = [0u8; 10];
    let long = [0u8; 9];
    let accounts = [
        Ok(Read::Account(Some(AccountData {
            owner: token,
            data: &short,
        }))),
        Ok(Read::Account(Some(AccountData {
            owner: token,
            data: &long,
        }))),
    ];
    let inputs = Inputs::read(&sources(), &mut Reads::new(1, &accounts));
    assert_eq!(
        inputs.treasury.value,
        Err(FeedError::Undecodable),
        "a token account is 165 bytes"
    );
    assert_eq!(
        inputs.raw.value,
        Err(FeedError::Undecodable),
        "past the raw feed's 8 bytes"
    );

    let accounts = [
        Ok(Read::Account(Some(AccountData {
            owner: Address([3; 32]),
            data: &token_account(1),
        }))),
        Ok(Read::Account(None)),
    ];
    let inputs = Inputs::read(&sources(), &mut Reads::new(1, &accounts));
    assert_eq!(inputs.treasury.value, Err(FeedError::WrongOwner));
    assert_eq!(inputs.raw.value, Err(FeedError::Missing));

    let inputs = Inputs::read(&sources(), &mut Reads::unavailable(1));
    assert_eq!(inputs.treasury.value, Err(FeedError::Unavailable));
}

#[test]
fn a_reading_too_old_is_stale() {
    let reading = Reading {
        slot: 100,
        value: Ok(5u8),
    };
    assert_eq!(reading.fresh(102, 2), Ok(5));
    assert_eq!(reading.fresh(103, 2), Err(FeedError::Stale));
    assert_eq!(
        reading.fresh(50, 2),
        Ok(5),
        "a read from the future isn't stale"
    );
}

#[test]
fn sources_list_their_addresses_in_field_order() {
    let sources = InputsSources {
        treasury: Source::at(Address([1; 32])),
        raw: Source::at(Address([2; 32])),
    };
    let mut seen = Vec::new();
    Inputs::requests(&sources, &mut |request| seen.push(request));
    assert_eq!(
        seen,
        vec![
            Request::Account(Address([1; 32])),
            Request::Account(Address([2; 32]))
        ]
    );
    assert_eq!(
        Address::from_base58(&Address([1; 32]).to_base58()),
        Ok(Address([1; 32]))
    );
    assert_eq!(
        Address::from_base58("not base58!"),
        Err(FeedError::Undecodable)
    );
}

/// Reads its treasury every step and holds what it saw.
struct Watcher(Address);

impl Strategy for Watcher {
    type State = Option<FeedError>;
    type Feeds = Inputs;

    fn init(&self, _session: &Session) -> (Option<FeedError>, InputsSources) {
        (
            None,
            InputsSources {
                treasury: Source::at(self.0),
                raw: Source::at(self.0),
            },
        )
    }

    fn decide(
        &self,
        _: &Option<FeedError>,
        _: &Market,
        feeds: &Inputs,
        _: &mut Sheet,
    ) -> Option<FeedError> {
        feeds.treasury.value.err()
    }
}

impl Invariant for FeedError {}

#[test]
fn a_failed_read_reaches_the_strategy_instead_of_skipping_the_step() {
    // No RPC answers in a unit test: the batch fails as a whole.
    let mut driver = Driver::with_scale(Watcher(Address([4; 32])), scale());
    driver.start(&session()).unwrap();
    let host = crate::Market {
        mark: 100.0,
        cap: 1.662,
        ..crate::Market::default()
    };
    step_offline(&mut driver, &host).unwrap();
    assert_eq!(driver.state(), Some(&Some(FeedError::Unavailable)));
}

/// A test decoder: the first byte of an account, which must be non-zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Flag(u8);

impl Decode for Flag {
    fn decode(_: &Address, data: &[u8]) -> Result<Self, FeedError> {
        match data.first() {
            Some(&byte) if byte != 0 => Ok(Flag(byte)),
            _ => Err(FeedError::Undecodable),
        }
    }
}

crate::feeds! {
    struct Scanned, sources ScannedSources {
        flags: Scan<Flag, 2>,
        clock: ChainClock,
    }
}

fn scanned_sources() -> ScannedSources {
    ScannedSources {
        flags: ScanSource::of(Address([6; 32]), &[]).unwrap(),
        clock: Source::at(Address::CLOCK),
    }
}

#[test]
fn a_scan_decodes_what_it_can_and_counts_the_rest() {
    let (one, two, zero, three) = ([1u8], [2u8], [0u8], [3u8]);
    let owner = Address([5; 32]);
    let found = [
        (Address([1; 32]), AccountData { owner, data: &one }),
        (Address([2; 32]), AccountData { owner, data: &zero }),
        (Address([3; 32]), AccountData { owner, data: &two }),
        (
            Address([4; 32]),
            AccountData {
                owner,
                data: &three,
            },
        ),
    ];
    let mut clock = vec![0u8; 40];
    clock[0..8].copy_from_slice(&42u64.to_le_bytes());
    clock[32..40].copy_from_slice(&1_700_000_000i64.to_le_bytes());
    let sysvar = Address::from_base58("Sysvar1111111111111111111111111111111111111").unwrap();
    let reads = [
        Ok(Read::List(&found)),
        Ok(Read::Account(Some(AccountData {
            owner: sysvar,
            data: &clock,
        }))),
    ];
    let scanned = Scanned::read(&scanned_sources(), &mut Reads::new(9, &reads));
    let flags = scanned.flags.value.unwrap();
    let kept: Vec<(Address, Flag)> = flags.found.iter().copied().collect();
    assert_eq!(
        kept,
        vec![(Address([1; 32]), Flag(1)), (Address([3; 32]), Flag(2))]
    );
    assert_eq!(flags.found.dropped(), 1, "the fourth didn't fit");
    assert_eq!(flags.undecodable, 1);
    let chain = scanned.clock.value.unwrap();
    assert_eq!((chain.slot, chain.unix_timestamp), (42, 1_700_000_000));
    assert_eq!(
        Address::CLOCK.to_base58(),
        "SysvarC1ock11111111111111111111111111111111"
    );
}

#[test]
fn a_scan_source_holds_at_most_its_filters() {
    let program = Address([6; 32]);
    let size = Filter::DataSize(165);
    assert!(ScanSource::<Flag, 2>::of(program, &[size; FILTERS_MAX]).is_ok());
    assert_eq!(
        ScanSource::<Flag, 2>::of(program, &[size; FILTERS_MAX + 1]),
        Err(FeedError::Undecodable)
    );
    let source = ScanSource::<Flag, 2>::of(program, &[size]).unwrap();
    let Request::Program(query) = first_request::<Scan<Flag, 2>>(&source) else {
        panic!("a scan is a program request")
    };
    assert_eq!(query.filters, [Some(size), None, None]);
}

crate::feeds! {
    struct Many, sources ManySources {
        /// The tick arrays, by place.
        arrays: Accounts<Flag, 4>,
        held: Holdings,
    }
}

#[test]
fn accounts_land_in_their_places_and_holdings_sum() {
    let mut arrays = AccountsSource::<Flag, 4>::default();
    arrays.set(1, Some(Address([1; 32]))).unwrap();
    arrays.set(3, Some(Address([3; 32]))).unwrap();
    assert_eq!(
        arrays.set(4, Some(Address([4; 32]))),
        Err(FeedError::Undecodable),
        "past N"
    );
    let sources = ManySources {
        arrays,
        held: HoldingsSource {
            owner: Address([8; 32]),
            mint: Address([9; 32]),
        },
    };
    let mut requests = Vec::new();
    Many::requests(&sources, &mut |request| requests.push(request));
    assert_eq!(requests.len(), 3, "two named places and one list");
    let token = Address::from_base58(TOKENKEG).unwrap();
    let (a, b) = (token_account(5), token_account(u64::MAX));
    let held = [
        (
            Address([20; 32]),
            AccountData {
                owner: token,
                data: &a,
            },
        ),
        (
            Address([21; 32]),
            AccountData {
                owner: token,
                data: &b,
            },
        ),
    ];
    let (seven, zero) = ([7u8], [0u8]);
    let owner = Address([5; 32]);
    let reads = [
        Ok(Read::Account(Some(AccountData {
            owner,
            data: &seven,
        }))),
        Ok(Read::Account(Some(AccountData { owner, data: &zero }))),
        Ok(Read::List(&held)),
    ];
    let many = Many::read(&sources, &mut Reads::new(3, &reads));
    let arrays = many.arrays.value.unwrap();
    assert_eq!(arrays.get(0), None, "no address named there");
    assert_eq!(arrays.get(1), Some(&Ok(Flag(7))));
    assert_eq!(arrays.get(3), Some(&Err(FeedError::Undecodable)));
    let held = many.held.value.unwrap();
    assert_eq!(
        (held.amount.get(), held.accounts),
        (u64::MAX, 2),
        "the sum saturates"
    );
}

#[test]
fn an_unbounded_cap_is_no_cap_and_wildcards_resolve() {
    let mut session = session();
    session.cap = f64::INFINITY;
    session.max_drawdown = f64::INFINITY;
    session.mandate.universe = vec![
        crate::mandate::Allowance::wildcard("orca", None),
        crate::mandate::Allowance::new("raydium:amm:SOL-USDC".parse().unwrap(), 2.0),
    ];
    session.venues = vec![
        crate::VenueInfo {
            id: "orca:amm:pool-a".into(),
            kind: crate::InterfaceKind::Amm,
            address: None,
            tradable: true,
        },
        crate::VenueInfo {
            id: "orca:amm:pool-b".into(),
            kind: crate::InterfaceKind::Amm,
            address: None,
            tradable: true,
        },
        crate::VenueInfo {
            id: "raydium:amm:SOL-USDC@pool".into(),
            kind: crate::InterfaceKind::Amm,
            address: None,
            tradable: true,
        },
    ];
    session.venue = "{\"pools\":[]}".into();
    let (edge, exact) = host::Edge::session(&session, None).unwrap();
    assert_eq!(exact.limits.cap, Lots::MAX, "an unbounded cap is no cap");
    assert_eq!(exact.limits.drawdown_max, QuoteAtoms::MAX);
    assert_eq!(
        exact.venues[1].cap,
        Lots::MAX,
        "the wildcard's unbounded cap"
    );
    assert_eq!(
        exact.venues[2].cap.get(),
        2_000_000_000,
        "two tokens, in billionths"
    );
    assert_eq!(exact.metadata, "{\"pools\":[]}");
    let host = crate::Market {
        mark: 150.0,
        cap: f64::INFINITY,
        max_drawdown: f64::INFINITY,
        ..crate::Market::default()
    };
    let (market, _) = edge.market(&host).unwrap();
    assert_eq!(market.limits.cap, Lots::MAX);
}

#[test]
fn a_quote_swap_needs_the_pools_units() {
    let mut sheet = Sheet::for_market(&market(1_000, 0, 0, 0));
    let quote = SwapAmount::Quote(QuoteAtoms::new(100).unwrap());
    assert_eq!(
        sheet.swap_own(quote),
        Err(Refusal::Unsupported),
        "a Phoenix-scaled market"
    );
    let mut pooled = Sheet::for_market(&with_pool(market(1_000, 0, 0, 0), u64::MAX >> 2, 0));
    assert!(
        pooled
            .on(venue(1))
            .swap(Side::Bid, quote, ticks(150))
            .is_ok()
    );
}

impl Sheet {
    fn swap_own(&mut self, amount: SwapAmount) -> Result<Lots, Refusal> {
        self.on(VenueId::OWN).swap(Side::Bid, amount, ticks(10_000))
    }
}

/// Answers every request at the mark, and keeps how many it saw at the end.
struct Answers;

impl Strategy for Answers {
    type State = u8;
    type Feeds = ();

    fn init(&self, _: &Session) -> (u8, ()) {
        (0, ())
    }

    fn decide(&self, _: &u8, market: &Market, _: &(), sheet: &mut Sheet) -> u8 {
        for rfq in market.rfqs.iter() {
            let ask = market.prices.mark;
            let _ = sheet.on(rfq.venue).respond(rfq.id, None, Some(ask), None);
        }
        market.rfqs.len() as u8
    }

    fn end(&self, seen: &u8, last: Option<&Market>) {
        assert_eq!(*seen, 1);
        assert!(last.is_some(), "the last market converts");
    }
}

#[test]
fn a_request_from_the_board_is_answered_to_the_board() {
    let mut session = session();
    session.venues = vec![crate::VenueInfo {
        id: "phoenix:perp:SOL".into(),
        kind: crate::InterfaceKind::Perp,
        address: None,
        tradable: true,
    }];
    let mut driver = Driver::with_scale(Answers, scale());
    driver.start(&session).unwrap();
    let host = crate::Market {
        mark: 100.0,
        cap: 1.662,
        rfqs: vec![crate::Rfq { id: "r-1".into(), venue: "rfq:SOL".into(), side: Some(Side::Bid), size: 0.5, deadline_slot: 3 }],
        sends: vec![crate::SendStatus {
            step: 0,
            source: crate::SendSource::Line(0),
            venue: String::new(),
            client_id: None,
            order: None,
            expires_slot: None,
            state: crate::SendState::NotSent("a reason long enough to be cut — past ninety-six bytes it stops, at a character boundary always".into()),
            slot: None,
            fee: None,
            tip: None,
        }],
        ..crate::Market::default()
    };
    let mut orders = Orders::new();
    driver.step(&host, &mut orders).unwrap();
    let lines = orders.into_lines();
    assert_eq!(
        lines[0].0,
        Intent::Respond {
            id: "r-1".into(),
            bid: None,
            ask: Some(100.0),
            size: None
        }
    );
    assert_eq!(
        lines[0].1.venue.as_deref(),
        Some("rfq:SOL"),
        "the answer goes back to its board"
    );
    let (market, _) = host::Edge::session(&session, Some(scale()))
        .unwrap()
        .0
        .market(&host)
        .unwrap();
    assert_eq!(
        market.rfqs.iter().next().unwrap().size.get(),
        500,
        "in the SOL market's lots"
    );
    let reason = market.sends.iter().next().unwrap().reason.unwrap();
    assert!(reason.as_str().unwrap().starts_with("a reason long enough"));
    assert!(reason.as_slice().len() <= REASON_BYTES_MAX);
    driver.end(Some(&host));
}

#[test]
fn a_venue_is_found_by_its_id_when_the_step_skips_one() {
    // The host read venues 0 and 2 this step, not 1.
    let mut market = with_pool(market(100, 0, 0, 0), 1_000, 0);
    let mut views: Vec<VenueView> = market.venues.iter().copied().collect();
    views[0].id = venue(2);
    market.venues = Window::of(views);
    assert_eq!(market.venue(venue(2)).map(|view| view.id), Some(venue(2)));
    assert!(market.venue(venue(1)).is_none());
}

#[test]
fn a_strategy_converts_its_own_parameters_with_the_scale() {
    let scale = scale();
    assert_eq!(scale.lots(0.25, Rounding::Down).unwrap().get(), 250);
    assert_eq!(scale.ticks(143.11).unwrap().get(), 14_311);
}

crate::feeds! {
    struct Tape, sources TapeSources {
        /// The market account's newest transactions.
        recent: Signatures<4>,
        /// The ones the strategy chose to open.
        opened: Transactions<2>,
    }
}

#[test]
fn signatures_then_transactions_by_place() {
    let signature = |byte| Signature([byte; 64]);
    let list = [
        SignatureInfo {
            signature: signature(1),
            slot: 10,
            failed: false,
        },
        SignatureInfo {
            signature: signature(2),
            slot: 9,
            failed: true,
        },
    ];
    let mut opened = TransactionsSource::<2>::default();
    opened.set(1, Some(signature(1))).unwrap();
    let sources = TapeSources {
        recent: SignaturesSource {
            address: Address([3; 32]),
        },
        opened,
    };
    let mut requests = Vec::new();
    Tape::requests(&sources, &mut |request| requests.push(request));
    assert_eq!(
        requests,
        vec![
            Request::Signatures {
                address: Address([3; 32]),
                limit: 4
            },
            Request::Transaction(signature(1)),
        ]
    );
    let info = TransactionInfo {
        slot: 10,
        failed: false,
        keys: Window::of([Address([7; 32]), Address([8; 32])]),
    };
    let reads = [
        Ok(Read::Signatures(&list)),
        Ok(Read::Transaction(Some(&info))),
    ];
    let tape = Tape::read(&sources, &mut Reads::new(11, &reads));
    let recent = tape.recent.value.unwrap();
    assert_eq!(recent.list.len(), 2);
    assert!(recent.list.iter().nth(1).unwrap().failed);
    let opened = tape.opened.value.unwrap();
    assert_eq!(opened.get(0), None);
    assert_eq!(
        opened.get(1).unwrap().as_ref().unwrap().payer(),
        Some(Address([7; 32]))
    );
}

#[test]
fn precise_prices_keep_what_whole_ticks_round_away() {
    let scale = scale();
    let mark = scale.precise_ticks(143.1149).unwrap();
    assert_eq!(mark.floor().get(), 14_311);
    assert_eq!(mark.ceil().get(), 14_312);
    let up = scale.precise_ticks(143.1149 * 1.000_499).unwrap();
    assert_eq!(up.bps_from(mark), Some(4), "4.99 bp toward zero");
    assert_eq!(mark.bps_from(PreciseTicks::default()), None);
    assert_eq!(PreciseTicks::from(Ticks::new(5).unwrap()).floor().get(), 5);
    let host = crate::Market {
        mark: 143.1149,
        cap: 1.0,
        ..crate::Market::default()
    };
    let (edge, _) = host::Edge::session(&session(), Some(scale)).unwrap();
    let (market, _) = edge.market(&host).unwrap();
    assert_eq!(market.prices.mark.get(), 14_311);
    assert_eq!(market.prices.mark_precise, mark);
}

#[test]
fn a_target_paced_to_nothing_is_refused_not_a_success() {
    let mut sheet = Sheet::for_market(&market(1_000, 0, 0, 0));
    let pace = Pace {
        per_step_max: Lots::ZERO,
        ..Pace::default()
    };
    assert_eq!(
        sheet.target(SignedLots::new(10).unwrap(), pace),
        Err(Refusal::ZeroSize)
    );
    assert!(sheet.is_empty());
}
