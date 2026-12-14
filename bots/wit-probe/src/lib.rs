//! A probe of the strategy interface: it logs the session and every step
//! it is handed, and puts one order of each kind the interface allows on
//! its first step's orders, logging each that was refused and why. At step
//! 3 it rests a reduce-only ask, which Phoenix holds to reduce-only, and
//! swaps on the other venue before a buy past what the main market's cap
//! allows; at step 4 it cancels everything and goes flat; at step 5 it
//! asks for a cycle; at the end it logs the last step.
//!
//! Lines on the session's second venue (`openbook:spot:SOL-USDC` in the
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

/// The other venue taken as each kind of market, whatever its kind: the
/// probe puts every kind of line there to see what the host does with the
/// ones that venue can't take. A strategy can't (its ids come from the
/// session, with their kind); the probe asks for that on purpose.
impl Probe {
    fn as_book(&self) -> BookId {
        BookId::unchecked(self.other)
    }

    fn as_pool(&self) -> PoolId {
        PoolId::unchecked(self.other)
    }

    fn as_reserve(&self) -> ReserveId {
        ReserveId::unchecked(self.other)
    }
}

impl Strategy for Probe {
    type Watch = Perp;

    // The task's own perp: a probe, run on whichever perp its check names.
    fn start(&mut self, session: &Session) -> Result<PerpId, Unresolved> {
        log(&format!("session {session:?}"));
        let perp = session.task_perp()?;
        self.base = perp
            .units(1.0)
            .max(Size::new(1).expect("one lot is in range"));
        self.other = session
            .venues
            .get(1)
            .map_or(perp.id.venue(), |venue| venue.id);
        Ok(perp.id)
    }

    fn step(&mut self, now: &Now, perp: &Perp, intents: &mut Intents) {
        log(&format!("now {now:?}"));
        log(&format!("perp {perp:?}"));
        match now.step {
            0 => {
                first_orders(self, now, perp, intents);
                note("raw", intents.raw(open_position()));
                note("raw cyclic", intents.raw(cyclic()));
            }
            3 => reduce_only_and_on_another_venue(self, now, perp, intents),
            4 => {
                note("cancel all", intents.on(perp).cancel_all());
                note("flat", intents.on(perp).target(Position::FLAT));
            }
            5 => note("cycle", intents.on(self.as_pool()).cycle([0xab; 32])),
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
pub fn first_orders(probe: &Probe, now: &Now, perp: &Perp, intents: &mut Intents) {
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
    note("cancel all", intents.on(main).tx(tx).cancel_all());
    // Bought now or never: a market order bounded by the price.
    note(
        "ioc bid",
        intents
            .on(main)
            .ioc()
            .client_id(1)
            .bid(mark.up_by_floor(pct(2)), base(probe, 2)),
    );
    // Reduce-only: the buy above may not fill, so it doesn't count.
    note(
        "reduce-only sell",
        intents
            .on(main)
            .reduce_only()
            .take(Side::Ask, base(probe, 5), mark.down_by_ceil(pct(2))),
    );
    // Rests, far below the book.
    note(
        "post-only bid",
        intents
            .on(main)
            .post_only()
            .client_id(2)
            .bid(below(best_bid, mark, pct(5)), base(probe, 1)),
    );
    // Would take the best bid: not placed, and failed.
    note(
        "crossing ask",
        intents.on(main).post_only().ask(best_bid, base(probe, 1)),
    );
    // Reduce-only, resting, until a slot.
    let expiry = now.slot + 100;
    note(
        "reduce-only ask",
        intents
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
        intents
            .on(main)
            .target_with(Position::long(base(probe, 3)), share),
    );
    every_other_kind(probe, now, perp, intents);
}

/// One order of every kind that isn't a book order, on the other venue.
fn every_other_kind(probe: &Probe, now: &Now, perp: &Perp, intents: &mut Intents) {
    let mark = perp.mark;
    let (book, pool, reserve) = (probe.as_book(), probe.as_pool(), probe.as_reserve());
    note(
        "other venue buy",
        intents
            .on(book)
            .buy(base(probe, 1), mark.up_by_floor(pct(2))),
    );
    if let Some(rfq) = now.rfqs.iter().next() {
        note(
            "respond",
            intents
                .on(rfq)
                .expires(now.slot + 5)
                .respond(Some(mark), None, None),
        );
    }
    note("cancel by id", intents.on(perp).cancel(2));
    // A hundred quote units, in the pools' atoms: refused where the venue
    // isn't in the pools' units.
    let quote =
        Money::new(QUOTE_UNITS_IN_POOL_ATOMS * 100).expect("a hundred quote units is in range");
    note(
        "quote swap",
        intents.on(pool).swap(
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
        intents
            .on(pool)
            .add_liquidity(base(probe, 1), quote, Some(range), None, None),
    );
    note(
        "add to a position",
        intents.on(pool).add_liquidity(
            base(probe, 1),
            quote,
            None,
            Some(0),
            Some(LiquidityShape::BidAsk),
        ),
    );
    note(
        "remove liquidity",
        intents
            .on(pool)
            .remove_liquidity(None, Bps::ZERO, Some(base(probe, 1).half()), None),
    );
    note(
        "deposit",
        intents.on(reserve).deposit(Some(base(probe, 10))),
    );
    note("withdraw", intents.on(reserve).withdraw(None));
    note("borrow", intents.on(reserve).borrow(Some(base(probe, 5))));
    note("repay", intents.on(reserve).repay(None));
    let obligation = Address([0; 32]);
    note(
        "liquidate",
        intents.on(reserve).liquidate(
            obligation,
            ReserveId::unchecked(perp.venue.venue()),
            base(probe, 1),
            Some(base(probe, 1).half()),
        ),
    );
    // An atomic group: a price push, a flash loan and a swap, which land
    // together or not at all.
    let group = intents.atomic(None, |route| {
        route.on(reserve).push_price();
        route.on(reserve).flash(base(probe, 2));
        route.on(pool).swap(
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
    intents: &mut Intents,
) {
    let mark = perp.mark;
    let expiry = now.slot + 100;
    note(
        "reduce-only ask",
        intents
            .on(perp)
            .reduce_only()
            .expires(expiry)
            .ask(mark.up_by_floor(pct(10)), base(probe, 2)),
    );
    note(
        "other venue swap",
        intents.on(probe.as_pool()).swap(
            Side::Ask,
            SwapAmount::Base(perp.cap),
            mark.down_by_ceil(pct(10)),
        ),
    );
    note(
        "buy past the cap",
        intents
            .on(perp)
            .buy(base(probe, 80), mark.up_by_floor(pct(2))),
    );
    note(
        "far post-only ask",
        intents
            .on(perp)
            .post_only()
            .expires(expiry)
            .ask(mark.up_by_floor(pct(20)), base(probe, 1)),
    );
}

mtx_kit::export!(Probe);
