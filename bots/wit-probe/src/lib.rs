//! A probe of the strategy interface: it logs the session and every market
//! it is handed, and puts one line of each kind the sheet allows on its
//! first sheet, logging each the sheet refused and why. At step 3 it rests
//! a reduce-only ask, which Phoenix holds to reduce-only, and swaps on the
//! other venue before a buy past what the own market's cap allows; at step
//! 4 it cancels everything and goes flat; at step 5 it asks for a cycle.
//!
//! Lines on the session's second venue (`openbook:spot:SOL-USDC` in the
//! grader's test session, which it doesn't trade) come back not sent; a
//! session with one venue puts them on the own market, where the kinds a
//! perp doesn't execute come back not sent too.
//!
//! The grader's tests call it with a market they made and check what comes
//! back; graded in a session (`just wit-probe`), its log shows what became
//! of each line on the chain.

use mtx_kit::{Route, prelude::*};

/// A quote unit in the pools' atoms ([`Scale::POOL`]).
const QUOTE_UNITS_IN_POOL_ATOMS: u64 = 1_000_000_000;

#[derive(Default)]
struct Probe;

/// The session's units and venues, read once.
#[derive(Debug, Clone, Copy)]
pub struct Units {
    /// One base unit of the own market, in its lots.
    pub base: Lots,
    /// The venue the probe's other-venue lines go to.
    pub other: VenueId,
}

impl Invariant for Units {
    fn holds(&self) -> bool {
        !self.base.is_zero()
    }
}

impl Strategy for Probe {
    type State = Units;
    type Feeds = ();

    fn init(&self, session: &Session) -> (Units, ()) {
        log(&format!("session {session:?}"));
        let one = Lots::new(1).expect("one lot is in range");
        let base = Lots::new((1.0 / session.scale.base(one)).round().max(1.0) as u64).unwrap_or(Lots::MAX);
        let other = session.venues.get(1).map_or(VenueId::OWN, |venue| venue.id);
        (Units { base, other }, ())
    }

    fn decide(&self, units: &Units, market: &Market, _: &(), sheet: &mut Sheet) -> Units {
        log(&format!("market {market:?}"));
        match market.clock.step {
            0 => {
                first_sheet(units, market, sheet);
                note("raw", sheet.raw(open_position()));
                note("raw cyclic", sheet.raw(cyclic()));
            }
            3 => reduce_only_and_on_another_venue(units, market, sheet),
            4 => {
                note("cancel all", sheet.cancel_all());
                note("flat", sheet.target(SignedLots::ZERO, Pace::default()));
            }
            5 => note("cycle", sheet.on(units.other).cycle([0xab; 32])),
            _ => {}
        }
        *units
    }

    fn end(&self, _: &Units, last: Option<&Market>) {
        log(&format!("end {}", last.map_or(0, |market| market.clock.step)));
    }
}

/// Log a line the sheet refused, and why.
fn note<T>(what: &str, added: Result<T, Refusal>) {
    if let Err(refusal) = added {
        log(&format!("refused {what}: {refusal:?}"));
    }
}

/// `count` base units, in lots.
fn base(units: &Units, count: u64) -> Lots {
    Lots::new(units.base.get().saturating_mul(count)).unwrap_or(Lots::MAX)
}

/// `price` moved down by `share`, of the mark: a level below the book.
fn below(price: Ticks, mark: Ticks, share: Bps) -> Ticks {
    price.saturating_sub(mark.saturating_sub(mark.down_by_ceil(share)))
}

/// The probe's first sheet, for a market: what the grader's tests expect
/// back.
pub fn first_sheet(units: &Units, market: &Market, sheet: &mut Sheet) {
    let mark = market.prices.mark;
    let best_bid = market.prices.best_bid.unwrap_or(mark);
    let tx = TxOptions {
        cu_limit: Some(400_000),
        cu_price: Some(1_000),
        tip: Some(10_000),
        bundle: Some(1),
        route: Some(Route::Jito { bundle_only: true, dont_front: true }),
        retry_until_slot: Some(market.clock.slot + 10),
        atomic: None,
    };
    let own = VenueId::OWN;
    note("cancel all", sheet.on(own).tx(tx).cancel_all());
    // Bought now or never: a market order bounded by the price.
    note("ioc bid", sheet.on(own).ioc().client_id(1).bid(mark.up_by_floor(Bps::of(200)), base(units, 2)));
    // Reduce-only: the buy above may not fill, so it doesn't count.
    note("reduce-only sell", sheet.reduce(Side::Ask, base(units, 5), mark.down_by_ceil(Bps::of(200))));
    // Rests, far below the book.
    note("post-only bid", sheet.on(own).post_only().client_id(2).bid(below(best_bid, mark, Bps::of(500)), base(units, 1)));
    // Would take the best bid: not placed, and failed.
    note("crossing ask", sheet.on(own).post_only().ask(best_bid, base(units, 1)));
    // Reduce-only, resting, until a slot.
    let expiry = market.clock.slot + 100;
    note("reduce-only ask", sheet.on(own).reduce_only().expires(expiry).ask(mark.up_by_floor(Bps::of(1_000)), base(units, 1)));
    // No tape in a perp session: no volume to take a share of.
    let share = Pace { participation: Some(Bps::of(1_000)), ..Pace::default() };
    note("participating target", sheet.target(SignedLots::long(base(units, 3)), share));
    every_other_kind(units, market, sheet);
}

/// One line of every kind that isn't a book order, on the other venue.
fn every_other_kind(units: &Units, market: &Market, sheet: &mut Sheet) {
    let mark = market.prices.mark;
    let other = units.other;
    note("other venue buy", sheet.on(other).buy(base(units, 1), mark.up_by_floor(Bps::of(200))));
    if let Some(rfq) = market.rfqs.iter().next() {
        note("respond", sheet.on(rfq.venue).expires(market.clock.slot + 5).respond(rfq.id, Some(mark), None, None));
    }
    note("cancel by id", sheet.on(VenueId::OWN).cancel(2));
    // A hundred quote units, in the pools' atoms (a billionth each): the
    // unit the sheet counts a quote swap in.
    let quote = QuoteAtoms::new(QUOTE_UNITS_IN_POOL_ATOMS * 100).expect("a hundred quote units is in range");
    note("quote swap", sheet.on(other).swap(Side::Bid, SwapAmount::Quote(quote), mark.up_by_floor(Bps::of(100))));
    let range = PriceRange { lower: mark.down_by_ceil(Bps::of(1_000)), upper: mark.up_by_floor(Bps::of(1_000)) };
    note("add liquidity", sheet.on(other).add_liquidity(base(units, 1), quote, Some(range), None, None));
    note("add to a position", sheet.on(other).add_liquidity(base(units, 1), quote, None, Some(0), Some(LiquidityShape::BidAsk)));
    note("remove liquidity", sheet.on(other).remove_liquidity(None, Bps::ZERO, Some(base(units, 1).div_floor(2)), None));
    note("deposit", sheet.on(other).deposit(Some(base(units, 10))));
    note("withdraw", sheet.on(other).withdraw(None));
    note("borrow", sheet.on(other).borrow(Some(base(units, 5))));
    note("repay", sheet.on(other).repay(None));
    let obligation = Address([0; 32]);
    note("liquidate", sheet.on(other).liquidate(obligation, VenueId::OWN, base(units, 1), Some(base(units, 1).div_floor(2))));
    // An atomic group: a price push, a flash loan and a swap, which land
    // together or not at all.
    let group = sheet.atomic(None, |route| {
        route.on(other).push_price()?;
        route.on(other).flash(base(units, 2))?;
        route.on(other).swap(Side::Ask, SwapAmount::Base(base(units, 2)), mark.down_by_ceil(Bps::of(100)))?;
        Ok(())
    });
    note("atomic group", group);
}

/// A raw transaction shaped like Raydium CLMM's `open_position_v2`: a
/// fresh NFT mint, the position PDA and the authority's token account for
/// the mint, both derived from it. The grader refuses it (raw sends are
/// off), after taking it whole.
pub fn open_position() -> RawTransaction {
    let clmm = RawKey::Address(Address::from_base58("CAMMCzo5YL8w4VFF8KVHrK22GGUsp5VTaW7grrKgrWqK").expect("base58"));
    let token_2022 = RawKey::Address(Address::from_base58("TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb").expect("base58"));
    let table = Address::from_base58("AddressLookupTab1e1111111111111111111111111").expect("base58");
    let mut accounts = List::default();
    for (key, signer) in [(RawKey::Authority, true), (RawKey::Fresh(0), true), (RawKey::Derived(0), false), (RawKey::Derived(1), false)] {
        accounts.push(RawMeta { key, signer, writable: true }).expect("four accounts fit");
    }
    let mut seeds = List::default();
    seeds.push(RawSeed::Bytes(Bytes::of(b"position").expect("a short seed fits"))).expect("seeds fit");
    seeds.push(RawSeed::Key(RawKey::Fresh(0))).expect("seeds fit");
    let mut transaction = RawTransaction {
        fresh_signers: 1,
        tx: Some(TxOptions { cu_limit: Some(600_000), ..TxOptions::default() }),
        ..RawTransaction::default()
    };
    let data = Bytes::of(&[77, 255, 0, 1]).expect("four bytes fit");
    transaction.instructions.push(RawInstruction { program: clmm, accounts, data }).expect("one instruction fits");
    transaction.lookup_tables.push(table).expect("one table fits");
    transaction.derived.push(RawDerivation::Pda { program: clmm, seeds }).expect("derivations fit");
    transaction
        .derived
        .push(RawDerivation::Ata { owner: RawKey::Authority, mint: RawKey::Fresh(0), token_program: token_2022 })
        .expect("derivations fit");
    transaction
}

/// [`open_position`] with its PDA derived from a later derived address:
/// a cycle the host refuses.
fn cyclic() -> RawTransaction {
    let mut transaction = open_position();
    let mut derived = List::default();
    derived.push(RawDerivation::Pda { program: RawKey::Derived(1), seeds: List::default() }).expect("derivations fit");
    for later in open_position().derived.iter().skip(1) {
        derived.push(*later).expect("derivations fit");
    }
    transaction.derived = derived;
    transaction
}

/// Step 3's sheet: a reduce-only ask resting above the book; a swap on the
/// other venue, which counts against that venue's cap, not the own one; and
/// a buy of 80, which the own cap cuts to what is left after the position
/// and the bid resting from step 0.
pub fn reduce_only_and_on_another_venue(units: &Units, market: &Market, sheet: &mut Sheet) {
    let mark = market.prices.mark;
    let expiry = market.clock.slot + 100;
    note("reduce-only ask", sheet.on(VenueId::OWN).reduce_only().expires(expiry).ask(mark.up_by_floor(Bps::of(1_000)), base(units, 2)));
    note("other venue swap", sheet.on(units.other).swap(Side::Ask, SwapAmount::Base(market.limits.cap), mark.down_by_ceil(Bps::of(1_000))));
    note("buy past the cap", sheet.buy(base(units, 80), mark.up_by_floor(Bps::of(200))));
    note("far post-only ask", sheet.on(VenueId::OWN).post_only().expires(expiry).ask(mark.up_by_floor(Bps::of(2_000)), base(units, 1)));
}

mtx_kit::export!(Probe);
