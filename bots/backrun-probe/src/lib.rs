//! A probe of `backrun-sol-usdc` (RFD 0005, task 2): on a trigger step (a
//! whale's chunk has just landed, its slot still open), it reads both pools,
//! sizes the SOL→USDC→SOL cycle that profits most on the kit's exact
//! quotes, and sends it as one atomic group of two swaps:
//!
//! 1. sell SOL into the pool that prices it higher, for at least what the
//!    quote gives;
//! 2. buy SOL back from the other with exactly that USDC, for at least the
//!    SOL sold plus the tip and a little: the route's least profit.
//!
//! It tips half the profit it expects, as a Jito bundle, so a group that
//! loses the race fails unpaid. Off trigger steps it does nothing. Its log
//! says what became of every group.
//!
//! It watches its two pools through the kit's
//! [`Pools`](mtx_kit::decide::watch::pools::Pools), which reads each pool
//! and what its exact quote needs, and quotes as the program does.

use mtx_kit::{
    decide::watch::pools::{Pool, Pools, PoolsSource, Way},
    log,
    prelude::*,
    serde_json,
};

/// The share of the expected profit it tips.
const TIP_SHARE: f64 = 0.5;
/// What it keeps above the tip at least, in SOL: the group's fees.
const FEE_SOL: f64 = 0.0001;
/// The least profit it sends for, in SOL.
const MIN_PROFIT_SOL: f64 = 0.005;
/// The share of its SOL a cycle may sell.
const WALLET_SHARE: f64 = 0.95;
/// Golden-section steps over the cycle's size.
const SEARCH_STEPS: u32 = 60;
/// The least a cycle puts in, in atoms: 0.001 SOL.
const SOL_IN_MIN_ATOMS: f64 = 1e6;
const SOL_ATOMS: f64 = 1e9;
const USDC_ATOMS: f64 = 1e6;
/// The pools' units (`Scale::POOL`): a billionth of a token per atom of
/// the sheet, so a USDC atom (a millionth) is a thousand of them.
const SHEET_ATOMS_PER_USDC_ATOM: u64 = 1_000;
/// The pools' ticks: a billionth of a USDC a SOL.
const TICKS_PER_USDC: f64 = 1e9;

/// A cycle: `sol_in` atoms sold into pool `high`, the `usdc` atoms it gives
/// spent on pool `low`, which gives `sol_out` atoms back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cycle {
    pub high: usize,
    pub low: usize,
    pub sol_in: u64,
    pub usdc: u64,
    pub sol_out: u64,
}

impl Cycle {
    /// What it makes before tips and fees, in SOL.
    pub fn profit_sol(&self) -> f64 {
        (self.sol_out as f64 - self.sol_in as f64) / SOL_ATOMS
    }
}

/// The cycle of `sol_in` atoms through `pools`, from the dearer pool to the
/// cheaper.
pub fn cycle_of(pools: &[&Pool; 2], sol_in: u64) -> Option<Cycle> {
    let (high, low) = match pools[0].mid() >= pools[1].mid() {
        true => (0, 1),
        false => (1, 0),
    };
    let usdc = pools[high].quote_exact_in(Way::BaseIn, sol_in)?;
    let sol_out = pools[low].quote_exact_in(Way::QuoteIn, usdc)?;
    Some(Cycle {
        high,
        low,
        sol_in,
        usdc,
        sol_out,
    })
}

/// The cycle of at most `max_in` atoms that profits most, by golden-section
/// search: profit is concave in the size, as each pool's price moves
/// against the cycle while it trades. `None` when no size profits.
pub fn best(pools: &[&Pool; 2], max_in: u64) -> Option<Cycle> {
    let profit = |sol_in: u64| {
        cycle_of(pools, sol_in).map_or(i128::MIN, |c| i128::from(c.sol_out) - i128::from(c.sol_in))
    };
    let ratio = (5f64.sqrt() - 1.0) / 2.0;
    let (mut lo, mut hi) = (SOL_IN_MIN_ATOMS, max_in as f64);
    if hi <= lo {
        return None;
    }
    for _ in 0..SEARCH_STEPS {
        let a = hi - ratio * (hi - lo);
        let b = lo + ratio * (hi - lo);
        if profit(a as u64) >= profit(b as u64) {
            hi = b;
        } else {
            lo = a;
        }
    }
    cycle_of(pools, ((lo + hi) / 2.0) as u64).filter(|c| c.sol_out > c.sol_in)
}

mtx_kit::watches! {
    /// What a step reads: both pools, ready to quote, and the wrapped SOL
    /// the probe holds.
    pub struct Watched, sources WatchedSources {
        pools: Pools,
        sol: Holdings,
    }
}

/// The session's two pools, by venue, and the SOL mint they trade.
#[derive(Debug, Clone, Copy)]
pub struct Keys {
    pub venues: [VenueId; 2],
    pub sol: Address,
}

/// The probe: out of a session that doesn't give it two pools, it holds
/// no keys and does nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct Probe {
    keys: Option<Keys>,
}

/// The session's two pools and their base mint, from its venue metadata,
/// and its lookup table for the log.
fn pools_of(session: &Session) -> Result<Keys, String> {
    let venue: serde_json::Value =
        serde_json::from_str(&session.metadata).map_err(|e| e.to_string())?;
    let mut venues = Vec::with_capacity(2);
    let mut ids = Vec::with_capacity(2);
    for p in venue["pools"].as_array().into_iter().flatten() {
        let id = p["id"].as_str().unwrap_or_default();
        venues.push(
            session
                .venue(id)
                .ok_or_else(|| format!("a pool the session doesn't list: {id}"))?,
        );
        ids.push(id.to_string());
    }
    let venues: [VenueId; 2] = venues.try_into().map_err(|found: Vec<VenueId>| {
        format!("two pools to cycle through, not {}", found.len())
    })?;
    let sol = venue["pools"][0]["base_mint"]
        .as_str()
        .and_then(|text| Address::from_base58(text).ok())
        .ok_or("the pools' base mint")?;
    log(&format!(
        "pools {}, lookup table {}",
        ids.join(", "),
        venue["lookup_table"]
    ));
    Ok(Keys { venues, sol })
}

impl Strategy for Probe {
    type Watch = Watched;

    /// The session's pools, from its venue metadata; a session that names
    /// fewer or more than two leaves the probe out.
    fn start(&mut self, session: &Session) {
        self.keys = match pools_of(session) {
            Ok(keys) => Some(keys),
            Err(why) => {
                log(&format!("out of the session: {why}"));
                None
            }
        };
    }

    /// Both pools and the SOL held; nothing out of the session.
    fn watch(&self, _: &Session) -> WatchedSources {
        let mut sources = WatchedSources {
            pools: PoolsSource::default(),
            sol: HoldingsSource {
                owner: None,
                mint: Address::default(),
            },
        };
        if let Some(keys) = &self.keys {
            for (index, venue) in keys.venues.iter().enumerate() {
                // Two places, within the watch's twelve: a set can't fail.
                let _ = sources.pools.set(index, Some(*venue));
            }
            sources.sol.mint = keys.sol;
        }
        sources
    }

    fn step(&mut self, now: &Now, watched: &Watched, orders: &mut Orders) {
        if let Some(keys) = &self.keys {
            step(keys, now, watched, orders);
        }
    }

    fn holds(&self) -> bool {
        self.keys
            .is_none_or(|keys| keys.venues[0] != keys.venues[1])
    }
}

/// Both pools as read this step; `None` when either can't be.
fn read_pools(watched: &Watched) -> Option<[&Pool; 2]> {
    let pools = watched.pools.value.as_ref().ok()?;
    let first = pools.get(0)?.as_ref().ok()?;
    let second = pools.get(1)?.as_ref().ok()?;
    Some([first, second])
}

/// On a trigger step, the best cycle, tipped half its profit, as one
/// atomic group; nothing on any other step.
fn step(keys: &Keys, now: &Now, watched: &Watched, orders: &mut Orders) {
    for send in now.sends.iter() {
        log(&format!(
            "step {} sent: {:?} at {:?}: {:?} slot {:?} fee {:?} tip {:?}",
            send.step, send.source, send.venue, send.state, send.slot, send.fee, send.tip
        ));
    }
    let Some(trigger) = &now.trigger else {
        return;
    };
    let k = now.step;
    let Some(pools) = read_pools(watched) else {
        log(&format!("step {k}: couldn't read the pools"));
        return;
    };
    // The wallet's wrapped SOL, in lamports, as the grader counts it: over
    // all its token accounts. Unread, it has none to put in.
    let held = watched.sol.value.map_or(0, |held| held.amount.get()) as f64 / SOL_ATOMS;
    let max_in = (held * WALLET_SHARE * SOL_ATOMS) as u64;
    let gap_bps =
        (pools[0].mid().max(pools[1].mid()) / pools[0].mid().min(pools[1].mid()) - 1.0) * 10_000.0;
    let traded = format!(
        "trigger at slot {} ({:?} {} lots on {:?})",
        trigger.slot,
        trigger.side,
        trigger.size.get(),
        trigger.venue
    );
    let Some(cycle) = best(&pools, max_in) else {
        log(&format!(
            "step {k}: {traded}, gap {gap_bps:.1} bp: no cycle pays"
        ));
        return;
    };
    let profit = (cycle.sol_out - cycle.sol_in) as f64 / SOL_ATOMS;
    if profit < MIN_PROFIT_SOL {
        log(&format!(
            "step {k}: gap {gap_bps:.1} bp, best cycle {profit:.5} SOL: too small"
        ));
        return;
    }
    let tip_sol = profit * TIP_SHARE;
    let (sol, usdc) = (
        cycle.sol_in as f64 / SOL_ATOMS,
        cycle.usdc as f64 / USDC_ATOMS,
    );
    log(&format!(
        "step {k} (slot {}): {traded}, gap {gap_bps:.1} bp: cycle {sol:.4} SOL -> {usdc:.2} USDC -> {:.4} SOL on pool {} then {}, profit {profit:.5} SOL, tip {tip_sol:.5}",
        now.slot,
        cycle.sol_out as f64 / SOL_ATOMS,
        cycle.high,
        cycle.low,
    ));
    if let Err(refusal) = send(keys, cycle, tip_sol, orders) {
        log(&format!(
            "step {k}: the orders refused the cycle: {refusal}"
        ));
    }
}

/// The cycle's two swaps. The sale gives exactly the USDC the buy spends,
/// for at most the SOL quoted (mandate v0.3.0 allows $5 of USDC after any
/// transaction: a better price sells less SOL rather than leaving USDC
/// behind); the buy must give back the SOL sold, the tip and the fees.
/// Limits round looser by under a tick (a billionth of a USDC).
///
/// Built with `split` (`just backrun-smoke`'s check of mandate v0.3.0's
/// rule 11), the buy goes as a transaction of its own in the same step:
/// between the two the wallet holds the sale's USDC, and the rule breaks.
fn send(keys: &Keys, cycle: Cycle, tip_sol: f64, orders: &mut Orders) -> Result<(), Refusal> {
    let (sol, usdc) = (
        cycle.sol_in as f64 / SOL_ATOMS,
        cycle.usdc as f64 / USDC_ATOMS,
    );
    let sell_limit = usdc * (1.0 - 1e-9) / sol;
    let buy_limit = usdc / (sol + tip_sol + FEE_SOL);
    let sell_price =
        Price::new((sell_limit * TICKS_PER_USDC).floor() as u64).map_err(|_| Refusal::ZeroPrice)?;
    let buy_price =
        Price::new((buy_limit * TICKS_PER_USDC).ceil() as u64).map_err(|_| Refusal::ZeroPrice)?;
    let atoms = cycle
        .usdc
        .checked_mul(SHEET_ATOMS_PER_USDC_ATOM)
        .and_then(|atoms| Money::new(atoms).ok())
        .ok_or(Refusal::Full)?;
    let tx = TxOptions {
        tip: Some((tip_sol * SOL_ATOMS) as u64),
        ..TxOptions::default()
    };
    let (high, low) = (keys.venues[cycle.high], keys.venues[cycle.low]);
    if cfg!(feature = "split") {
        orders
            .atomic(Some(tx), |route| {
                route
                    .on(high)
                    .swap(Side::Ask, SwapAmount::Quote(atoms), sell_price);
            })
            .checked()?;
        return orders
            .on(low)
            .tx(tx)
            .swap(Side::Bid, SwapAmount::Quote(atoms), buy_price)
            .checked()
            .map(drop);
    }
    // A refused swap refuses the group: both land, or neither is sent.
    orders
        .atomic(Some(tx), |route| {
            route
                .on(high)
                .swap(Side::Ask, SwapAmount::Quote(atoms), sell_price);
            route
                .on(low)
                .swap(Side::Bid, SwapAmount::Quote(atoms), buy_price);
        })
        .checked()
}

mtx_kit::export!(Probe);
