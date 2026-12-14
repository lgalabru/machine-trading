use super::*;
use crate::Intent as HostIntent;

fn lots(count: u64) -> Size {
    Size::new(count).unwrap()
}

/// The test markets' own perp, typed by hand as a test that builds its own
/// snapshot does.
fn own() -> PerpId {
    PerpId::unchecked(VenueId::OWN)
}

fn ticks(count: u64) -> Price {
    Price::new(count).unwrap()
}

fn venue(index: usize) -> VenueId {
    VenueId::new(index).unwrap()
}

fn market(cap: u64, position: i64, resting_bids: u64, resting_asks: u64) -> Snapshot {
    Snapshot {
        prices: Prices {
            mark: ticks(10_000),
            ..Prices::default()
        },
        account: Account {
            position: Position::new(position).unwrap(),
            resting_bids: lots(resting_bids),
            resting_asks: lots(resting_asks),
            ..Account::default()
        },
        limits: Limits {
            cap: lots(cap),
            ..Limits::default()
        },
        ..Snapshot::default()
    }
}

/// A market with a pool at venue 1, capped at `cap`, holding `position`.
fn with_pool(mut market: Snapshot, cap: u64, position: i64) -> Snapshot {
    market.venues = Window::of([VenueView {
        id: venue(1),
        best_bid: Some(ticks(149)),
        best_ask: Some(ticks(151)),
        depth: None,
        position: Some(Position::new(position).unwrap()),
        cap: lots(cap),
        orders: Window::new(),
        liquidity: Window::new(),
        lending: None,
        pool_units: true,
        scale: Scale::POOL,
    }]);
    market
}

#[test]
fn a_take_is_cut_to_the_cap_counting_what_rests() {
    let mut sheet = Intents::for_snapshot(&market(100, 60, 30, 0));
    assert_eq!(sheet.on(own()).buy(lots(50), ticks(1)), Ok(lots(10)));
    assert_eq!(sheet.on(own()).buy(lots(1), ticks(1)), Err(Refusal::NoRoom));
    assert_eq!(
        sheet.on(own()).sell(lots(500), ticks(1)),
        Ok(lots(170)),
        "from 70 long to 100 short"
    );
    assert_eq!(sheet.len(), 2, "a refusal adds no line");
}

#[test]
fn the_float_counterexample_is_exact() {
    // RFD 0009: a target of 1.662 under a cap of 1.662 sent 1.6620000000000001.
    // In thousandths it is 1,662 lots of 1,662.
    let mut sheet = Intents::for_snapshot(&market(1_662, 0, 0, 0));
    assert_eq!(
        sheet.on(own()).target(Position::new(1_662).unwrap()),
        Ok(lots(1_662))
    );
    assert_eq!(sheet.worst_long(VenueId::OWN), Some(1_662));
}

#[test]
fn a_reduce_only_take_stops_at_flat() {
    let mut sheet = Intents::for_snapshot(&market(100, 60, 0, 20));
    // 60 long with 20 resting to sell: at most 40 more can be sold before flat.
    assert_eq!(
        sheet
            .on(own())
            .reduce_only()
            .take(Side::Ask, lots(100), ticks(1)),
        Ok(lots(40))
    );
    assert_eq!(
        sheet
            .on(own())
            .reduce_only()
            .take(Side::Ask, lots(1), ticks(1)),
        Err(Refusal::NoRoom)
    );
    assert_eq!(
        sheet
            .on(own())
            .reduce_only()
            .take(Side::Bid, lots(1), ticks(1)),
        Err(Refusal::NoRoom),
        "a long doesn't reduce by buying"
    );
}

#[test]
fn a_quote_cancels_first_and_cuts_each_side() {
    let mut sheet = Intents::for_snapshot(&market(100, 90, 50, 50));
    // Resting orders are cancelled: 10 left to buy, 190 to sell.
    assert_eq!(
        sheet.on(own()).quote(ticks(99), ticks(101), lots(20)),
        Ok((lots(10), lots(20)))
    );
    let lines: Vec<Line> = sheet.lines().collect();
    assert_eq!(lines[0].intent, Intent::CancelAll);
    assert_eq!(
        lines[1].intent,
        Intent::Rest {
            side: Side::Bid,
            price: ticks(99),
            size: lots(10)
        }
    );
    assert_eq!(lines[1].options.time_in_force, TimeInForce::PostOnly);
    assert_eq!(
        sheet.on(own()).quote(ticks(101), ticks(101), lots(1)),
        Err(Refusal::Crossed)
    );
}

#[test]
fn a_full_sheet_refuses_and_stays_as_it_was() {
    let mut sheet = Intents::for_snapshot(&market(1_000, 0, 0, 0));
    for _ in 0..LINES_MAX {
        sheet.on(own()).bid(ticks(1), lots(1)).checked().unwrap();
    }
    let before = sheet;
    assert_eq!(sheet.on(own()).bid(ticks(1), lots(1)), Err(Refusal::Full));
    assert_eq!(sheet.on(own()).cancel_all(), Err(Refusal::Full));
    assert_eq!(sheet, before);
}

#[test]
fn zero_sizes_prices_and_unknown_venues_are_refused() {
    let mut sheet = Intents::for_snapshot(&market(100, 0, 0, 0));
    assert_eq!(
        sheet.on(own()).buy(Size::ZERO, ticks(1)),
        Err(Refusal::ZeroSize)
    );
    assert_eq!(
        sheet.on(own()).buy(lots(1), Price::ZERO),
        Err(Refusal::ZeroPrice)
    );
    assert_eq!(
        sheet.on(own()).bid(Price::ZERO, lots(1)),
        Err(Refusal::ZeroPrice)
    );
    assert_eq!(
        sheet.on(PerpId::unchecked(venue(3))).buy(lots(1), ticks(1)),
        Err(Refusal::UnknownVenue)
    );
    assert_eq!(
        sheet.on(ReserveId::unchecked(venue(3))).deposit(None),
        Err(Refusal::UnknownVenue)
    );
    assert!(sheet.is_empty());
}

#[test]
fn a_target_is_paced_sliced_banded_and_never_passes_itself() {
    let mut sheet = Intents::for_snapshot(&market(1_000, 100, 0, 0));
    let pace = Pace {
        per_step_max: lots(30),
        min_trade: lots(5),
        slippage: Bps::of(50),
        slice: Some(lots(12)),
        participation: None,
    };
    assert_eq!(
        sheet
            .on(own())
            .target_with(Position::new(-500).unwrap(), pace),
        Ok(lots(30))
    );
    let sizes: Vec<Intent> = sheet.lines().map(|line| line.intent).collect();
    let take = |size| Intent::Take {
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
        sheet
            .on(own())
            .target_with(Position::new(72).unwrap(), pace),
        Err(Refusal::AtTarget),
        "2 lots short of it"
    );
    assert_eq!(
        sheet.on(own()).target_with(
            Position::new(80).unwrap(),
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
    let mut sheet = Intents::for_snapshot(&market);
    assert_eq!(
        sheet
            .on(own())
            .target_with(Position::new(500).unwrap(), pace),
        Ok(lots(100)),
        "a quarter of 400 traded"
    );
    let quiet = Intents::for_snapshot(&self::market(1_000, 0, 0, 0))
        .on(own())
        .target_with(Position::new(500).unwrap(), pace);
    assert_eq!(quiet, Err(Refusal::NoRoom), "no volume, no share");
}

#[test]
fn each_venue_counts_against_its_own_cap() {
    let mut sheet = Intents::for_snapshot(&with_pool(market(100, 0, 0, 0), 2_000, 500));
    let pool = PoolId::unchecked(venue(1));
    assert_eq!(
        sheet
            .on(pool)
            .swap(Side::Bid, SwapAmount::Base(lots(5_000)), ticks(151)),
        Ok(lots(1_500))
    );
    assert_eq!(
        sheet.on(own()).buy(lots(100), ticks(1)),
        Ok(lots(100)),
        "the own market's room is its own"
    );
    // 300 quote atoms at one tick is 300 billion lots: past the pool's room, cut in proportion.
    assert_eq!(
        sheet.on(pool).swap(
            Side::Ask,
            SwapAmount::Quote(Money::new(300).unwrap()),
            ticks(1)
        ),
        Ok(lots(4_000))
    );
    let last = sheet.lines().last().unwrap();
    assert_eq!(
        last.intent,
        Intent::Swap {
            side: Side::Ask,
            amount: SwapAmount::Quote(Money::new(0).unwrap()),
            limit: ticks(1)
        }
    );
}

#[test]
fn an_atomic_group_lands_whole_or_leaves_the_sheet_as_it_was() {
    let market = with_pool(market(100, 0, 0, 0), 2_000, 0);
    let pool = PoolId::unchecked(venue(1));
    let mut sheet = Intents::for_snapshot(&market);
    sheet.on(own()).buy(lots(10), ticks(1)).checked().unwrap();
    let before = sheet;
    let refused = sheet.atomic(None, |route| {
        route
            .on(ReserveId::unchecked(pool.venue()))
            .flash(lots(1_000));
        route
            .on(pool)
            .swap(Side::Ask, SwapAmount::Base(lots(1_000)), ticks(150));
        // Past the cap: a route needs exact amounts, so the group goes.
        route
            .on(pool)
            .swap(Side::Ask, SwapAmount::Base(lots(5_000)), ticks(150));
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
            route
                .on(ReserveId::unchecked(pool.venue()))
                .flash(lots(1_000));
            route
                .on(pool)
                .swap(Side::Ask, SwapAmount::Base(lots(1_000)), ticks(150));
            Ok(())
        })
        .checked()
        .unwrap();
    let grouped: Vec<Option<TxOptions>> = sheet.lines().map(|line| line.options.tx).collect();
    let in_group = Some(TxOptions {
        atomic: Some(1),
        ..tx
    });
    assert_eq!(grouped, vec![None, in_group, in_group]);
    assert_eq!(
        sheet.on(ReserveId::unchecked(pool.venue())).flash(lots(1)),
        Err(Refusal::FlashOutsideGroup)
    );
    assert_eq!(
        sheet.atomic(None, |_| Ok(())),
        Err(Refusal::BadGroup),
        "an empty group"
    );
    let two_flashes = sheet.atomic(None, |route| {
        route.on(ReserveId::unchecked(pool.venue())).flash(lots(1));
        route.on(ReserveId::unchecked(pool.venue())).flash(lots(1))
    });
    assert_eq!(two_flashes, Err(Refusal::BadGroup));
}

#[test]
fn a_raw_transaction_is_bounded() {
    let mut sheet = Intents::for_snapshot(&market(100, 0, 0, 0));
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
        sheet.raw(transaction).checked().unwrap();
    }
    assert_eq!(sheet.raw(transaction), Err(Refusal::Full));
    let host = sheet.raws().next().unwrap().host();
    assert_eq!(host.instructions[0].data, vec![1, 2, 3]);
    assert_eq!(
        host.instructions[0].accounts[0].key,
        crate::raw::AccountKey::Authority
    );
}

/// Buys the cap's room on the first step, then quotes around the mark.
#[derive(Clone, Copy, Default)]
struct BuyThenQuote {
    steps: u32,
}

impl Strategy for BuyThenQuote {
    type Watch = Perp;

    fn start(&mut self, session: &Session) -> Result<PerpId, Unresolved> {
        Ok(session.perp("phoenix:perp:SOL")?.id)
    }

    fn step(&mut self, _now: &Now, perp: &Perp, orders: &mut Intents) {
        let mark = perp.mark;
        if self.steps == 0 {
            orders
                .on(perp)
                .buy(Size::MAX, mark.up_by_floor(Bps::of(10)));
        } else {
            orders.on(perp).quote(
                mark.down_by_ceil(Bps::of(5)),
                mark.up_by_floor(Bps::of(5)),
                lots(250),
            );
        }
        self.steps += 1;
    }

    fn holds(&self) -> bool {
        self.steps < 1_000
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
    let mut driver = Driver::<_>::with_scale(BuyThenQuote::default(), scale());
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
        vec![HostIntent::Market {
            side: Side::Bid,
            size: 1.662,
            limit: 100.1
        }]
    );
    let intents = step_offline(&mut driver, &host).unwrap();
    assert_eq!(intents.len(), 3, "a quote is a cancel and two sides");
    assert_eq!(Some(driver.strategy().steps), Some(2));
}

#[test]
fn a_market_without_exact_units_skips_the_step() {
    let mut driver = Driver::<_>::with_scale(BuyThenQuote::default(), scale());
    driver.start(&session()).unwrap();
    let host = crate::Market {
        mark: f64::NAN,
        ..crate::Market::default()
    };
    assert!(step_offline(&mut driver, &host).is_err());
    assert_eq!(
        Some(driver.strategy().steps),
        Some(0),
        "the state doesn't move"
    );
}

#[test]
fn a_session_without_venue_metadata_uses_the_pools_units() {
    let mut driver = Driver::<_>::new(BuyThenQuote::default());
    driver.start(&session()).unwrap();
    let host = crate::Market {
        mark: 100.0,
        cap: 1.662,
        ..crate::Market::default()
    };
    let intents = step_offline(&mut driver, &host).unwrap();
    assert_eq!(
        intents,
        vec![HostIntent::Market {
            side: Side::Bid,
            size: 1.662,
            limit: 100.1
        }]
    );
}

/// Swaps on the session's pool, named in `start`, and answers its requests.
#[derive(Clone, Copy, Default)]
struct OnTheSecondVenue {
    pool: Option<PoolId>,
}

impl Strategy for OnTheSecondVenue {
    type Watch = ();

    fn start(&mut self, session: &Session) -> Result<(), Unresolved> {
        self.pool = Some(session.pool("orca:amm:SOL-USDC")?.id);
        Ok(())
    }

    fn step(&mut self, now: &Now, _: &(), orders: &mut Intents) {
        let pool = self.pool.expect("start names the pool");
        orders.on(pool).swap(
            Side::Bid,
            SwapAmount::Base(lots(2_000_000_000)),
            ticks(151_000_000_000),
        );
        if let Some(rfq) = now.rfqs.iter().next() {
            orders
                .on(rfq)
                .respond(Some(ticks(149_000_000_000)), None, None);
        }
    }
}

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
    let mut driver = Driver::<_>::with_scale(OnTheSecondVenue::default(), scale());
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
    let mut orders = crate::Orders::new();
    driver.step(&host, &mut orders).unwrap();
    let lines = orders.into_lines();
    let (swap, options) = &lines[0];
    // Two SOL asked, the mandate's 1.5 SOL cap on the pool cuts it.
    assert_eq!(
        *swap,
        HostIntent::Swap {
            side: Side::Bid,
            amount: 1.5,
            unit: crate::AmountUnit::Base,
            limit: 151.0
        }
    );
    assert_eq!(options.venue.as_deref(), Some("orca:amm:SOL-USDC"));
    assert_eq!(
        lines[1].0,
        HostIntent::Respond {
            id: "rfq-7".into(),
            bid: Some(149.0),
            ask: None,
            size: None
        }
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
    let (edge, exact) = host::Edge::session::<PoolUnits>(&session, None).unwrap();
    assert_eq!(
        exact.task_market().cap,
        Size::MAX,
        "an unbounded cap is no cap"
    );
    assert_eq!(exact.drawdown_max, Money::MAX);
    assert_eq!(
        exact.venues[1].cap,
        Size::MAX,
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
    assert_eq!(market.limits.cap, Size::MAX);
}

#[test]
fn a_quote_swap_needs_the_pools_units() {
    let mut sheet = Intents::for_snapshot(&market(1_000, 0, 0, 0));
    let quote = SwapAmount::Quote(Money::new(100).unwrap());
    assert_eq!(
        sheet.swap_own(quote),
        Err(Refusal::Unsupported),
        "a Phoenix-scaled market"
    );
    let mut pooled = Intents::for_snapshot(&with_pool(market(1_000, 0, 0, 0), u64::MAX >> 2, 0));
    assert!(
        pooled
            .on(PoolId::unchecked(venue(1)))
            .swap(Side::Bid, quote, ticks(150))
            .is_placed()
    );
}

impl Intents {
    fn swap_own(&mut self, amount: SwapAmount) -> Placed<Size> {
        self.on(PoolId::unchecked(VenueId::OWN))
            .swap(Side::Bid, amount, ticks(10_000))
    }
}

/// Answers every request at the mark, and checks at the end how many it saw.
#[derive(Clone, Copy, Default)]
struct Answers {
    seen: u8,
}

impl Strategy for Answers {
    type Watch = Perp;

    fn start(&mut self, session: &Session) -> Result<PerpId, Unresolved> {
        Ok(session.task_perp()?.id)
    }

    fn step(&mut self, now: &Now, perp: &Perp, orders: &mut Intents) {
        for rfq in now.rfqs.iter() {
            orders.on(rfq).respond(None, Some(perp.mark), None);
        }
        self.seen = now.rfqs.len() as u8;
    }

    fn end(&mut self, last: Option<&Now>) {
        assert_eq!(self.seen, 1);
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
    let mut driver = Driver::<_>::with_scale(Answers::default(), scale());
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
    let mut orders = crate::Orders::new();
    driver.step(&host, &mut orders).unwrap();
    let lines = orders.into_lines();
    assert_eq!(
        lines[0].0,
        HostIntent::Respond {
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
    let (market, _) = host::Edge::session::<PoolUnits>(&session, Some(scale()))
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

#[test]
fn precise_prices_keep_what_whole_ticks_round_away() {
    let scale = scale();
    let mark = scale.fine_price(143.1149).unwrap();
    assert_eq!(mark.floor().get(), 14_311);
    assert_eq!(mark.ceil().get(), 14_312);
    let up = scale.fine_price(143.1149 * 1.000_499).unwrap();
    assert_eq!(up.bps_from(mark), Some(4), "4.99 bp toward zero");
    assert_eq!(mark.bps_from(FinePrice::default()), None);
    assert_eq!(FinePrice::from(Price::new(5).unwrap()).floor().get(), 5);
    let host = crate::Market {
        mark: 143.1149,
        cap: 1.0,
        ..crate::Market::default()
    };
    let (edge, _) = host::Edge::session::<PoolUnits>(&session(), Some(scale)).unwrap();
    let (market, _) = edge.market(&host).unwrap();
    assert_eq!(market.prices.mark.get(), 14_311);
    assert_eq!(market.prices.mark_precise, mark);
}

#[test]
fn a_target_paced_to_nothing_is_refused_not_a_success() {
    let mut sheet = Intents::for_snapshot(&market(1_000, 0, 0, 0));
    let pace = Pace {
        per_step_max: Size::ZERO,
        ..Pace::default()
    };
    assert_eq!(
        sheet
            .on(own())
            .target_with(Position::new(10).unwrap(), pace),
        Err(Refusal::ZeroSize)
    );
    assert!(sheet.is_empty());
}

const TOKENKEG: &str = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";

fn token_account(amount: u64) -> Vec<u8> {
    let mut data = vec![0u8; 165];
    data[0..32].copy_from_slice(&[1; 32]);
    data[32..64].copy_from_slice(&[2; 32]);
    data[64..72].copy_from_slice(&amount.to_le_bytes());
    data
}

fn chain(owner: Address, data: &[u8]) -> ChainAccount {
    ChainAccount {
        owner,
        data: data.to_vec(),
    }
}

/// The session the feeds resolve against: the edge's, with an authority.
fn exact_session() -> Session {
    let mut session = host::Edge::session::<PoolUnits>(&self::session(), Some(scale()))
        .unwrap()
        .1;
    session.authority = Some(Address([8; 32]));
    session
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

crate::watches! {
    struct Inputs, sources InputsSources {
        /// The treasury's token account.
        treasury: TokenBalance,
        raw: RawAccount<8>,
        arrays: Accounts<Flag, 4>,
        held: Holdings,
        clock: ChainClock,
    }
}

fn inputs_sources() -> InputsSources {
    let mut arrays = AccountsSource::<4>::default();
    arrays.set(1, Some(Address([11; 32]))).unwrap();
    arrays.set(3, Some(Address([13; 32]))).unwrap();
    InputsSources {
        treasury: Source::at(Address([1; 32])),
        raw: Source::at(Address([2; 32])),
        arrays,
        held: HoldingsSource {
            owner: None,
            mint: Address([9; 32]),
        },
        clock: Source::at(Address::CLOCK),
    }
}

fn chain_with_inputs() -> FakeHost {
    let token = Address::from_base58(TOKENKEG).unwrap();
    let sysvar = Address::from_base58("Sysvar1111111111111111111111111111111111111").unwrap();
    let mut clock = vec![0u8; 40];
    clock[0..8].copy_from_slice(&42u64.to_le_bytes());
    let mut host = FakeHost {
        slot: 40,
        ..FakeHost::default()
    };
    host.accounts
        .insert(Address([1; 32]), chain(token, &token_account(1_500)));
    host.accounts
        .insert(Address([2; 32]), chain(Address([5; 32]), &[7, 7, 7, 7]));
    host.accounts
        .insert(Address([11; 32]), chain(Address([5; 32]), &[7]));
    host.accounts
        .insert(Address([13; 32]), chain(Address([5; 32]), &[0]));
    host.accounts.insert(Address::CLOCK, chain(sysvar, &clock));
    host.token_accounts.insert(
        (Address([8; 32]), Address([9; 32])),
        vec![
            (Address([20; 32]), chain(token, &token_account(5))),
            (Address([21; 32]), chain(token, &token_account(u64::MAX))),
        ],
    );
    host
}

#[test]
fn every_feed_is_read_through_the_reader_typed_by_its_field() {
    let mut host = chain_with_inputs();
    let session = exact_session();
    let inputs =
        Inputs::read(&inputs_sources(), &mut Reader::new(&mut host, &session, 41)).unwrap();
    assert_eq!(inputs.treasury.value.unwrap().amount.get(), 1_500);
    assert_eq!(inputs.treasury.slot, 40, "dated by the slot it was read at");
    assert_eq!(inputs.raw.value.unwrap().data(), &[7, 7, 7, 7]);
    let arrays = inputs.arrays.value.unwrap();
    assert_eq!(arrays.get(0), None, "no address named there");
    assert_eq!(arrays.get(1), Some(&Ok(Flag(7))));
    assert_eq!(arrays.get(3), Some(&Err(FeedError::Undecodable)));
    let held = inputs.held.value.unwrap();
    assert_eq!(
        (held.amount.get(), held.accounts),
        (u64::MAX, 2),
        "the authority's holdings; the sum saturates"
    );
    assert_eq!(
        inputs.held.slot, 41,
        "a list read no account: dated by the step"
    );
    assert_eq!(inputs.clock.value.unwrap().slot, 42);
    assert_eq!(host.calls, 2, "one batch for every account, one list");
}

#[test]
fn a_feed_says_why_it_has_no_value() {
    let mut host = chain_with_inputs();
    host.accounts
        .insert(Address([1; 32]), chain(Address([3; 32]), &token_account(1)));
    host.accounts.remove(&Address([2; 32]));
    let session = exact_session();
    let inputs =
        Inputs::read(&inputs_sources(), &mut Reader::new(&mut host, &session, 41)).unwrap();
    assert_eq!(inputs.treasury.value, Err(FeedError::WrongOwner));
    assert_eq!(inputs.raw.value, Err(FeedError::Missing));
    let mut big = chain_with_inputs();
    big.accounts
        .insert(Address([2; 32]), chain(Address([5; 32]), &[1; 9]));
    let inputs = Inputs::read(&inputs_sources(), &mut Reader::new(&mut big, &session, 41)).unwrap();
    assert_eq!(
        inputs.raw.value,
        Err(FeedError::Undecodable),
        "past the raw feed's 8 bytes"
    );
}

#[test]
fn the_reader_caches_and_holds_to_its_budget() {
    let mut host = chain_with_inputs();
    let session = exact_session();
    let mut reader = Reader::new(&mut host, &session, 41);
    assert!(reader.account(Address([1; 32])).unwrap().is_some());
    assert!(reader.account(Address([1; 32])).unwrap().is_some());
    let too_many: Vec<Address> = (0..=READ_ACCOUNTS_MAX)
        .map(|index| Address([(index % 251) as u8; 32]))
        .collect();
    let mut distinct = too_many.clone();
    distinct.sort();
    distinct.dedup();
    assert!(
        distinct.len() < READ_ACCOUNTS_MAX as usize,
        "251 distinct: within the budget"
    );
    assert!(reader.accounts(&too_many).is_ok());
    for _ in 0..READ_CALLS_MAX {
        let _ = reader.signatures(&Address([1; 32]), 1);
    }
    assert_eq!(
        reader.signatures(&Address([1; 32]), 1),
        Err(FeedError::OverBudget)
    );
    drop(reader);
    assert_eq!(host.calls, READ_CALLS_MAX, "the cache answered the repeat");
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
    assert_eq!(
        Address::from_base58(&Address([1; 32]).to_base58()),
        Ok(Address([1; 32]))
    );
    assert_eq!(
        Address::from_base58("not base58!"),
        Err(FeedError::Undecodable)
    );
}

crate::watches! {
    struct Scanned, sources ScannedSources {
        flags: Scan<Flag, 2>,
        tape: Signatures<4>,
        signers: Signers<4>,
    }
}

#[test]
fn scans_signatures_and_signers_are_read_by_the_kit() {
    let program = Address([6; 32]);
    let flags = ScanSource::<Flag, 2>::of(program, &[Filter::DataSize(1)]).unwrap();
    assert!(ScanSource::<Flag, 2>::of(program, &[Filter::DataSize(1); FILTERS_MAX + 1]).is_err());
    let market = Address([30; 32]);
    let mut host = FakeHost {
        slot: 9,
        ..FakeHost::default()
    };
    let owner = Address([5; 32]);
    host.programs.push((
        *flags.query(),
        vec![
            (Address([4; 32]), chain(owner, &[3])),
            (Address([1; 32]), chain(owner, &[1])),
            (Address([2; 32]), chain(owner, &[0])),
            (Address([3; 32]), chain(owner, &[2])),
        ],
    ));
    let signature = |byte| Signature([byte; 64]);
    host.signatures.insert(
        market,
        vec![
            SignatureInfo {
                signature: signature(1),
                slot: 12,
                failed: false,
            },
            SignatureInfo {
                signature: signature(2),
                slot: 11,
                failed: true,
            },
            SignatureInfo {
                signature: signature(3),
                slot: 10,
                failed: false,
            },
        ],
    );
    let transaction = |slot, payer| TransactionInfo {
        slot,
        failed: false,
        keys: Window::of([Address([payer; 32]), market]),
    };
    host.transactions.push((signature(1), transaction(12, 40)));
    host.transactions.push((signature(3), transaction(10, 40)));
    let sources = ScannedSources {
        flags,
        tape: AddressSource { address: market },
        signers: AddressSource { address: market },
    };
    let session = exact_session();
    let scanned = Scanned::read(&sources, &mut Reader::new(&mut host, &session, 13)).unwrap();
    let found = scanned.flags.value.unwrap();
    let kept: Vec<(Address, Flag)> = found.found.iter().copied().collect();
    assert_eq!(
        kept,
        vec![(Address([1; 32]), Flag(1)), (Address([3; 32]), Flag(2))],
        "address order, two fit"
    );
    assert_eq!((found.found.dropped(), found.undecodable), (1, 1));
    assert_eq!(scanned.tape.value.unwrap().list.len(), 3);
    let signers: Vec<(Address, u64)> = scanned
        .signers
        .value
        .unwrap()
        .list
        .iter()
        .copied()
        .collect();
    assert_eq!(
        signers,
        vec![(Address([40; 32]), 10)],
        "one signer, the failed one skipped, first seen at 10"
    );
}

/// Reads its treasury every step and keeps what it saw.
#[derive(Clone, Copy)]
struct Watcher {
    treasury: Address,
    seen: Option<FeedError>,
}

crate::watches! {
    struct Treasury, sources TreasurySources {
        treasury: TokenBalance,
    }
}

impl Strategy for Watcher {
    type Watch = Treasury;

    fn start(&mut self, _session: &Session) -> Result<TreasurySources, Unresolved> {
        Ok(TreasurySources {
            treasury: Source::at(self.treasury),
        })
    }

    fn step(&mut self, _: &Now, watched: &Treasury, _: &mut Intents) {
        self.seen = watched.treasury.value.err();
    }
}

#[test]
fn a_failed_read_reaches_the_strategy_instead_of_skipping_the_step() {
    // No RPC answers in a unit test: the read fails, and the strategy sees why.
    let mut driver = Driver::<_>::with_scale(
        Watcher {
            treasury: Address([4; 32]),
            seen: None,
        },
        scale(),
    );
    driver.start(&session()).unwrap();
    let host = crate::Market {
        mark: 100.0,
        cap: 1.662,
        ..crate::Market::default()
    };
    step_offline(&mut driver, &host).unwrap();
    assert_eq!(driver.strategy().seen, Some(FeedError::Unavailable));
}

/// The tutorial's strategy, written the familiar way.
#[derive(Clone, Copy, Default)]
struct DipStep {
    start: Price,
}

impl Strategy for DipStep {
    type Watch = Perp;

    fn start(&mut self, session: &Session) -> Result<PerpId, Unresolved> {
        let sol = session.perp("phoenix:perp:SOL")?;
        self.start = sol.mark_at_start()?;
        Ok(sol.id)
    }

    fn step(&mut self, _now: &Now, perp: &Perp, orders: &mut Intents) {
        if perp.flat() && perp.mark.below(self.start, pct(1)) {
            orders.on(perp).target(perp.cap.half());
        } else if perp.long() && perp.mark >= self.start {
            orders.on(perp).target(Position::FLAT);
        }
    }
}

#[test]
fn a_step_strategy_runs_like_any_strategy() {
    let mut driver = Driver::<_>::with_scale(DipStep::default(), scale());
    driver.start(&session()).unwrap();
    let calm = crate::Market {
        mark: 100.0,
        cap: 1.662,
        ..crate::Market::default()
    };
    assert!(
        step_offline(&mut driver, &calm).unwrap().is_empty(),
        "no dip yet"
    );
    let dip = crate::Market {
        mark: 98.9,
        cap: 1.662,
        ..crate::Market::default()
    };
    let intents = step_offline(&mut driver, &dip).unwrap();
    assert_eq!(
        intents,
        vec![HostIntent::Market {
            side: Side::Bid,
            size: 0.831,
            limit: 100.87
        }],
        "half the cap, 2% past the mark, rounded tighter"
    );
    assert_eq!(
        Some(driver.strategy().start.get()),
        Some(10_000),
        "the struct is the state"
    );
}

#[test]
fn helpers_read_as_they_say() {
    let start = ticks(10_000);
    assert!(ticks(9_900).below(start, pct(1)));
    assert!(!ticks(9_901).below(start, pct(1)), "a 0.99% dip isn't 1%");
    assert!(ticks(10_100).above(start, pct(1)));
    assert_eq!(bps(50), Bps::of(50));
    assert_eq!(pct(1), Bps::of(100));
    assert_eq!(lots(7).half(), lots(3));
    assert_eq!(Position::from(lots(4)), Position::long(lots(4)));
    let mut market = market(100, 3, 0, 0);
    assert!(market.long() && !market.flat() && !market.short());
    assert_eq!(
        (market.mark(), market.cap(), market.position()),
        (ticks(10_000), lots(100), Position::new(3).unwrap())
    );
    market.scale = scale();
    assert_eq!(market.show(lots(1_662)).to_string(), "1.662");
    assert_eq!(market.show_price(ticks(14_311)).to_string(), "$143.11");
    assert_eq!(scale().units(0.5), lots(500));
    assert_eq!(scale().units(f64::NAN), Size::ZERO);
    assert_eq!(scale().at_price(143.11), ticks(14_311));
}

#[test]
fn a_refused_line_is_recorded_and_a_group_refuses_without_question_marks() {
    let mut sheet = Intents::for_snapshot(&market(10, 10, 0, 0));
    let placed = sheet.on(own()).buy(lots(1), ticks(1));
    assert_eq!(placed.refused(), Some(Refusal::NoRoom));
    assert_eq!(placed.size(), Size::ZERO);
    assert_eq!(placed.checked(), Err(Refusal::NoRoom));
    assert!(sheet.on(own()).sell(lots(1), ticks(1)).is_placed());
    let refused: Vec<Refusal> = sheet.refusals().map(|attempt| attempt.refusal).collect();
    assert_eq!(refused, vec![Refusal::NoRoom]);
    let before = sheet;
    let group = sheet.atomic(None, |route| {
        route.on(own()).sell(lots(1), ticks(1));
        route.on(own()).buy(lots(100), ticks(1));
    });
    assert_eq!(group.refused(), Some(Refusal::WouldCut));
    assert_eq!(sheet, before, "the group's lines are gone");
    assert_eq!(
        sheet.refusals().count(),
        2,
        "and its refusal is logged once"
    );
}

/// Where a step's time goes, natively: run with
/// `cargo test -p mtx-kit --release --lib step_cost -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement, not a check"]
fn step_cost() {
    use std::time::Instant;
    const RUNS: u32 = 20_000;
    let mut driver = Driver::<_>::with_scale(DipStep::default(), scale());
    driver.start(&session()).unwrap();
    let host = crate::Market {
        mark: 100.0,
        oracle: 100.0,
        index: 100.0,
        best_bid: Some(99.9),
        best_ask: Some(100.1),
        cap: 1.662,
        ..crate::Market::default()
    };
    let started = driver.started.as_ref().unwrap();
    let time = |label: &str, f: &mut dyn FnMut()| {
        let begin = Instant::now();
        for _ in 0..RUNS {
            f();
        }
        eprintln!(
            "{label:>12}: {:>7.0} ns",
            begin.elapsed().as_nanos() as f64 / f64::from(RUNS)
        );
    };
    time("default", &mut || {
        std::hint::black_box(Snapshot::default());
    });
    let own = scale();
    time("fine_price", &mut || {
        std::hint::black_box(own.fine_price(std::hint::black_box(100.123)).unwrap());
    });
    time("ticks", &mut || {
        std::hint::black_box(own.ticks(std::hint::black_box(100.123)).unwrap());
    });
    time("atoms", &mut || {
        std::hint::black_box(own.signed_atoms(std::hint::black_box(100.123)).unwrap());
    });
    time("edge.market", &mut || {
        std::hint::black_box(started.edge.market(std::hint::black_box(&host)).unwrap());
    });
    let (snapshot, names) = started.edge.market(&host).unwrap();
    time("now", &mut || {
        std::hint::black_box(std::hint::black_box(&snapshot).now());
    });
    time("intents", &mut || {
        std::hint::black_box(Intents::for_snapshot(std::hint::black_box(&snapshot)));
    });
    time("watch", &mut || {
        let mut host = rpc::RpcHost::default();
        let mut reader =
            Reader::new(&mut host, &started.session, snapshot.clock.slot).with_snapshot(&snapshot);
        std::hint::black_box(<Perp as Watch>::read(&started.sources, &mut reader).unwrap());
    });
    let intents = Intents::for_snapshot(&snapshot);
    time("write", &mut || {
        let mut orders = crate::Orders::new();
        started.edge.write(&intents, &names, &mut orders);
        std::hint::black_box(orders);
    });
    time("step", &mut || {
        let mut orders = crate::Orders::new();
        driver
            .step(std::hint::black_box(&host), &mut orders)
            .unwrap();
        std::hint::black_box(orders);
    });
}
