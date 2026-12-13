use super::*;

fn lots(count: u64) -> Lots {
    Lots::new(count).unwrap()
}

fn ticks(count: u64) -> Ticks {
    Ticks::new(count).unwrap()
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

#[test]
fn a_take_is_cut_to_the_cap_counting_what_rests() {
    let mut sheet = Sheet::for_market(&market(100, 60, 30, 0));
    assert_eq!(sheet.buy(lots(50), ticks(1)), Ok(lots(10)));
    assert_eq!(sheet.buy(lots(1), ticks(1)), Err(Refusal::NoRoom));
    assert_eq!(sheet.sell(lots(500), ticks(1)), Ok(lots(170)), "from 70 long to 100 short");
    assert_eq!(sheet.len(), 2, "a refusal adds no line");
}

#[test]
fn the_float_counterexample_is_exact() {
    // RFD 0009: a target of 1.662 under a cap of 1.662 sent 1.6620000000000001.
    // In thousandths it is 1,662 lots of 1,662.
    let mut sheet = Sheet::for_market(&market(1_662, 0, 0, 0));
    let pace = Pace { per_step_max: Lots::MAX, min_trade: lots(1), slippage: Bps::ZERO };
    assert_eq!(sheet.target(SignedLots::new(1_662).unwrap(), pace), Ok(lots(1_662)));
    assert_eq!(sheet.worst_long(), 1_662);
}

#[test]
fn a_reduce_only_take_stops_at_flat() {
    let mut sheet = Sheet::for_market(&market(100, 60, 0, 20));
    // 60 long with 20 resting to sell: at most 40 more can be sold before flat.
    assert_eq!(sheet.reduce(Side::Ask, lots(100), ticks(1)), Ok(lots(40)));
    assert_eq!(sheet.reduce(Side::Ask, lots(1), ticks(1)), Err(Refusal::NoRoom));
    assert_eq!(sheet.reduce(Side::Bid, lots(1), ticks(1)), Err(Refusal::NoRoom), "a long doesn't reduce by buying");
}

#[test]
fn a_quote_cancels_first_and_cuts_each_side() {
    let mut sheet = Sheet::for_market(&market(100, 90, 50, 50));
    // Resting orders are cancelled: 10 left to buy, 190 to sell.
    assert_eq!(sheet.quote(ticks(99), ticks(101), lots(20)), Ok((lots(10), lots(20))));
    let lines: Vec<Line> = sheet.lines().collect();
    assert_eq!(lines[0], Line::CancelAll);
    assert!(matches!(lines[1], Line::Rest { side: Side::Bid, placement: Placement::PostOnly, .. }));
    assert_eq!(sheet.quote(ticks(101), ticks(101), lots(1)), Err(Refusal::Crossed));
}

#[test]
fn a_full_sheet_refuses_and_stays_as_it_was() {
    let mut sheet = Sheet::for_market(&market(1_000, 0, 0, 0));
    for _ in 0..LINES_MAX {
        sheet.bid(ticks(1), lots(1), Placement::Gtc).unwrap();
    }
    let before = sheet;
    assert_eq!(sheet.bid(ticks(1), lots(1), Placement::Gtc), Err(Refusal::Full));
    assert_eq!(sheet.cancel_all(), Err(Refusal::Full));
    assert_eq!(sheet, before);
    let mut nearly = Sheet::for_market(&market(1_000, 0, 0, 0));
    for _ in 0..LINES_MAX - 2 {
        nearly.cancel_all().unwrap();
    }
    assert_eq!(nearly.quote(ticks(1), ticks(2), lots(1)), Err(Refusal::Full), "a quote needs three lines");
}

#[test]
fn zero_sizes_and_prices_are_refused() {
    let mut sheet = Sheet::for_market(&market(100, 0, 0, 0));
    assert_eq!(sheet.buy(Lots::ZERO, ticks(1)), Err(Refusal::ZeroSize));
    assert_eq!(sheet.buy(lots(1), Ticks::ZERO), Err(Refusal::ZeroPrice));
    assert_eq!(sheet.bid(Ticks::ZERO, lots(1), Placement::Gtc), Err(Refusal::ZeroPrice));
    assert!(sheet.is_empty());
}

#[test]
fn a_target_is_paced_banded_and_never_passes_itself() {
    let mut sheet = Sheet::for_market(&market(1_000, 100, 0, 0));
    let pace = Pace { per_step_max: lots(30), min_trade: lots(5), slippage: Bps::new(50).unwrap() };
    assert_eq!(sheet.target(SignedLots::new(-500).unwrap(), pace), Ok(lots(30)));
    let line = sheet.lines().next().unwrap();
    assert_eq!(line, Line::Take { side: Side::Ask, size: lots(30), limit: ticks(9_950), reduce_only: false });
    assert_eq!(sheet.target(SignedLots::new(72).unwrap(), pace), Err(Refusal::AtTarget), "2 lots short of it");
    assert_eq!(sheet.target(SignedLots::new(80).unwrap(), pace), Ok(lots(10)), "to 80, not past it");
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
            let _ = sheet.buy(Lots::MAX, mark.up_by_floor(Bps::new(10).unwrap()));
        } else {
            let _ = sheet.quote(mark.down_by_ceil(Bps::new(5).unwrap()), mark.up_by_floor(Bps::new(5).unwrap()), lots(250));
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
fn a_strategy_runs_on_the_hosts_through_its_adapter() {
    let mut strategy = Decided::with_scale(BuyThenQuote, scale());
    let host = crate::Market { mark: 100.0, cap: 1.662, ..crate::Market::default() };
    assert!(LegacyStrategy::step(&mut strategy, &host, &mut Orders::new()).is_err(), "a step before start is refused");
    strategy.start(&session()).unwrap();
    let intents = crate::step_offline(&mut strategy, &host).unwrap();
    assert_eq!(intents, vec![Intent::Market { side: Side::Bid, size: 1.662, limit: 100.1 }]);
    let intents = crate::step_offline(&mut strategy, &host).unwrap();
    assert_eq!(intents.len(), 3, "a quote is a cancel and two sides");
    assert_eq!(strategy.state().map(|steps| steps.0), Some(2));
}

#[test]
fn a_market_without_exact_units_skips_the_step() {
    let mut strategy = Decided::with_scale(BuyThenQuote, scale());
    strategy.start(&session()).unwrap();
    let host = crate::Market { mark: f64::NAN, ..crate::Market::default() };
    assert!(crate::step_offline(&mut strategy, &host).is_err());
    assert_eq!(strategy.state().map(|steps| steps.0), Some(0), "the state doesn't move");
}

crate::feeds! {
    struct Inputs, sources InputsSources {
        treasury: TokenBalance,
        raw: RawAccount<8>,
    }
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
        Ok(Some(AccountData { owner: token, data: &balance })),
        Ok(Some(AccountData { owner: Address([9; 32]), data: &raw })),
    ];
    let inputs = Inputs::read(&mut Reads::new(42, &accounts));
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
        Ok(Some(AccountData { owner: token, data: &short })),
        Ok(Some(AccountData { owner: token, data: &long })),
    ];
    let inputs = Inputs::read(&mut Reads::new(1, &accounts));
    assert_eq!(inputs.treasury.value, Err(FeedError::Undecodable), "a token account is 165 bytes");
    assert_eq!(inputs.raw.value, Err(FeedError::Undecodable), "past the raw feed's 8 bytes");

    let accounts = [Ok(Some(AccountData { owner: Address([3; 32]), data: &token_account(1) })), Ok(None)];
    let inputs = Inputs::read(&mut Reads::new(1, &accounts));
    assert_eq!(inputs.treasury.value, Err(FeedError::WrongOwner));
    assert_eq!(inputs.raw.value, Err(FeedError::Missing));

    let inputs = Inputs::read(&mut Reads::unavailable(1));
    assert_eq!(inputs.treasury.value, Err(FeedError::Unavailable));
}

#[test]
fn a_reading_too_old_is_stale() {
    let reading = Reading { slot: 100, value: Ok(5u8) };
    assert_eq!(reading.fresh(102, 2), Ok(5));
    assert_eq!(reading.fresh(103, 2), Err(FeedError::Stale));
    assert_eq!(reading.fresh(50, 2), Ok(5), "a read from the future isn't stale");
}

#[test]
fn sources_list_their_addresses_in_field_order() {
    let sources = InputsSources { treasury: Source::at(Address([1; 32])), raw: Source::at(Address([2; 32])) };
    let mut seen = Vec::new();
    Inputs::addresses(&sources, &mut |address| seen.push(address));
    assert_eq!(seen, vec![Address([1; 32]), Address([2; 32])]);
    assert_eq!(Address::from_base58(&Address([1; 32]).to_base58()), Ok(Address([1; 32])));
    assert_eq!(Address::from_base58("not base58!"), Err(FeedError::Undecodable));
}

/// Reads its treasury every step and holds what it saw.
struct Watcher(Address);

impl Strategy for Watcher {
    type State = Option<FeedError>;
    type Feeds = Inputs;

    fn init(&self, _session: &Session) -> (Option<FeedError>, InputsSources) {
        (None, InputsSources { treasury: Source::at(self.0), raw: Source::at(self.0) })
    }

    fn decide(&self, _: &Option<FeedError>, _: &Market, feeds: &Inputs, _: &mut Sheet) -> Option<FeedError> {
        feeds.treasury.value.err()
    }
}

impl Invariant for FeedError {}

#[test]
fn a_failed_read_reaches_the_strategy_instead_of_skipping_the_step() {
    // No RPC answers in a unit test: the batch fails as a whole.
    let mut strategy = Decided::with_scale(Watcher(Address([4; 32])), scale());
    strategy.start(&session()).unwrap();
    let host = crate::Market { mark: 100.0, cap: 1.662, ..crate::Market::default() };
    crate::step_offline(&mut strategy, &host).unwrap();
    assert_eq!(strategy.state(), Some(&Some(FeedError::Unavailable)));
}

use crate::Intent;

#[test]
fn a_session_without_a_scale_refuses_to_start() {
    let mut strategy = Decided::new(BuyThenQuote);
    assert!(strategy.start(&session()).is_err(), "no venue metadata, no units");
}
