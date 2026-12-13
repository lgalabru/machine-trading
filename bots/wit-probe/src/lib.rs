//! A probe of the strategy interface: it logs the session and every step
//! it is handed, and puts one order of each kind the interface allows on
//! its first step's orders, logging each that was refused and why. At step
//! 3 it rests a reduce-only ask, which Phoenix holds to reduce-only, and
//! swaps on the other venue before a buy past what the main market's cap
//! allows; at step 4 it cancels everything and goes flat; at step 5 it
//! asks for a cycle; at the end it logs the last step.
//!
//! Orders on the session's second venue (`openbook:spot:SOL-USDC` in the
//! grader's test session, which it doesn't trade) come back not sent; a
//! session with one venue puts them on the main market, where the kinds a
//! perp doesn't execute come back not sent too.
//!
//! The grader's tests call it with a market they made and check what comes
//! back; graded in a session (`just wit-probe`), its log shows what became
//! of each order on the chain.

use mtx_kit::prelude::*;

/// A quote unit in the pools' atoms ([`Scale::POOL`]).
const QUOTE_UNITS_IN_POOL_ATOMS: u64 = 1_000_000_000;

#[derive(Debug, Clone, Copy, Default)]
pub struct Probe {
    /// One base unit of the perp, in its lots.
    pub base: Size,
    /// The venue the probe's other-venue orders go to.
    pub other: VenueId,
}

impl Strategy for Probe {
    type Watch = Perp;

    // The task's own perp: a probe, run on whichever perp its check names.
    fn start(&mut self, session: &Session) -> Result<VenueId, Unresolved> {
        log(&format!("session {session:?}"));
        let perp = session.task_market();
        self.base = perp
            .units(1.0)
            .max(Size::new(1).expect("one lot is in range"));
        self.other = session.venues.get(1).map_or(perp.id, |venue| venue.id);
        Ok(perp.id)
    }

    fn step(&mut self, now: &Now, perp: &Perp, orders: &mut Orders) {
        log(&format!("now {now:?}"));
        log(&format!("perp {perp:?}"));
        match now.step {
            0 => {
                first_orders(self, now, perp, orders);
                note("raw", orders.raw(open_position()));
                note("raw cyclic", orders.raw(cyclic()));
            }
            3 => reduce_only_and_on_another_venue(self, now, perp, orders),
            4 => {
                note("cancel all", orders.on(perp).cancel_all());
                note("flat", orders.on(perp).target(Position::FLAT));
            }
            5 => note("cycle", orders.on(self.other).cycle([0xab; 32])),
            _ => {}
        }
    }

    fn end(&mut self, last: Option<&Now>) {
        log(&format!("end {}", last.map_or(0, |now| now.step)));
    }

    fn holds(&self) -> bool {
        !self.base.is_zero()
    }
}

/// Log an order that was refused, and why.
fn note<T>(what: &str, placed: Placed<T>) {
    if let Some(refusal) = placed.refused() {
        log(&format!("refused {what}: {refusal:?}"));
    }
}

/// `count` base units, in lots.
fn base(probe: &Probe, count: u64) -> Size {
    Size::new(probe.base.get().saturating_mul(count)).unwrap_or(Size::MAX)
}

/// `price` moved down by `share` of the mark: a level below the book.
fn below(price: Price, mark: Price, share: Bps) -> Price {
    price.saturating_sub(mark.saturating_sub(mark.down_by_ceil(share)))
}

/// The probe's first orders: what the grader's tests expect back.
pub fn first_orders(probe: &Probe, now: &Now, perp: &Perp, orders: &mut Orders) {
    let mark = perp.mark;
    let best_bid = perp.best_bid.unwrap_or(mark);
    let tx = TxOptions {
        cu_limit: Some(400_000),
        cu_price: Some(1_000),
        tip: Some(10_000),
        bundle: Some(1),
        route: Some(Route::Jito {
            bundle_only: true,
            dont_front: true,
        }),
        retry_until_slot: Some(now.slot + 10),
        atomic: None,
    };
    let main = perp.venue;
    note("cancel all", orders.on(main).tx(tx).cancel_all());
    // Bought now or never: a market order bounded by the price.
    note(
        "ioc bid",
        orders
            .on(main)
            .ioc()
            .client_id(1)
            .bid(mark.up_by_floor(pct(2)), base(probe, 2)),
    );
    // Reduce-only: the buy above may not fill, so it doesn't count.
    note(
        "reduce-only sell",
        orders
            .on(main)
            .reduce_only()
            .take(Side::Ask, base(probe, 5), mark.down_by_ceil(pct(2))),
    );
    // Rests, far below the book.
    note(
        "post-only bid",
        orders
            .on(main)
            .post_only()
            .client_id(2)
            .bid(below(best_bid, mark, pct(5)), base(probe, 1)),
    );
    // Would take the best bid: not placed, and failed.
    note(
        "crossing ask",
        orders.on(main).post_only().ask(best_bid, base(probe, 1)),
    );
    // Reduce-only, resting, until a slot.
    let expiry = now.slot + 100;
    note(
        "reduce-only ask",
        orders
            .on(main)
            .reduce_only()
            .expires(expiry)
            .ask(mark.up_by_floor(pct(10)), base(probe, 1)),
    );
    // No tape in a perp session: no volume to take a share of.
    let share = Pace {
        participation: Some(pct(10)),
        ..Pace::default()
    };
    note(
        "participating target",
        orders
            .on(main)
            .target_with(Position::long(base(probe, 3)), share),
    );
    every_other_kind(probe, now, perp, orders);
}

/// One order of every kind that isn't a book order, on the other venue.
fn every_other_kind(probe: &Probe, now: &Now, perp: &Perp, orders: &mut Orders) {
    let mark = perp.mark;
    let other = probe.other;
    note(
        "other venue buy",
        orders
            .on(other)
            .buy(base(probe, 1), mark.up_by_floor(pct(2))),
    );
    if let Some(rfq) = now.rfqs.iter().next() {
        note(
            "respond",
            orders
                .on(rfq.venue)
                .expires(now.slot + 5)
                .respond(rfq.id, Some(mark), None, None),
        );
    }
    note("cancel by id", orders.on(perp.venue).cancel(2));
    // A hundred quote units, in the pools' atoms: refused where the venue
    // isn't in the pools' units.
    let quote =
        Money::new(QUOTE_UNITS_IN_POOL_ATOMS * 100).expect("a hundred quote units is in range");
    note(
        "quote swap",
        orders.on(other).swap(
            Side::Bid,
            SwapAmount::Quote(quote),
            mark.up_by_floor(pct(1)),
        ),
    );
    let range = PriceRange {
        lower: mark.down_by_ceil(pct(10)),
        upper: mark.up_by_floor(pct(10)),
    };
    note(
        "add liquidity",
        orders
            .on(other)
            .add_liquidity(base(probe, 1), quote, Some(range), None, None),
    );
    note(
        "add to a position",
        orders.on(other).add_liquidity(
            base(probe, 1),
            quote,
            None,
            Some(0),
            Some(LiquidityShape::BidAsk),
        ),
    );
    note(
        "remove liquidity",
        orders
            .on(other)
            .remove_liquidity(None, Bps::ZERO, Some(base(probe, 1).half()), None),
    );
    note("deposit", orders.on(other).deposit(Some(base(probe, 10))));
    note("withdraw", orders.on(other).withdraw(None));
    note("borrow", orders.on(other).borrow(Some(base(probe, 5))));
    note("repay", orders.on(other).repay(None));
    let obligation = Address([0; 32]);
    note(
        "liquidate",
        orders.on(other).liquidate(
            obligation,
            perp.venue,
            base(probe, 1),
            Some(base(probe, 1).half()),
        ),
    );
    // An atomic group: a price push, a flash loan and a swap, which land
    // together or not at all.
    let group = orders.atomic(None, |route| {
        route.on(other).push_price();
        route.on(other).flash(base(probe, 2));
        route.on(other).swap(
            Side::Ask,
            SwapAmount::Base(base(probe, 2)),
            mark.down_by_ceil(pct(1)),
        );
    });
    note("atomic group", group);
}

/// A raw transaction shaped like Raydium CLMM's `open_position_v2`: a
/// fresh NFT mint, the position PDA and the authority's token account for
/// the mint, both derived from it. The grader refuses it (raw sends are
/// off), after taking it whole.
pub fn open_position() -> RawTransaction {
    let clmm = RawKey::Address(
        Address::from_base58("CAMMCzo5YL8w4VFF8KVHrK22GGUsp5VTaW7grrKgrWqK").expect("base58"),
    );
    let token_2022 = RawKey::Address(
        Address::from_base58("TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb").expect("base58"),
    );
    let table =
        Address::from_base58("AddressLookupTab1e1111111111111111111111111").expect("base58");
    let mut accounts = List::default();
    for (key, signer) in [
        (RawKey::Authority, true),
        (RawKey::Fresh(0), true),
        (RawKey::Derived(0), false),
        (RawKey::Derived(1), false),
    ] {
        accounts
            .push(RawMeta {
                key,
                signer,
                writable: true,
            })
            .expect("four accounts fit");
    }
    let mut seeds = List::default();
    seeds
        .push(RawSeed::Bytes(
            Bytes::of(b"position").expect("a short seed fits"),
        ))
        .expect("seeds fit");
    seeds
        .push(RawSeed::Key(RawKey::Fresh(0)))
        .expect("seeds fit");
    let mut transaction = RawTransaction {
        fresh_signers: 1,
        tx: Some(TxOptions {
            cu_limit: Some(600_000),
            ..TxOptions::default()
        }),
        ..RawTransaction::default()
    };
    let data = Bytes::of(&[77, 255, 0, 1]).expect("four bytes fit");
    transaction
        .instructions
        .push(RawInstruction {
            program: clmm,
            accounts,
            data,
        })
        .expect("one instruction fits");
    transaction
        .lookup_tables
        .push(table)
        .expect("one table fits");
    transaction
        .derived
        .push(RawDerivation::Pda {
            program: clmm,
            seeds,
        })
        .expect("derivations fit");
    transaction
        .derived
        .push(RawDerivation::Ata {
            owner: RawKey::Authority,
            mint: RawKey::Fresh(0),
            token_program: token_2022,
        })
        .expect("derivations fit");
    transaction
}

/// [`open_position`] with its PDA derived from a later derived address:
/// a cycle the host refuses.
fn cyclic() -> RawTransaction {
    let mut transaction = open_position();
    let mut derived = List::default();
    derived
        .push(RawDerivation::Pda {
            program: RawKey::Derived(1),
            seeds: List::default(),
        })
        .expect("derivations fit");
    for later in open_position().derived.iter().skip(1) {
        derived.push(*later).expect("derivations fit");
    }
    transaction.derived = derived;
    transaction
}

/// Step 3's orders: a reduce-only ask resting above the book; a swap on
/// the other venue, which counts against that venue's cap, not the main
/// one; and a buy of 80, which the main cap cuts to what is left after the
/// position and the bid resting from step 0.
pub fn reduce_only_and_on_another_venue(
    probe: &Probe,
    now: &Now,
    perp: &Perp,
    orders: &mut Orders,
) {
    let mark = perp.mark;
    let expiry = now.slot + 100;
    note(
        "reduce-only ask",
        orders
            .on(perp.venue)
            .reduce_only()
            .expires(expiry)
            .ask(mark.up_by_floor(pct(10)), base(probe, 2)),
    );
    note(
        "other venue swap",
        orders.on(probe.other).swap(
            Side::Ask,
            SwapAmount::Base(perp.cap),
            mark.down_by_ceil(pct(10)),
        ),
    );
    note(
        "buy past the cap",
        orders
            .on(perp)
            .buy(base(probe, 80), mark.up_by_floor(pct(2))),
    );
    note(
        "far post-only ask",
        orders
            .on(perp.venue)
            .post_only()
            .expires(expiry)
            .ask(mark.up_by_floor(pct(20)), base(probe, 1)),
    );
}

mtx_kit::export!(Probe);
