//! What the backrun-sol-usdc reference does on a trigger step, and what its
//! informed bot and the ladder's rungs share with it: read both pools
//! exactly, size the SOL→USDC→SOL cycle that profits most through both
//! curves, and send it as one atomic group of two swaps whose last limit is
//! the route's least profit. How much it tips is its [`Bidding`]: the one
//! thing the reference and the informed bot do differently.
//!
//! The pools are Orca's Whirlpool and Raydium's CLMM pool, both SOL/USDC
//! (SOL has 9 decimals and USDC 6), watched through the kit's
//! [`Pools`](mtx_kit::decide::watch::pools::Pools): it reads each pool and
//! what its exact quote needs, and quotes as the program does.

use std::marker::PhantomData;

use mtx_kit::{
    decide::watch::pools::{Pool, Pools, PoolsSource, Way},
    log,
    prelude::*,
    serde_json,
};

/// The share of the profit it expects that the reference tips: what
/// mainnet's winners paid the leader at the median, of their gross (NOTES.md §1: 0% in 7 of
/// 20, about 34% in 6, 50 to 80% in 4, 93% in 3), and what the week's top
/// winner, MriyaN, bid on every win. A principle, not a fit: it knows
/// nothing of the session's searchers. It outbids every searcher in the
/// trigger's slot that pays less per unit, a tip or a priority fee, and
/// keeps two thirds of every race it wins (DESIGN.md, "Calibration").
///
/// Here, beside the search every bot of the task shares, so the ladder's
/// rungs that bid as the reference does (`fixed-clip`) can't drift from it.
pub const TIP_SHARE: f64 = 0.34;
/// Jito's least tip, in lamports: a bundle that tips less is refused.
pub const MIN_TIP_LAMPORTS: u64 = 1_000;
/// What the group's two transactions pay in base fees, in SOL: the swaps'
/// and the tip's, 5,000 lamports a signature.
pub const FEE_SOL: f64 = 0.000_01;
/// The least profit it sends for, in SOL, after the fees: below it a gap is
/// inside the fee band for any size worth the trouble.
pub const MIN_PROFIT_SOL: f64 = 0.005;
/// The share of its SOL a cycle may put in.
const WALLET_SHARE: f64 = 0.95;
/// Golden-section steps over the cycle's size: 0.618^60 of a 1,500 SOL
/// range is far under an atom.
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

/// What a trigger left to take: the best cycle, on the pools as read.
pub struct Opportunity<'a> {
    pub cycle: Cycle,
    pub pools: &'a [&'a Pool; 2],
    /// The gap between the pools, in basis points.
    pub gap_bps: f64,
}

impl Opportunity<'_> {
    /// What the best cycle makes before tips and fees, in SOL.
    pub fn profit_sol(&self) -> f64 {
        self.cycle.profit_sol()
    }

    /// What a cycle of `sol` SOL would make on the same pools, in SOL: a
    /// rival that trades a fixed clip.
    pub fn profit_of_sol(&self, sol: f64) -> Option<f64> {
        cycle_of(self.pools, (sol * SOL_ATOMS) as u64).map(|c| c.profit_sol())
    }
}

/// How much to pay the leader for a cycle, and how big a cycle to trade:
/// a plain value, built once from the session, that the state carries.
pub trait Bidding: Copy {
    /// The bidding for `session`; `None` when the session doesn't give it
    /// what it bids by, and the bot stays out.
    fn of_session(session: &Session) -> Option<Self>;

    /// A tip, in lamports, or `None` to stay out.
    fn tip(&self, found: &Opportunity) -> Option<u64>;

    /// A fixed clip in SOL in place of the best size: the ladder's
    /// fixed-clip rung, as one mainnet bot traded 200 SOL every time.
    fn clip_sol(&self) -> Option<f64> {
        None
    }
}

mtx_kit::feeds! {
    /// What a step reads: both pools, ready to quote, and the USDC the bot
    /// holds.
    pub struct Reads, sources ReadsSources {
        pools: Pools,
        usdc: Holdings,
    }
}

/// What the backrunner carries from the session: its two pools' venues,
/// and how it bids.
#[derive(Debug, Clone, Copy)]
pub struct Keys<B> {
    pub venues: [VenueId; 2],
    pub bidding: B,
}

impl<B: Bidding> Invariant for Keys<B> {
    fn holds(&self) -> bool {
        self.venues[0] != self.venues[1]
    }
}

/// The backrunner, bidding as `B` says: a strategy of its own.
pub struct Backrun<B>(PhantomData<B>);

impl<B> Default for Backrun<B> {
    fn default() -> Self {
        Backrun(PhantomData)
    }
}

/// The session's two pools and the USDC mint, from its venue metadata.
fn pools_of(session: &Session) -> Result<([VenueId; 2], Address), String> {
    let venue: serde_json::Value =
        serde_json::from_str(&session.metadata).map_err(|e| e.to_string())?;
    let mut venues = Vec::with_capacity(2);
    for p in venue["pools"].as_array().into_iter().flatten() {
        let id = p["id"].as_str().unwrap_or_default();
        venues.push(
            session
                .venue(id)
                .ok_or_else(|| format!("a pool the session doesn't list: {id}"))?,
        );
    }
    let venues: [VenueId; 2] = venues.try_into().map_err(|found: Vec<VenueId>| {
        format!("two pools to cycle through, not {}", found.len())
    })?;
    let usdc = venue["pools"][0]["quote_mint"]
        .as_str()
        .ok_or("the pools' quote mint")?;
    let usdc = Address::from_base58(usdc).map_err(|_| "the pools' quote mint")?;
    Ok((venues, usdc))
}

impl<B: Bidding> Strategy for Backrun<B> {
    type State = Option<Keys<B>>;
    type Feeds = Reads;

    /// The session's pools, from its venue metadata. A session that names
    /// fewer or more than two, or no bidding, leaves the bot out.
    fn init(&self, session: &Session) -> (Option<Keys<B>>, ReadsSources) {
        let mut sources = ReadsSources {
            pools: PoolsSource::default(),
            usdc: HoldingsSource {
                owner: None,
                mint: Address::default(),
            },
        };
        let keys = match (pools_of(session), B::of_session(session)) {
            (Ok((venues, usdc)), Some(bidding)) => {
                sources.usdc.mint = usdc;
                for (index, venue) in venues.iter().enumerate() {
                    // Two places, within the watch's twelve: a set can't fail.
                    let _ = sources.pools.set(index, Some(*venue));
                }
                Some(Keys { venues, bidding })
            }
            (Err(why), _) => {
                log(&format!("out of the session: {why}"));
                None
            }
            (_, None) => {
                log("out of the session: no bidding for it");
                None
            }
        };
        (keys, sources)
    }

    fn decide(
        &self,
        keys: &Option<Keys<B>>,
        market: &Market,
        feeds: &Reads,
        sheet: &mut Sheet,
    ) -> Option<Keys<B>> {
        let keys = (*keys)?;
        step(&keys, market, feeds, sheet);
        Some(keys)
    }
}

/// Both pools as read this step; `None` when either can't be.
fn read_pools(feeds: &Reads) -> Option<[&Pool; 2]> {
    let pools = feeds.pools.value.as_ref().ok()?;
    let first = pools.get(0)?.as_ref().ok()?;
    let second = pools.get(1)?.as_ref().ok()?;
    Some([first, second])
}

/// On a trigger step, the best cycle, tipped as the bidding says, as one
/// atomic group; nothing on any other step.
fn step<B: Bidding>(keys: &Keys<B>, market: &Market, feeds: &Reads, sheet: &mut Sheet) {
    for send in market
        .sends
        .iter()
        .filter(|s| matches!(s.source, SendSource::Line(_)))
    {
        log(&format!(
            "step {} sent at {:?}: {:?} slot {:?} tip {:?}",
            send.step, send.venue, send.state, send.slot, send.tip
        ));
    }
    let Some(trigger) = &market.trigger else {
        return;
    };
    let k = market.clock.step;
    let Some(pools) = read_pools(feeds) else {
        log(&format!("step {k}: couldn't read the pools"));
        return;
    };
    // The wallet's SOL, as the host reads it: lamports, so the share is
    // taken in SOL as before.
    let position_sol = market.account.position.get() as f64 / SOL_ATOMS;
    let max_in = (position_sol.max(0.0) * WALLET_SHARE * SOL_ATOMS) as u64;
    let mids = [pools[0].mid(), pools[1].mid()];
    let cheap = mids[0].min(mids[1]);
    let gap_bps = (mids[0].max(mids[1]) / cheap - 1.0) * 10_000.0;
    let sized = match keys.bidding.clip_sol() {
        Some(clip) => cycle_of(&pools, ((clip * SOL_ATOMS) as u64).min(max_in))
            .filter(|c| c.sol_out > c.sol_in),
        None => best(&pools, max_in),
    };
    let traded = format!(
        "{:?} {} lots on {:?}",
        trigger.side,
        trigger.size.get(),
        trigger.venue
    );
    let Some(cycle) = sized else {
        log(&format!(
            "step {k}: {traded}, gap {gap_bps:.1} bp: no cycle pays"
        ));
        return;
    };
    let found = Opportunity {
        cycle,
        pools: &pools,
        gap_bps,
    };
    let profit = found.profit_sol() - FEE_SOL;
    if profit < MIN_PROFIT_SOL {
        log(&format!(
            "step {k}: gap {gap_bps:.1} bp, best cycle {profit:.5} SOL: too small"
        ));
        return;
    }
    let Some(tip_lamports) = keys.bidding.tip(&found) else {
        log(&format!(
            "step {k}: gap {gap_bps:.1} bp, best cycle {profit:.5} SOL: stays out"
        ));
        return;
    };
    let tip_lamports = tip_lamports.max(MIN_TIP_LAMPORTS);
    let tip_sol = tip_lamports as f64 / SOL_ATOMS;
    if tip_sol >= profit {
        return;
    }
    let held = feeds.usdc.value.map_or(0, |held| held.amount.get());
    match send(keys, cycle, tip_lamports, held, sheet) {
        Ok(()) => log(&format!(
            "step {k} (slot {}): {traded}, gap {gap_bps:.1} bp: {:.3} SOL into pool {} then {}, profit {profit:.5} SOL, tip {tip_sol:.5}",
            market.clock.slot,
            cycle.sol_in as f64 / SOL_ATOMS,
            cycle.high,
            cycle.low,
        )),
        Err(refusal) => log(&format!("step {k}: the sheet refused the cycle: {refusal}")),
    }
}

/// The cycle as one atomic group of two swaps, a bundle with its tip: the
/// sale sells SOL for exactly the USDC it was quoted, at no more than the
/// SOL quoted, and the buy spends exactly that USDC (and the `held_atoms`
/// left from before) for at least the SOL sold, the tip and the fees back.
/// Mandate v0.3.0 allows $5 of USDC after any transaction: when the pool
/// has moved its way, the sale sells less SOL rather than leaving USDC
/// behind. The group asks for the compute units its simulation used and a
/// margin (the host's default): a bundle ranks by its bid per requested
/// unit. Limits round looser by under a tick (a billionth of a USDC):
/// the quote itself is exact, and the last limit keeps the tip and fees.
fn send<B>(
    keys: &Keys<B>,
    cycle: Cycle,
    tip_lamports: u64,
    held_atoms: u64,
    sheet: &mut Sheet,
) -> Result<(), Refusal> {
    assert!(cycle.sol_out > cycle.sol_in, "a cycle that profits");
    let (sol, usdc) = (
        cycle.sol_in as f64 / SOL_ATOMS,
        cycle.usdc as f64 / USDC_ATOMS,
    );
    let tip_sol = tip_lamports as f64 / SOL_ATOMS;
    let sell_limit = usdc * (1.0 - 1e-9) / sol;
    // The buy's worst average price is the cycle's: spending the surplus
    // too at that price still brings back the SOL sold, the tip and the
    // fees.
    let buy_limit = usdc / (sol + tip_sol + FEE_SOL);
    assert!(sell_limit > 0.0 && buy_limit > 0.0);
    let sell_ticks =
        Ticks::new((sell_limit * TICKS_PER_USDC).floor() as u64).map_err(|_| Refusal::ZeroPrice)?;
    let buy_ticks =
        Ticks::new((buy_limit * TICKS_PER_USDC).ceil() as u64).map_err(|_| Refusal::ZeroPrice)?;
    let sold = quote_atoms(cycle.usdc)?;
    let spent = quote_atoms(cycle.usdc.saturating_add(held_atoms))?;
    let tx = TxOptions {
        tip: Some(tip_lamports),
        ..TxOptions::default()
    };
    let (high, low) = (keys.venues[cycle.high], keys.venues[cycle.low]);
    sheet.atomic(Some(tx), |route| {
        route
            .on(high)
            .swap(Side::Ask, SwapAmount::Quote(sold), sell_ticks)?;
        route
            .on(low)
            .swap(Side::Bid, SwapAmount::Quote(spent), buy_ticks)?;
        Ok(())
    })
}

/// USDC atoms as the sheet's quote atoms (a billionth of a USDC).
fn quote_atoms(usdc_atoms: u64) -> Result<QuoteAtoms, Refusal> {
    let atoms = usdc_atoms
        .checked_mul(SHEET_ATOMS_PER_USDC_ATOM)
        .ok_or(Refusal::Full)?;
    QuoteAtoms::new(atoms).map_err(|_| Refusal::Full)
}
