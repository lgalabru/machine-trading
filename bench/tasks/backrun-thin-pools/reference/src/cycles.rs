//! What the backrun-thin-pools reference does on a trigger step, and what
//! its informed bot and the ladder's rungs share with it: read every pool
//! of the session exactly, list the cycles from SOL back to SOL through the
//! graph of pools, skip those whose fees eat the gap, size the rest on the
//! chained exact quotes, and send the best as one atomic group of swaps
//! whose last limit is the route's least profit. How many legs it looks at
//! and how much it tips are its [`Bidding`]: the reference looks at two and
//! three, the informed bot at up to four.
//!
//! The pools are Orca Whirlpools and Raydium CLMM pools, named by their ids
//! in the mandate's universe ([`POOLS`]) and watched through the kit's
//! [`Pools`](mtx_kit::decide::watch::pools::Pools): it reads each
//! pool, its mints and what its exact quote needs, and quotes as the
//! program does.

use mtx_kit::{
    decide::watch::pools::{POOLS_MAX, Pool, Pools, PoolsSource, Way},
    log,
    prelude::*,
    serde_json,
};

/// Jito's least tip, in lamports: a bundle that tips less is refused.
pub const MIN_TIP_LAMPORTS: u64 = 1_000;
/// What the group's two transactions pay in base fees, in SOL: the swaps'
/// and the tip's, 5,000 lamports a signature.
pub const FEE_SOL: f64 = 0.000_01;
/// The least profit it sends for, in SOL, after the fees: about 14 cents,
/// a sliver of a thin pool's backrun (the research's detector fired above
/// 0.01 SOL; the searchers' least is 0.002 to 0.02).
pub const MIN_PROFIT_SOL: f64 = 0.002;
/// The most legs a cycle has: the research's detector enumerated up to 4.
pub const LEGS_MAX: usize = 4;
/// The most cycles the graph of the watch's [`POOLS_MAX`] pools holds.
const CYCLES_MAX: usize = 4_096;
/// The most tokens the pools trade: two a pool.
const TOKENS_MAX: usize = 2 * POOLS_MAX;
/// The share of its SOL a cycle may put in.
const WALLET_SHARE: f64 = 0.95;
/// Golden-section steps over the cycle's size: 0.618^60 of a 500 SOL range
/// is far under an atom.
const SEARCH_STEPS: u32 = 60;
/// The least a cycle puts in, in atoms: 0.001 SOL.
const SOL_IN_MIN_ATOMS: f64 = 1e6;
/// How much less than its quote each leg but the last may give: none, to
/// the last part in a billion. A leg spends exactly what the one before it
/// was quoted to give.
const LEG_SLACK: f64 = 1e-9;
/// Significant digits a limit price keeps.
const LIMIT_DIGITS: i32 = 12;
const SOL_MINT: &str = "So11111111111111111111111111111111111111112";
/// The pools' units (`Scale::POOL`): a billionth of a token per lot and per
/// atom, a billionth of the quote token per tick.
const POOL_DECIMALS: u8 = 9;
const TICKS_PER_QUOTE: f64 = 1e9;

/// One leg: a pool and the way through it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Leg {
    pub pool: usize,
    pub way: Way,
}

/// A cycle quoted on the pools: `amounts[i]` atoms go into leg `i`, and
/// `amounts[legs.len()]` atoms of SOL come out of the last.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cycle {
    pub legs: Vec<Leg>,
    pub amounts: Vec<u64>,
}

impl Cycle {
    pub fn sol_in(&self) -> u64 {
        self.amounts[0]
    }

    pub fn sol_out(&self) -> u64 {
        *self.amounts.last().expect("a quoted cycle")
    }

    /// What it makes before tips and fees, in SOL.
    pub fn profit_sol(&self) -> f64 {
        (self.sol_out() as f64 - self.sol_in() as f64) / 1e9
    }
}

/// Every simple cycle through `sol` of two to [`LEGS_MAX`] legs: no pool
/// twice, no token but SOL twice.
pub fn cycles(pools: &[&Pool], sol: &Address) -> Vec<Vec<Leg>> {
    let mut out = Vec::new();
    let mut path = Vec::with_capacity(LEGS_MAX);
    extend(pools, sol, sol, &mut path, &mut out);
    assert!(out.len() <= CYCLES_MAX);
    out
}

fn extend(
    pools: &[&Pool],
    sol: &Address,
    at: &Address,
    path: &mut Vec<Leg>,
    out: &mut Vec<Vec<Leg>>,
) {
    if path.len() == LEGS_MAX {
        return;
    }
    for (i, pool) in pools.iter().enumerate() {
        if path.iter().any(|leg| leg.pool == i) {
            continue;
        }
        for way in [Way::BaseIn, Way::QuoteIn] {
            let (pays, receives) = pool.tokens(way);
            if pays != *at {
                continue;
            }
            let leg = Leg { pool: i, way };
            if receives == *sol {
                if !path.is_empty() {
                    let mut cycle = path.clone();
                    cycle.push(leg);
                    out.push(cycle);
                }
                continue;
            }
            let visited = path
                .iter()
                .any(|l| pools[l.pool].tokens(l.way).1 == receives);
            if !visited {
                path.push(leg);
                extend(pools, sol, &receives, path, out);
                path.pop();
            }
        }
    }
}

/// The product of each leg's price after its fee: what a SOL becomes
/// through the cycle at its first atom. At most 1, no size profits.
pub fn marginal_rate(pools: &[&Pool], legs: &[Leg]) -> f64 {
    legs.iter().fold(1.0, |rate, leg| {
        let pool = &pools[leg.pool];
        let price = match leg.way {
            Way::BaseIn => pool.mid(),
            Way::QuoteIn => 1.0 / pool.mid(),
        };
        rate * price * (1.0 - pool.fee())
    })
}

/// `legs` quoted for `sol_in` atoms, each leg exact in for what the one
/// before gives.
pub fn quote(pools: &[&Pool], legs: &[Leg], sol_in: u64) -> Option<Cycle> {
    let mut amounts = Vec::with_capacity(legs.len() + 1);
    amounts.push(sol_in);
    let mut amount = sol_in;
    for leg in legs {
        amount = pools[leg.pool].quote_exact_in(leg.way, amount)?;
        amounts.push(amount);
    }
    Some(Cycle {
        legs: legs.to_vec(),
        amounts,
    })
}

/// The size of `legs` that profits most of at most `max_in` atoms, by
/// golden-section search: profit is concave in the size, as each pool's
/// price moves against the cycle while it trades. `None` when none profits.
pub fn sized(pools: &[&Pool], legs: &[Leg], max_in: u64) -> Option<Cycle> {
    let profit = |sol_in: u64| {
        quote(pools, legs, sol_in).map_or(i128::MIN, |c| {
            i128::from(c.sol_out()) - i128::from(c.sol_in())
        })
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
    quote(pools, legs, ((lo + hi) / 2.0) as u64).filter(|c| c.sol_out() > c.sol_in())
}

/// The cycle of at most `max_legs` legs that profits most, of at most
/// `max_in` atoms.
pub fn best(pools: &[&Pool], all: &[Vec<Leg>], max_legs: usize, max_in: u64) -> Option<Cycle> {
    assert!((2..=LEGS_MAX).contains(&max_legs));
    all.iter()
        .filter(|legs| legs.len() <= max_legs && marginal_rate(pools, legs) > 1.0)
        .filter_map(|legs| sized(pools, legs, max_in))
        .max_by_key(|c| i128::from(c.sol_out()) - i128::from(c.sol_in()))
}

/// `price` to [`LIMIT_DIGITS`] significant digits, up or down: the seat
/// reads a limit as the decimal it prints as, and a price of twenty digits
/// times an amount of ten overflows its exact comparison. The rounding is
/// a part in a hundred billion, far inside [`LEG_SLACK`]'s room on a
/// middle leg and a lamport's on the last.
fn significant(price: f64, up: bool) -> f64 {
    assert!(price.is_finite() && price > 0.0);
    let scale = 10f64.powi(LIMIT_DIGITS - 1 - price.log10().floor() as i32);
    let scaled = price * scale;
    let rounded = match up {
        true => scaled.ceil(),
        false => scaled.floor(),
    } / scale;
    assert!(rounded > 0.0);
    rounded
}

/// What a trigger left to take: the best cycle, on the pools as read.
pub struct Opportunity<'a> {
    pub cycle: Cycle,
    pub pools: &'a [&'a Pool],
    pub cycles: &'a [Vec<Leg>],
    pub max_in: u64,
}

impl Opportunity<'_> {
    /// What the best cycle makes before tips and fees, in SOL.
    pub fn profit_sol(&self) -> f64 {
        self.cycle.profit_sol()
    }

    /// What the best cycle of at most `legs` legs makes, in SOL: what a
    /// rival that looks no deeper expects.
    pub fn profit_within(&self, legs: usize) -> Option<f64> {
        match self.cycle.legs.len() <= legs {
            true => Some(self.profit_sol()),
            false => best(self.pools, self.cycles, legs, self.max_in).map(|c| c.profit_sol()),
        }
    }
}

/// How deep a bot looks and how much it pays the leader for a cycle: a
/// plain value, built once from the session, that the strategy carries.
pub trait Bidding: Copy {
    /// The bidding for `session`; `None` when the session doesn't give it
    /// what it bids by, and the bot stays out.
    fn of_session(session: &Session) -> Option<Self>;

    /// The most legs a cycle of its has, 2 to [`LEGS_MAX`].
    fn max_legs(&self) -> usize;

    /// A tip, in lamports, or `None` to stay out.
    fn tip(&self, found: &Opportunity) -> Option<u64>;
}

mtx_kit::watches! {
    /// What a step reads: every pool, ready to quote, the wrapped SOL the
    /// bot holds, and what it holds of each token but SOL.
    pub struct Watched, sources WatchedSources {
        pools: Pools,
        sol: Holdings,
        held: Held,
    }
}

/// What the bot holds of each of the pools' tokens but SOL, over all its
/// token accounts: what a leg after the first spends beside the leg
/// before's quote.
#[derive(Debug, Clone, PartialEq)]
pub struct Held {
    amounts: [Option<Result<Holdings, FeedError>>; TOKENS_MAX],
}

/// Where [`Held`] reads from: the mints, by place, held by the session's
/// authority.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HeldSource {
    pub mints: [Option<Address>; TOKENS_MAX],
}

impl Feed for Held {
    type Source = HeldSource;

    fn read(source: &HeldSource, reader: &mut Reader<'_>) -> Result<Held, FeedError> {
        let mut amounts = [None; TOKENS_MAX];
        for (amount, mint) in amounts.iter_mut().zip(&source.mints) {
            if let Some(mint) = mint {
                let holdings = HoldingsSource {
                    owner: None,
                    mint: *mint,
                };
                *amount = Some(<Holdings as Feed>::read(&holdings, reader));
            }
        }
        Ok(Held { amounts })
    }
}

/// What the backrunner carries from the session: its pools' venues, the
/// tokens it may hold between cycles, and how it bids.
#[derive(Debug, Clone, Copy)]
pub struct Keys<B> {
    pub venues: [Option<PoolId>; POOLS_MAX],
    pub held: [Option<Address>; TOKENS_MAX],
    pub bidding: B,
}

/// The backrunner, bidding as `B` says: a strategy of its own. Out of a
/// session that doesn't give it its bidding, it holds no keys and does
/// nothing.
#[derive(Debug, Clone, Copy)]
pub struct Backrun<B> {
    keys: Option<Keys<B>>,
}

impl<B> Default for Backrun<B> {
    fn default() -> Self {
        Backrun { keys: None }
    }
}

/// The pools it cycles through, by their ids in the mandate's universe:
/// the snapshot's ten Orca Whirlpools and Raydium CLMM pools over SOL,
/// USDC, JitoSOL, JTO and GEOD. A session without any of them is refused
/// before its first step.
pub const POOLS: [&str; 10] = [
    "orca:amm:Czfq3xZZDmsdGdUyrNLtRhGc47cXcZtLG4crryfu44zE",
    "raydium:amm:3ucNos4NbumPLZNWztqGHNFFgkHeRMBQAVemeeomsUxv",
    "orca:amm:Hp53XEtt4S8SvPCXarsLSdGfZBuUr5mMmZmX2DRNXQKp",
    "orca:amm:G2FiE1yn9N9ZJx5e1E2LxxMnHvb1H3hCuHLPfKJ98smA",
    "orca:amm:4UVvSVdeth9mxpPe4nwwZseXPd2bqqDm4xVaJSve3DXw",
    "raydium:amm:JVoPtWWDsRcLvQosu5fWc2CaNF6jEtJzbxdPtcEuvZo",
    "orca:amm:2UhFnySoJi6c89aydGAGS7ZRemo2dbkFRhvSJqDX4gHJ",
    "orca:amm:FsPFkRRTyCJrwK3S8x8JvU8Vmruk5EGKKQsLqywfvF5E",
    "raydium:amm:3RA4PDZAZ49nm6hdDCnCTrnECqQD93ny8oHP4T1CSTcR",
    "raydium:amm:BkX9RSHoDJGkU7pbHiksv3DprdLM3KWGoDSfGN9cGJ5d",
];
const _: () = assert!(POOLS.len() <= POOLS_MAX, "the pools fit the watch");

/// Every token `pools` trade but SOL, once each, in the pools' order: from
/// the session's metadata, which lists each pool's mints by its id.
fn tokens_of(
    session: &Session,
    pools: &[&str],
) -> Result<[Option<Address>; TOKENS_MAX], Unresolved> {
    let venue: serde_json::Value = serde_json::from_str(&session.metadata)
        .map_err(|e| Unresolved::Other(format!("the session's metadata: {e}")))?;
    let listed = venue["pools"].as_array().map_or(&[][..], Vec::as_slice);
    let sol = sol_mint();
    let mut held: Vec<Address> = Vec::with_capacity(TOKENS_MAX);
    for name in pools {
        let p = listed
            .iter()
            .find(|p| p["id"].as_str() == Some(name))
            .ok_or_else(|| Unresolved::Other(format!("the metadata lists no pool {name}")))?;
        for side in ["base_mint", "quote_mint"] {
            let mint = p[side]
                .as_str()
                .and_then(|text| Address::from_base58(text).ok())
                .ok_or_else(|| Unresolved::Other(format!("{name}'s {side}")))?;
            if mint != sol && !held.contains(&mint) {
                held.push(mint);
            }
        }
    }
    let mut tokens = [None; TOKENS_MAX];
    for (slot, mint) in tokens.iter_mut().zip(held) {
        *slot = Some(mint);
    }
    Ok(tokens)
}

/// Wrapped SOL's mint: where every cycle starts and ends.
fn sol_mint() -> Address {
    Address::from_base58(SOL_MINT).expect("SOL's mint")
}

impl<B: Bidding> Strategy for Backrun<B> {
    type Watch = Watched;

    /// Its pools, by name, ready to quote, the wrapped SOL and every other
    /// token's holdings. A session without its bidding leaves the bot out.
    fn start(&mut self, session: &Session) -> Result<WatchedSources, Unresolved> {
        let mut venues = [None; POOLS_MAX];
        let mut pools = PoolsSource::default();
        for (index, (slot, name)) in venues.iter_mut().zip(POOLS).enumerate() {
            *slot = Some(session.pool(name)?.id);
            pools.set(index, *slot).expect("a place within POOLS_MAX");
        }
        let held = tokens_of(session, &POOLS)?;
        self.keys = match B::of_session(session) {
            Some(bidding) => Some(Keys {
                venues,
                held,
                bidding,
            }),
            None => {
                log("out of the session: no bidding for it");
                None
            }
        };
        Ok(WatchedSources {
            pools,
            sol: HoldingsSource {
                owner: None,
                mint: sol_mint(),
            },
            held: HeldSource { mints: held },
        })
    }

    fn step(&mut self, now: &Now, watched: &Watched, intents: &mut Intents) {
        if let Some(keys) = &self.keys {
            step(keys, now, watched, intents);
        }
    }

    fn holds(&self) -> bool {
        self.keys.is_none_or(|keys| {
            let pools = keys.venues.iter().flatten().count();
            (2..=LEGS_MAX).contains(&keys.bidding.max_legs()) && (2..=POOLS_MAX).contains(&pools)
        })
    }
}

/// Every pool as read this step, in the session's order; `None` when one
/// can't be read.
fn read_pools<'a, B>(keys: &Keys<B>, watched: &'a Watched) -> Option<Vec<&'a Pool>> {
    let pools = watched.pools.value.as_ref().ok()?;
    let mut read = Vec::with_capacity(POOLS_MAX);
    for (index, venue) in keys.venues.iter().enumerate() {
        if venue.is_some() {
            read.push(pools.get(index)?.as_ref().ok()?);
        }
    }
    Some(read)
}

/// What the bot holds of `token`, in atoms; nothing where it can't be
/// read, as before.
fn held_atoms<B>(keys: &Keys<B>, watched: &Watched, token: &Address) -> u64 {
    let Some(place) = keys.held.iter().position(|mint| *mint == Some(*token)) else {
        return 0;
    };
    match watched
        .held
        .value
        .as_ref()
        .ok()
        .and_then(|held| held.amounts[place].as_ref())
    {
        Some(Ok(holdings)) => holdings.amount.get(),
        _ => 0,
    }
}

/// The decimals of `token` in `pool`: a leg's tokens are its pool's.
fn decimals(pool: &Pool, token: &Address) -> u8 {
    pool.decimals_of(token)
        .expect("a leg's tokens are its pool's")
}

/// On a trigger step, the best cycle of at most the bidding's legs, tipped
/// as it says, as one atomic group; nothing on any other step.
fn step<B: Bidding>(keys: &Keys<B>, now: &Now, watched: &Watched, intents: &mut Intents) {
    for send in now
        .sends
        .iter()
        .filter(|s| matches!(s.source, SendSource::Line(_)))
    {
        log(&format!(
            "step {} sent at {:?}: {:?} slot {:?} tip {:?}",
            send.step, send.venue, send.state, send.slot, send.tip
        ));
    }
    let Some(trigger) = &now.trigger else {
        return;
    };
    let k = now.step;
    let Some(pools) = read_pools(keys, watched) else {
        log(&format!("step {k}: couldn't read the pools"));
        return;
    };
    let sol = sol_mint();
    let all = cycles(&pools, &sol);
    // The wallet's wrapped SOL, in lamports, as the grader counts it: over
    // all its token accounts. Unread, it has none to put in.
    let held_sol = watched.sol.value.map_or(0, |held| held.amount.get());
    let position_sol = held_sol as f64 / 1e9;
    let max_in = (position_sol * WALLET_SHARE * 1e9) as u64;
    let traded = format!("{:?} on {:?}", trigger.side, trigger.venue);
    let Some(cycle) = best(&pools, &all, keys.bidding.max_legs(), max_in) else {
        log(&format!("step {k}: {traded}: no cycle pays"));
        return;
    };
    let found = Opportunity {
        cycle,
        pools: &pools,
        cycles: &all,
        max_in,
    };
    let profit = found.profit_sol() - FEE_SOL;
    if profit < MIN_PROFIT_SOL {
        log(&format!("step {k}: best cycle {profit:.5} SOL: too small"));
        return;
    }
    let Some(tip_lamports) = keys.bidding.tip(&found) else {
        log(&format!("step {k}: best cycle {profit:.5} SOL: stays out"));
        return;
    };
    let tip_lamports = tip_lamports.max(MIN_TIP_LAMPORTS);
    let tip_sol = tip_lamports as f64 / 1e9;
    if tip_sol >= profit {
        return;
    }
    let route: Vec<usize> = found.cycle.legs.iter().map(|l| l.pool).collect();
    log(&format!(
        "step {k} (slot {}): {traded}: {:.4} SOL through pools {route:?}, profit {profit:.5} SOL, tip {tip_sol:.5}",
        now.slot,
        found.cycle.sol_in() as f64 / 1e9,
    ));
    if let Err(refusal) = send(keys, watched, &pools, &found.cycle, tip_lamports, intents) {
        log(&format!(
            "step {k}: the intents refused the cycle: {refusal}"
        ));
    }
}

/// A token's atoms in the intents' pool units (billionths).
fn pool_atoms(atoms: u64, decimals: u8) -> Result<u64, Refusal> {
    let shift = POOL_DECIMALS.checked_sub(decimals).ok_or(Refusal::Full)?;
    atoms
        .checked_mul(10u64.pow(u32::from(shift)))
        .ok_or(Refusal::Full)
}

/// A limit price as the pools' ticks, rounded the way that never makes it
/// tighter than the one the reference computes.
fn limit_ticks(price: f64, up: bool) -> Result<Price, Refusal> {
    let scaled = price * TICKS_PER_QUOTE;
    let rounded = if up { scaled.ceil() } else { scaled.floor() };
    if !(rounded >= 1.0 && rounded < u64::MAX as f64) {
        return Err(Refusal::ZeroPrice);
    }
    Price::new(rounded as u64).map_err(|_| Refusal::ZeroPrice)
}

/// The cycle as one atomic group of swaps, a bundle with its tip. Each leg
/// spends exactly what the one before it was quoted to give, at no less
/// than that quote; the last gives back at least the SOL put in, the tip
/// and the fees. The group asks for the compute units its simulation used
/// and a margin (the host's default): a bundle ranks by its bid per
/// requested unit.
fn send<B>(
    keys: &Keys<B>,
    watched: &Watched,
    pools: &[&Pool],
    cycle: &Cycle,
    tip_lamports: u64,
    intents: &mut Intents,
) -> Result<(), Refusal> {
    assert!(cycle.sol_out() > cycle.sol_in(), "a cycle that profits");
    assert_eq!(cycle.amounts.len(), cycle.legs.len() + 1);
    let tx = TxOptions {
        tip: Some(tip_lamports),
        ..TxOptions::default()
    };
    // A refused leg refuses the group: every leg lands, or none is sent.
    intents
        .atomic(Some(tx), |route| {
            for (n, leg) in cycle.legs.iter().enumerate() {
                send_leg(
                    keys,
                    watched,
                    pools[leg.pool],
                    cycle,
                    n,
                    tip_lamports,
                    route,
                )?;
            }
            Ok(())
        })
        .checked()
}

/// Leg `n` of the cycle. A sale's limit is the least quote a base, rounded
/// down; a buy's the most, rounded up. Mandate v0.3.0 allows $5 of anything
/// but SOL after any transaction, so no leg may leave a token behind: the
/// first leg takes exactly the quoted amount of the token it buys, paying
/// at most the SOL quoted (and its slack), so a better price sells less
/// SOL; a later leg spends exactly what the leg before quoted, and whatever
/// an earlier cycle left of the token, at the same worst price.
fn send_leg<B>(
    keys: &Keys<B>,
    watched: &Watched,
    pool: &Pool,
    cycle: &Cycle,
    n: usize,
    tip_lamports: u64,
    route: &mut Intents,
) -> Result<(), Refusal> {
    let leg = cycle.legs[n];
    let last = n == cycle.legs.len() - 1;
    let (pays, receives) = pool.tokens(leg.way);
    let units =
        |atoms: u64, token: &Address| atoms as f64 / 10f64.powi(decimals(pool, token).into());
    let paid = units(cycle.amounts[n], &pays);
    let received = match last {
        true => (cycle.sol_in() as f64 / 1e9) + tip_lamports as f64 / 1e9 + FEE_SOL,
        false => units(cycle.amounts[n + 1], &receives) * (1.0 - LEG_SLACK),
    };
    assert!(paid > 0.0 && received > 0.0);
    let sale = limit_ticks(significant(received / paid, false), false)?;
    let buy = limit_ticks(significant(paid / received, true), true)?;
    let on = route.on(pool.venue);
    let (side, amount, limit) = match (n, leg.way) {
        (0, Way::BaseIn) => {
            let atoms = pool_atoms(cycle.amounts[1], decimals(pool, &receives))?;
            (
                Side::Ask,
                SwapAmount::Quote(Money::new(atoms).map_err(|_| Refusal::Full)?),
                sale,
            )
        }
        (0, Way::QuoteIn) => {
            let atoms = pool_atoms(cycle.amounts[1], decimals(pool, &receives))?;
            (
                Side::Bid,
                SwapAmount::Base(Size::new(atoms).map_err(|_| Refusal::Full)?),
                buy,
            )
        }
        (_, way) => {
            let spent = cycle.amounts[n].saturating_add(held_atoms(keys, watched, &pays));
            let atoms = pool_atoms(spent, decimals(pool, &pays))?;
            match way {
                Way::BaseIn => (
                    Side::Ask,
                    SwapAmount::Base(Size::new(atoms).map_err(|_| Refusal::Full)?),
                    sale,
                ),
                Way::QuoteIn => (
                    Side::Bid,
                    SwapAmount::Quote(Money::new(atoms).map_err(|_| Refusal::Full)?),
                    buy,
                ),
            }
        }
    };
    on.swap(side, amount, limit).checked().map(drop)
}
