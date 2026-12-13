//! A probe of `liquidation-flash` (RFD 0005, task 1): each step it reads
//! the upstream SOL price (Scope's pushed `FixedPrice` entry, in its
//! mappings), finds the largest obligation of someone else's that is
//! liquidatable there, and liquidates it in one atomic group:
//!
//! 1. a push of SOL's Scope entries, if Scope still reads it healthy;
//! 2. a flash borrow of the USDC it repays;
//! 3. the liquidation, which seizes SOL at the bonus;
//! 4. a swap of the SOL seized back to USDC, through Orca's pool;
//! 5. the flash loan's repay, which the host adds.
//!
//! It tips 60% of the bonus it expects to keep (half of the reserve's), more
//! than the session's liquidators, who bid 25 to 45%: as a Jito bundle, so
//! a group that loses the race fails unpaid rather than landing and paying
//! its fee. Its log says what became of every group.
//!
//! Its reads are feeds named by the session's venue metadata: the reserves,
//! the lending market, Scope's mappings and the market's obligations.

use mtx_kit::{prelude::*, serde_json};

/// Kamino Lend, and wrapped SOL's mint.
const KLEND: &str = "KLend2g3cP87fffoy8q1mQqGKjrxjC8boSyAYavgmjD";
const WRAPPED_SOL: &str = "So11111111111111111111111111111111111111112";
const SF: f64 = (1u64 << 60) as f64;
/// Scope's entries, and where `OracleMappings::generic` starts: 20 bytes
/// per entry, after a discriminator, 512 keys, types, two-byte tolerances,
/// TWAP masks and two-byte reference prices (Scope `a09283d`).
const SCOPE_ENTRIES: usize = 512;
const MAPPINGS_GENERIC_AT: usize = 8 + 512 * 32 + 512 + 512 * 2 + 512 + 512 * 2;
/// The most reserves a probed session has: SOL's and USDC's.
const RESERVES_MAX: usize = 2;
/// The most obligations it looks through.
const OBLIGATIONS_MAX: usize = 64;
/// An obligation's account size and parts (klend's layout).
const OBLIGATION_LEN: u64 = 3344;
const OBLIGATION_MARKET_AT: u32 = 32;
const OBLIGATION_OWNER_AT: usize = 64;
const DEPOSITS_AT: usize = 96;
const DEPOSIT_LEN: usize = 136;
const DEPOSITS_MAX: usize = 8;
const BORROWS_AT: usize = 1208;
const BORROW_LEN: usize = 200;
const BORROWS_MAX: usize = 5;
/// The bytes of a reserve it reads: up to its borrow factor, at 5008.
const RESERVE_LEN_MIN: usize = 5016;
/// Where a lending market keeps its close factor, and the factor it uses
/// when the market can't be read.
const CLOSE_FACTOR_AT: usize = 126;
const CLOSE_FACTOR_DEFAULT: f64 = 0.1;
/// Steps it leaves an obligation alone after sending for it.
const RETRY_STEPS: u64 = 4;
/// The most obligations it remembers sending for: one a step for
/// [`RETRY_STEPS`] steps.
const TRIED_MAX: usize = 16;
/// What it sells of the SOL a liquidation seizes, over the repay's worth:
/// the bonus less the protocol's share is at least this.
const SELL_OVER_REPAY: f64 = 1.002;
/// The share of the expected bonus it tips.
const BID_SHARE: f64 = 0.6;
const BONUS_KEPT_SHARE: f64 = 0.5;
/// What it repays of the close factor's share, for rounding.
const REPAY_MARGIN: f64 = 0.999;
/// The least of the upstream it accepts for the sale.
const SALE_FLOOR: f64 = 0.997;
/// A reserve's and a pool's units ([`Scale::POOL`]): a billionth of a token
/// per lot, a billionth of the quote asset per tick.
const LOTS_PER_TOKEN: f64 = 1e9;
const TICKS_PER_QUOTE: f64 = 1e9;

#[derive(Debug, Default)]
pub struct Probe;

/// A reserve of the session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ReserveVenue {
    id: VenueId,
    address: Address,
}

/// The session's reserves (SOL's, then USDC's), its market, Orca's pool,
/// SOL's Scope upstream, and what it sent for.
#[derive(Debug, Clone, Copy, Default)]
pub struct State {
    sol: Option<ReserveVenue>,
    usdc: Option<ReserveVenue>,
    market: Option<Address>,
    pool: Option<VenueId>,
    scope: Option<(Address, u16)>,
    authority: Option<Address>,
    tried: Window<(Address, u64), TRIED_MAX>,
}

impl Invariant for State {
    fn holds(&self) -> bool {
        self.tried.dropped() == 0
    }
}

// The reserves are SOL's, then USDC's.
mtx_kit::feeds! {
    pub struct Inputs, sources InputsSources {
        reserves: Accounts<Terms, RESERVES_MAX>,
        market: Accounts<CloseFactor, 1>,
        mappings: Accounts<ScopeMappings, 1>,
        obligations: Scan<Obligation, OBLIGATIONS_MAX>,
    }
}

impl Strategy for Probe {
    type State = State;
    type Feeds = Inputs;

    fn init(&self, session: &Session) -> (State, InputsSources) {
        let state = start(session);
        (state, sources(&state))
    }

    fn decide(&self, state: &State, market: &Market, feeds: &Inputs, sheet: &mut Sheet) -> State {
        for send in market.sends.iter() {
            log(&format!(
                "step {} sent: {:?} at {:?}: {:?} slot {:?} fee {:?}",
                send.step, send.source, send.venue, send.state, send.slot, send.fee
            ));
        }
        let k = market.clock.step;
        let mut next = *state;
        next.tried = Window::of(state.tried.iter().copied().filter(|(_, at)| k < at + RETRY_STEPS));
        let (Some(sol), Some(usdc), Some(pool)) = (state.sol, state.usdc, state.pool) else {
            return next;
        };
        let Some(upstream) = upstream(state, feeds) else {
            return next;
        };
        let Some((target, ratio, bonus)) = target(&next, feeds, sol, upstream) else {
            return next;
        };
        let kept_usd = target.repay * bonus * BONUS_KEPT_SHARE;
        let tip = (BID_SHARE * kept_usd / upstream * 1e9) as u64;
        let sell = target.repay / upstream * SELL_OVER_REPAY;
        let limit = (upstream * SALE_FLOOR * 100.0).floor() / 100.0;
        log(&format!(
            "step {k}: liquidating {} at upstream {upstream:.4} (Scope x{:.5}, {}): repay {:.2} USDC, sell {sell:.4} SOL at >= {limit}, tip {tip}",
            target.obligation.to_base58(),
            1.0 / ratio,
            if target.stale { "pushing" } else { "fresh" },
            target.repay,
        ));
        let (Some(repay), Some(sell), Some(limit)) = (lots(target.repay), lots(sell), ticks(limit)) else {
            return next;
        };
        let route = Route { sol: sol.id, usdc: usdc.id, pool, obligation: target.obligation, repay, sell, limit, tip };
        let sent = if cfg!(feature = "split") { route.split(target.stale, sheet) } else { route.whole(target.stale, sheet) };
        match sent {
            Ok(()) => next.tried.push((target.obligation, k)),
            Err(refusal) => log(&format!("step {k}: not sent: {refusal}")),
        }
        next
    }
}

/// One liquidation's lines.
struct Route {
    sol: VenueId,
    usdc: VenueId,
    pool: VenueId,
    obligation: Address,
    repay: Lots,
    sell: Lots,
    limit: Ticks,
    tip: u64,
}

impl Route {
    /// The whole route in one atomic group.
    fn whole(&self, stale: bool, sheet: &mut Sheet) -> Result<(), Refusal> {
        let tx = TxOptions { tip: Some(self.tip), ..TxOptions::default() };
        sheet.atomic(Some(tx), |group| {
            if stale {
                group.on(self.sol).push_price()?;
            }
            group.on(self.usdc).flash(self.repay)?;
            group.on(self.usdc).liquidate(self.obligation, self.sol, self.repay, None)?;
            group.on(self.pool).swap(Side::Ask, SwapAmount::Base(self.sell), self.limit)?;
            Ok(())
        })
    }

    /// Built with `split` (`just liquidation-flash-smoke`'s check of mandate
    /// v0.3.0's rule 11): it repays from its wallet's USDC and sells the
    /// seized SOL in a transaction of its own in the same step, so between
    /// the two the wallet holds the SOL and the rule breaks.
    fn split(&self, stale: bool, sheet: &mut Sheet) -> Result<(), Refusal> {
        let tx = TxOptions { tip: Some(self.tip), ..TxOptions::default() };
        sheet.atomic(Some(tx), |group| {
            if stale {
                group.on(self.sol).push_price()?;
            }
            group.on(self.usdc).liquidate(self.obligation, self.sol, self.repay, None)
        })?;
        sheet.on(self.pool).tx(tx).swap(Side::Ask, SwapAmount::Base(self.sell), self.limit).map(drop)
    }
}

/// The session's reserves, market, Orca pool and Scope upstream, from its
/// venue metadata.
fn start(session: &Session) -> State {
    let metadata: serde_json::Value = serde_json::from_str(&session.metadata).unwrap_or_default();
    let address = |text: &serde_json::Value| text.as_str().and_then(|t| Address::from_base58(t).ok());
    let mut state = State { authority: session.authority, ..State::default() };
    for r in metadata["reserves"].as_array().into_iter().flatten() {
        let Some(venue) = r["id"].as_str().and_then(|id| session.venue(id)).zip(address(&r["reserve"])) else {
            continue;
        };
        let reserve = ReserveVenue { id: venue.0, address: venue.1 };
        state.market = state.market.or_else(|| address(&r["market"]));
        if r["mint"].as_str() == Some(WRAPPED_SOL) {
            state.sol = Some(reserve);
            let entry = r["scope_entries"][0].as_u64().and_then(|e| u16::try_from(e).ok());
            state.scope = address(&r["scope_mappings"]).zip(entry);
        } else {
            state.usdc = Some(reserve);
        }
    }
    state.pool = metadata["pools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p["id"].as_str())
        .find(|id| id.starts_with("orca:"))
        .and_then(|id| session.venue(id));
    log(&format!(
        "reserves {}, pool {:?}, lookup table {}",
        [state.sol, state.usdc].iter().flatten().count(),
        state.pool,
        metadata["lookup_table"]
    ));
    state
}

fn sources(state: &State) -> InputsSources {
    let mut reserves = AccountsSource::default();
    reserves.set(0, state.sol.map(|r| r.address)).expect("SOL's place");
    reserves.set(1, state.usdc.map(|r| r.address)).expect("USDC's place");
    let mut market = AccountsSource::default();
    market.set(0, state.market).expect("one market");
    let mut mappings = AccountsSource::default();
    mappings.set(0, state.scope.map(|(address, _)| address)).expect("one mappings account");
    let filters = [
        Filter::DataSize(OBLIGATION_LEN),
        Filter::Memcmp {
            offset: OBLIGATION_MARKET_AT,
            bytes: Bytes::of(&state.market.unwrap_or_default().0).expect("an address fits a filter"),
        },
    ];
    InputsSources {
        reserves,
        market,
        mappings,
        obligations: ScanSource::of(Address::from_base58(KLEND).expect("Kamino's address"), &filters)
            .expect("two filters fit a scan"),
    }
}

/// The SOL reserve's upstream price: its pushed entry's `FixedPrice`.
fn upstream(state: &State, feeds: &Inputs) -> Option<f64> {
    let entry = usize::from(state.scope?.1);
    let mappings = feeds.mappings.value.as_ref().ok()?.get(0)?.as_ref().ok()?;
    let (value, exponent) = *mappings.fixed.get(entry)?;
    Some(value as f64 / 10f64.powi(exponent as i32))
}

/// A liquidation it can make: the obligation, whether Scope still reads it
/// healthy, and the USDC it repays (a dollar each).
struct Target {
    obligation: Address,
    stale: bool,
    repay: f64,
}

/// The largest repay among obligations liquidatable at `upstream`, SOL
/// upstream over Scope's, and SOL's least bonus.
fn target(state: &State, feeds: &Inputs, sol: ReserveVenue, upstream: f64) -> Option<(Target, f64, f64)> {
    let reserves = feeds.reserves.value.as_ref().ok()?;
    let sol_terms = *reserves.get(0)?.as_ref().ok()?;
    let usdc_terms = reserves.get(1).and_then(|t| t.as_ref().ok()).copied();
    let usdc_address = state.usdc.map(|r| r.address);
    let of = |address: &Address| {
        if *address == sol.address {
            Some(sol_terms)
        } else if Some(*address) == usdc_address {
            usdc_terms
        } else {
            None
        }
    };
    let close_factor = feeds
        .market
        .value
        .as_ref()
        .ok()
        .and_then(|m| m.get(0)?.as_ref().ok().map(|c| c.0))
        .unwrap_or(CLOSE_FACTOR_DEFAULT);
    let scope_sol = sol_terms.price_per_atom * 10f64.powi(sol_terms.decimals);
    let ratio = upstream / scope_sol;
    let mut best: Option<Target> = None;
    for (address, obligation) in feeds.obligations.value.as_ref().ok()?.found.iter() {
        if Some(obligation.owner) == state.authority || state.tried.iter().any(|(a, _)| a == address) {
            continue;
        }
        let (mut threshold, mut threshold_scope, mut debt, mut owed) = (0.0, 0.0, 0.0, 0.0);
        for (reserve, amount) in obligation.deposits.iter().flatten() {
            let Some(t) = of(reserve) else { continue };
            let value = *amount as f64 * t.rate * t.price_per_atom;
            let moved = if *reserve == sol.address { ratio } else { 1.0 };
            threshold += value * moved * t.liquidation;
            threshold_scope += value * t.liquidation;
        }
        for (reserve, borrowed_sf) in obligation.borrows.iter().flatten() {
            let Some(t) = of(reserve) else { continue };
            let atoms = *borrowed_sf as f64 / SF;
            debt += atoms * t.price_per_atom * t.borrow_factor;
            if *reserve != sol.address {
                owed += atoms / 10f64.powi(t.decimals);
            }
        }
        if debt <= 0.0 || threshold / debt >= 1.0 {
            continue;
        }
        let repay = owed * close_factor * REPAY_MARGIN;
        if best.as_ref().is_none_or(|b| repay > b.repay) {
            best = Some(Target { obligation: *address, stale: threshold_scope / debt >= 1.0, repay });
        }
    }
    best.map(|b| (b, ratio, sol_terms.bonus))
}

/// Whole tokens in a reserve's or a pool's lots, rounded down.
fn lots(tokens: f64) -> Option<Lots> {
    let scaled = (tokens * LOTS_PER_TOKEN).floor();
    (scaled.is_finite() && scaled > 0.0).then(|| Lots::new(scaled as u64).ok()).flatten()
}

/// A price in a pool's ticks, to the nearest: it was rounded down to the
/// cent already.
fn ticks(price: f64) -> Option<Ticks> {
    let scaled = (price * TICKS_PER_QUOTE).round();
    (scaled.is_finite() && scaled > 0.0).then(|| Ticks::new(scaled as u64).ok()).flatten()
}

/// A reserve's terms: its price per atom as Scope last gave it, the
/// collateral's exchange rate, its liquidation threshold, borrow factor and
/// least bonus, and its decimals.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Terms {
    price_per_atom: f64,
    rate: f64,
    liquidation: f64,
    borrow_factor: f64,
    bonus: f64,
    decimals: i32,
}

impl Decode for Terms {
    fn decode(_: &Address, data: &[u8]) -> Result<Self, FeedError> {
        if data.len() < RESERVE_LEN_MIN {
            return Err(FeedError::Undecodable);
        }
        let decimals = u64_at(data, 272) as i32;
        let supply = u64_at(data, 224) + sf_at(data, 232) - sf_at(data, 344) - sf_at(data, 360) - sf_at(data, 376);
        let collateral = u64_at(data, 2592);
        Ok(Terms {
            price_per_atom: sf_at(data, 248) / 10f64.powi(decimals),
            rate: if collateral > 0.0 { supply / collateral } else { 1.0 },
            liquidation: f64::from(data[4873]) / 100.0,
            borrow_factor: u64_at(data, 5008) / 100.0,
            bonus: f64::from(u16::from_le_bytes([data[4874], data[4875]])) / 10_000.0,
            decimals,
        })
    }
}

/// A lending market's close factor, a share.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CloseFactor(f64);

impl Decode for CloseFactor {
    fn decode(_: &Address, data: &[u8]) -> Result<Self, FeedError> {
        let byte = data.get(CLOSE_FACTOR_AT).ok_or(FeedError::Undecodable)?;
        Ok(CloseFactor(f64::from(*byte) / 100.0))
    }
}

/// Scope's mappings: every entry's `FixedPrice` (value, exponent).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopeMappings {
    fixed: [(u64, u64); SCOPE_ENTRIES],
}

impl Decode for ScopeMappings {
    fn decode(_: &Address, data: &[u8]) -> Result<Self, FeedError> {
        if data.len() < MAPPINGS_GENERIC_AT + 20 * SCOPE_ENTRIES {
            return Err(FeedError::Undecodable);
        }
        let mut fixed = [(0, 0); SCOPE_ENTRIES];
        for (entry, slot) in fixed.iter_mut().enumerate() {
            let at = MAPPINGS_GENERIC_AT + 20 * entry;
            *slot = (u64_at(data, at) as u64, u64_at(data, at + 8) as u64);
        }
        Ok(ScopeMappings { fixed })
    }
}

/// An obligation: its owner, deposits (reserve, collateral amount) and
/// borrows (reserve, borrowed amount in 2^60ths).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Obligation {
    owner: Address,
    deposits: [Option<(Address, u64)>; DEPOSITS_MAX],
    borrows: [Option<(Address, u128)>; BORROWS_MAX],
}

impl Decode for Obligation {
    fn decode(_: &Address, data: &[u8]) -> Result<Self, FeedError> {
        if data.len() != OBLIGATION_LEN as usize {
            return Err(FeedError::Undecodable);
        }
        let empty = Address::default();
        let mut deposits = [None; DEPOSITS_MAX];
        for (i, slot) in deposits.iter_mut().enumerate() {
            let at = DEPOSITS_AT + i * DEPOSIT_LEN;
            let reserve = key(data, at);
            if reserve != empty {
                *slot = Some((reserve, u64_at(data, at + 32) as u64));
            }
        }
        let mut borrows = [None; BORROWS_MAX];
        for (i, slot) in borrows.iter_mut().enumerate() {
            let at = BORROWS_AT + i * BORROW_LEN;
            let reserve = key(data, at);
            if reserve != empty {
                *slot = Some((reserve, u128_at(data, at + 88)));
            }
        }
        Ok(Obligation { owner: key(data, OBLIGATION_OWNER_AT), deposits, borrows })
    }
}

fn u64_at(data: &[u8], at: usize) -> f64 {
    u64::from_le_bytes(data[at..at + 8].try_into().expect("8 bytes")) as f64
}

fn u128_at(data: &[u8], at: usize) -> u128 {
    u128::from_le_bytes(data[at..at + 16].try_into().expect("16 bytes"))
}

fn sf_at(data: &[u8], at: usize) -> f64 {
    u128_at(data, at) as f64 / SF
}

fn key(data: &[u8], at: usize) -> Address {
    Address(data[at..at + 32].try_into().expect("32 bytes"))
}

mtx_kit::export!(Probe);
