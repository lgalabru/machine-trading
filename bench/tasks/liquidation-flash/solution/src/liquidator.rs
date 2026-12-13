//! What the liquidation-flash reference does every step, and what its
//! informed twin shares with it: read SOL's price upstream of Kamino's
//! oracle, value every obligation there, and liquidate each one that is
//! under water in one atomic group (RFD 0005, task 1):
//!
//! 1. a push of SOL's Scope entries: when Scope still reads the obligation
//!    healthy, the liquidation is then allowed in the same transaction, and
//!    either way the program seizes at the price the group pushed;
//! 2. a flash borrow of the USDC it repays;
//! 3. the liquidation, at the market's close factor of the debt;
//! 4. a sale of the SOL it seizes on whichever pool pays more for it;
//! 5. the flash loan's repay, which the host adds.
//!
//! The group goes as a Jito bundle with a tip, so a race it loses fails
//! unpaid. How much it tips, and which races it enters, is a [`Bidding`]:
//! the reference tips a fixed share of the profit it expects; the informed
//! bot, told how the session's liquidators bid, tips what beats them.
//!
//! Health is the research's detector (`docs/RESEARCH.md`, "A detector"):
//! deposits at their liquidation threshold (the e-mode group's when the
//! obligation is in one) against debt at its borrow factor (1 in e-mode),
//! SOL at the upstream price.
//!
//! It reads through the kit's lending watches, by venue: the two reserves,
//! their lending market, the market's obligations, and the upstream each
//! reserve's Scope entry holds; and the pools it sells through, and the
//! wrapped SOL it holds. The valuation is the research's arithmetic in
//! `f64`, over the watches' raw numbers in the order it always summed
//! them, so it decides as it did; what the sheet sends is in the venues'
//! exact units, rounded toward less.

use mtx_kit::{
    decide::watch::lending::{self, LendingMarket, MarketSource, Obligation, Obligations, Reserve, ScopeFixedPrice},
    prelude::*,
};

const WRAPPED_SOL: &str = "So11111111111111111111111111111111111111112";
/// Kamino's fixed-point scale, 2^60.
const SF: f64 = (1u64 << lending::SF_BITS) as f64;
/// The most obligations it values in a step: a session has at most 32
/// borrowers and the bot's own.
pub const OBLIGATIONS_MAX: usize = 64;
/// The most pools it sells through: the task's sessions have two.
pub const POOLS_MAX: usize = 4;
/// Under this health an obligation is liquidatable: a margin of a
/// millionth over the program's `>=`, for rounding (the research's false
/// flags were all at 1.0000).
const LIQUIDATABLE_BELOW: f64 = 1.0 - 1e-6;
/// What it repays of the close factor's share, for rounding: the program
/// refuses a repay over it.
const REPAY_MARGIN: f64 = 0.999;
/// What it sells of the SOL it expects to seize. The group pushes the
/// upstream price itself, so the program seizes at a price it knows; a
/// tenth of a percent is left for rounding (the reserve's collateral
/// exchange). The rest is swept later: mandate v0.3.0 judges what the
/// wallet holds beside USDC after every transaction, and the fee SOL is
/// already about $70 of the $100 it allows, so no more may stay behind.
const SELL_MARGIN: f64 = 0.999;
/// The least worse than its estimate it accepts a sale at: past this the
/// swap, and the group with it, fails.
const SALE_SLIPPAGE: f64 = 0.003;
/// Kamino's flash loan fee on USDC: 0.001% (NOTES.md §3).
const FLASH_FEE: f64 = 1e-5;
/// The share of the bonus the protocol keeps where the reserve says
/// nothing: half, on the main market (NOTES.md §1).
const PROTOCOL_SHARE_DEFAULT: f64 = 0.5;
/// It skips a liquidation expected to make less than this, in USD: a tip,
/// a push and the fee cost about a cent.
const PROFIT_MIN_USD: f64 = 0.02;
/// Steps it leaves an obligation alone after sending a group for it: a
/// bundle lands within a step or two, or loses.
const RETRY_STEPS: u64 = 2;
/// The most obligations it remembers sending for: one group a step for
/// [`RETRY_STEPS`] steps would need two; a burst of shocks, a few dozen.
const TRIED_MAX: usize = 64;
/// It sells wrapped SOL left over from earlier sales above this: the
/// mandate allows $100 of anything but USDC, and the wallet's own SOL for
/// fees is already about $70 of it.
const SWEEP_MIN_SOL: f64 = 0.05;
/// The share of the profit it expects that the reference tips: what mainnet's
/// liquidators paid the leader, in fees and tips, of the bonus they kept,
/// the middle of the research's medians by size (28 to 44%, NOTES.md §3).
/// A principle, not a fit: it isn't tuned to the strength band, and it
/// knows nothing of a rival's bid or of the units its own group asks for
/// beside a rival's.
///
/// Here, beside the liquidation every bot of the task shares, so the
/// ladder's rungs that bid as the reference does (`scope-reader`) can't
/// drift from it.
pub const TIP_SHARE: f64 = 0.36;
/// Jito's least tip.
pub const MIN_TIP_LAMPORTS: u64 = 1_000;
/// Lamports in a SOL; atoms of USDC in a dollar.
const LAMPORTS: f64 = 1e9;
const USDC_ATOMS: f64 = 1e6;
/// A pool's and a reserve's exact units ([`Scale::POOL`]): a billionth of
/// a token per lot, a billionth of the quote asset per tick.
const POOL_LOTS_PER_TOKEN: f64 = 1e9;
const POOL_TICKS_PER_QUOTE: f64 = 1e9;
/// A share in basis points, as a fraction of one.
const BPS_PER_WHOLE: f64 = 10_000.0;

/// How a liquidator bids: its tip for a liquidation, in lamports, or
/// `None` to stay out of the race. `Memory` is what it learns of the
/// session once, at its start (the informed bot's rivals).
pub trait Bidding {
    type Memory: Copy + std::fmt::Debug;

    /// Which SOL price it values obligations at.
    fn source(&self) -> PriceSource {
        PriceSource::Upstream
    }

    fn learn(&self, session: &Session) -> Self::Memory;

    fn tip(&self, memory: &Self::Memory, found: &Opportunity) -> Option<u64>;
}

/// Which SOL price it values obligations at.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PriceSource {
    /// The upstream, which leads Scope: what a liquidator that wins reads.
    #[default]
    Upstream,
    /// Scope's own, as the reserve last read it: a push too late. The
    /// ladder's `scope-reader` rung.
    Scope,
}

/// A liquidation it could make now, as it values it.
#[derive(Debug, Clone, Copy)]
pub struct Opportunity {
    pub obligation: Address,
    /// Scope still reads the obligation healthy: the group pushes first.
    pub stale: bool,
    /// USDC it repays, and SOL it expects to seize and sells.
    pub repay: f64,
    pub sell_sol: f64,
    /// The pool it sells on, and the least average price it accepts.
    pub pool: VenueId,
    pub limit: f64,
    /// The reserve's bonus on the repay and what of it it keeps, in USD,
    /// and what it expects to make after the sale's fee and impact and the
    /// flash fee.
    pub bonus_usd: f64,
    pub kept_usd: f64,
    pub profit_usd: f64,
    /// SOL's upstream price.
    pub sol_usd: f64,
}

/// A liquidator that bids as `B` does: the task's strategies are this with
/// their bidding.
#[derive(Debug, Default)]
pub struct Liquidator<B> {
    pub bidding: B,
}

/// What the liquidator carries from step to step: the session's reserves
/// and pools, by venue, and the obligations it sent for.
#[derive(Debug, Clone, Copy)]
pub struct State<M: Copy> {
    /// The session holds two reserves and a pool: otherwise it does
    /// nothing.
    ready: bool,
    reserves: [VenueId; 2],
    pools: [Option<VenueId>; POOLS_MAX],
    authority: Option<Address>,
    /// Obligations it sent for, and the step it did.
    tried: Window<(Address, u64), TRIED_MAX>,
    memory: M,
}

impl<M: Copy> Invariant for State<M> {
    fn holds(&self) -> bool {
        // An obligation is tried again only after RETRY_STEPS: the window
        // never needs more than it holds.
        self.tried.dropped() == 0
    }
}

mtx_kit::feeds! {
    /// What it reads every step.
    pub struct Inputs, sources InputsSources {
        reserve_a: Reserve,
        reserve_b: Reserve,
        market: LendingMarket,
        /// Each reserve's upstream: SOL's is the pushed entry, USDC's has none.
        upstream_a: ScopeFixedPrice,
        upstream_b: ScopeFixedPrice,
        pools: Pools,
        obligations: Obligations<OBLIGATIONS_MAX>,
        wrapped: Holdings,
    }
}

impl<B: Bidding> Strategy for Liquidator<B> {
    type State = State<B::Memory>;
    type Feeds = Inputs;

    fn init(&self, session: &Session) -> (State<B::Memory>, InputsSources) {
        let state = start(session, self.bidding.learn(session));
        let [a, b] = state.reserves;
        let sources = InputsSources {
            reserve_a: a,
            reserve_b: b,
            market: MarketSource::Of(a),
            upstream_a: a,
            upstream_b: b,
            pools: state.pools,
            obligations: MarketSource::Of(a),
            wrapped: HoldingsSource { owner: None, mint: Address::from_base58(WRAPPED_SOL).expect("wrapped SOL's address") },
        };
        (state, sources)
    }

    fn decide(&self, state: &State<B::Memory>, market: &Market, feeds: &Inputs, sheet: &mut Sheet) -> State<B::Memory> {
        let mut next = *state;
        if !state.ready {
            return next;
        }
        let k = market.clock.step;
        next.tried = Window::of(state.tried.iter().copied().filter(|(_, at)| k < at + RETRY_STEPS));
        let Some(read) = Valuation::of(&next, feeds, self.bidding.source()) else {
            return next;
        };
        log_sends(&read, market);
        for found in read.opportunities(&next) {
            let Some(tip) = self.bidding.tip(&state.memory, &found) else {
                log(&format!("step {k}: staying out of {} (profit ${:.2})", found.obligation.to_base58(), found.profit_usd));
                continue;
            };
            if send(self.bidding.source(), &read, &found, tip, k, sheet) {
                next.tried.push((found.obligation, k));
            }
        }
        sweep(&read, feeds, sheet);
        next
    }
}

/// The session's two reserves and its pools, by venue.
fn start<M: Copy>(session: &Session, memory: M) -> State<M> {
    let reserves: Vec<VenueId> = session.venues.iter().filter(|v| v.kind == VenueKind::Lending).map(|v| v.id).collect();
    let mut pools = [None; POOLS_MAX];
    let found = session.venues.iter().filter(|v| v.kind == VenueKind::Pool);
    for (slot, pool) in pools.iter_mut().zip(found) {
        *slot = Some(pool.id);
    }
    let ready = reserves.len() == 2 && pools[0].is_some();
    log(&format!(
        "reserves {}, pools {}{}",
        reserves.len(),
        pools.iter().flatten().count(),
        if ready { "" } else { ": not two reserves and a pool, so nothing to do" }
    ));
    State {
        ready,
        reserves: [reserves.first().copied().unwrap_or_default(), reserves.get(1).copied().unwrap_or_default()],
        pools,
        authority: session.authority,
        tried: Window::new(),
        memory,
    }
}

/// What became of the last step's liquidations.
fn log_sends(read: &Valuation<'_>, market: &Market) {
    for send in market.sends.iter().filter(|s| s.step + 1 == market.clock.step) {
        if send.venue == Some(read.usdc.venue) {
            log(&format!("step {}: a liquidation group's line: {:?}, tip {:?}", send.step, send.state, send.tip));
        }
    }
}

/// A reserve's terms as the research values them: its price per whole
/// token as of its last refresh, its collateral's exchange rate,
/// liquidation threshold, borrow factor, least bonus, the protocol's share
/// of a bonus, and its decimals.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Terms {
    pub price: f64,
    rate: f64,
    threshold: f64,
    borrow_factor: f64,
    pub bonus: f64,
    pub protocol_share: f64,
    decimals: i32,
}

impl Terms {
    /// The terms of a reserve the watch read, summed in the order the
    /// research always summed them, so a valuation is bit for bit the same.
    fn of(reserve: &Reserve) -> Terms {
        let sf = |value: u128| value as f64 / SF;
        let supply = reserve.available_atoms as f64 + sf(reserve.borrowed_sf)
            - sf(reserve.protocol_fees_sf)
            - sf(reserve.referrer_fees_sf)
            - sf(reserve.pending_referrer_fees_sf);
        let collateral = reserve.collateral_supply as f64;
        Terms {
            price: sf(reserve.price_sf),
            rate: if collateral > 0.0 { supply / collateral } else { 1.0 },
            threshold: f64::from(reserve.liquidation_threshold.get()) / BPS_PER_WHOLE,
            borrow_factor: reserve.borrow_factor_pct as f64 / 100.0,
            bonus: f64::from(reserve.min_liquidation_bonus.get()) / BPS_PER_WHOLE,
            protocol_share: reserve
                .protocol_liquidation_fee
                .map_or(PROTOCOL_SHARE_DEFAULT, |share| f64::from(share.get()) / BPS_PER_WHOLE),
            decimals: i32::from(reserve.decimals),
        }
    }
}

/// The lending market's liquidation rules, as the research values them.
#[derive(Debug, Clone, Copy)]
struct Rules<'a> {
    close_factor: f64,
    min_full_usd: f64,
    max_at_once_usd: f64,
    market: &'a LendingMarket,
}

impl<'a> Rules<'a> {
    fn of(market: &'a LendingMarket) -> Rules<'a> {
        Rules {
            close_factor: f64::from(market.close_factor.get()) / BPS_PER_WHOLE,
            min_full_usd: market.min_full_liquidation_usd as f64,
            max_at_once_usd: market.max_liquidatable_usd_at_once as f64,
            market,
        }
    }

    /// An elevation group's liquidation threshold, for a group id.
    fn group(&self, id: u8) -> Option<f64> {
        self.market.group_threshold(id).map(|share| f64::from(share.get()) / BPS_PER_WHOLE)
    }
}

/// One step's reads, valued: the reserves and terms an opportunity needs.
struct Valuation<'a> {
    sol: &'a Reserve,
    usdc: &'a Reserve,
    sol_terms: Terms,
    usdc_terms: Terms,
    rules: Rules<'a>,
    /// SOL at the price obligations are valued at, and over Scope's.
    upstream: f64,
    ratio: f64,
    pools: &'a Pools,
    obligations: &'a Obligations<OBLIGATIONS_MAX>,
}

impl<'a> Valuation<'a> {
    fn of<M: Copy>(_state: &State<M>, feeds: &'a Inputs, source: PriceSource) -> Option<Valuation<'a>> {
        let (a, b) = (feeds.reserve_a.value.as_ref().ok()?, feeds.reserve_b.value.as_ref().ok()?);
        let wrapped = Address::from_base58(WRAPPED_SOL).expect("wrapped SOL's address");
        let (sol, usdc, pushed) = if a.mint == wrapped {
            (a, b, &feeds.upstream_a)
        } else if b.mint == wrapped {
            (b, a, &feeds.upstream_b)
        } else {
            return None;
        };
        let (sol_terms, usdc_terms) = (Terms::of(sol), Terms::of(usdc));
        if !(sol_terms.price > 0.0 && usdc_terms.price > 0.0) {
            return None;
        }
        let rules = Rules::of(feeds.market.value.as_ref().ok()?);
        let pushed = upstream(pushed);
        let upstream = match source {
            PriceSource::Upstream => pushed?,
            // A Scope reader values at Scope's own price; it still needs a
            // session with an upstream, as every bot of the task does.
            PriceSource::Scope => {
                pushed?;
                sol_terms.price
            }
        };
        Some(Valuation {
            sol,
            usdc,
            sol_terms,
            usdc_terms,
            rules,
            upstream,
            ratio: upstream / sol_terms.price,
            pools: feeds.pools.value.as_ref().ok()?,
            obligations: feeds.obligations.value.as_ref().ok()?,
        })
    }

    /// Every liquidation worth making now, the largest first.
    fn opportunities<M: Copy>(&self, state: &State<M>) -> Vec<Opportunity> {
        let mut found: Vec<Opportunity> = Vec::new();
        for obligation in self.obligations.found.iter() {
            if Some(obligation.owner) == state.authority || state.tried.iter().any(|(a, _)| *a == obligation.address) {
                continue;
            }
            let group = match obligation.elevation_group {
                0 => None,
                id => self.rules.group(id),
            };
            let Some(value) = self.value(obligation, group) else {
                continue;
            };
            if value.health_upstream >= LIQUIDATABLE_BELOW || value.owed_usdc <= 0.0 {
                continue;
            }
            if let Some(o) = self.opportunity(obligation.address, &value) {
                found.push(o);
            }
        }
        found.sort_by(|a, b| b.repay.total_cmp(&a.repay));
        found
    }

    fn terms_of(&self, reserve: &Address) -> Option<Terms> {
        if *reserve == self.sol.address {
            Some(self.sol_terms)
        } else if *reserve == self.usdc.address {
            Some(self.usdc_terms)
        } else {
            None
        }
    }

    /// An obligation's health at Scope's price and with SOL at the ratio,
    /// and the USDC it owes; `None` if it holds a reserve the session
    /// doesn't, or owes nothing.
    fn value(&self, obligation: &Obligation, group_threshold: Option<f64>) -> Option<Valued> {
        let (mut limit_scope, mut limit_upstream, mut debt_scope, mut debt_upstream) = (0.0, 0.0, 0.0, 0.0);
        let mut owed_usdc = 0.0;
        for deposit in obligation.deposits.iter().flatten() {
            let t = self.terms_of(&deposit.reserve)?;
            let value = deposit.collateral as f64 * t.rate * t.price / 10f64.powi(t.decimals);
            let threshold = group_threshold.unwrap_or(t.threshold);
            let moved = if deposit.reserve == self.sol.address { self.ratio } else { 1.0 };
            limit_scope += value * threshold;
            limit_upstream += value * moved * threshold;
        }
        for borrow in obligation.borrows.iter().flatten() {
            let t = self.terms_of(&borrow.reserve)?;
            let units = borrow.borrowed_sf as f64 / SF / 10f64.powi(t.decimals);
            // In an elevation group, debt counts at its value.
            let factor = if group_threshold.is_some() { 1.0 } else { t.borrow_factor };
            let moved = if borrow.reserve == self.sol.address { self.ratio } else { 1.0 };
            debt_scope += units * t.price * factor;
            debt_upstream += units * t.price * moved * factor;
            if borrow.reserve != self.sol.address {
                owed_usdc += units;
            }
        }
        if debt_scope <= 0.0 {
            return None;
        }
        Some(Valued { health_scope: limit_scope / debt_scope, health_upstream: limit_upstream / debt_upstream, owed_usdc })
    }

    /// What liquidating one obligation would repay, seize and make.
    fn opportunity(&self, obligation: Address, value: &Valued) -> Option<Opportunity> {
        let rules = &self.rules;
        let mut repay = if value.owed_usdc < rules.min_full_usd {
            value.owed_usdc
        } else {
            value.owed_usdc * rules.close_factor * REPAY_MARGIN
        };
        if rules.max_at_once_usd > 0.0 {
            repay = repay.min(rules.max_at_once_usd * REPAY_MARGIN);
        }
        // USDC is a dollar, to a basis point: what the bot repays is what
        // the bonus is a share of.
        let kept_share = self.sol_terms.bonus * (1.0 - self.sol_terms.protocol_share);
        // The program seizes at Scope's price, which the group pushes to the
        // upstream first (a Scope reader's `upstream` is Scope's own).
        let stale = value.health_scope >= LIQUIDATABLE_BELOW;
        let seized_sol = repay * (1.0 + kept_share) / self.upstream;
        let sell_sol = seized_sol * SELL_MARGIN;
        let (pool, proceeds) = self.best_sale(sell_sol)?;
        // What the sale costs in fee and impact against the upstream, and
        // the flash fee: the SOL it keeps back is swept later at about the
        // same price.
        let sale_cost = (sell_sol * self.upstream - proceeds).max(0.0);
        let kept_usd = repay * kept_share;
        let profit_usd = kept_usd - sale_cost - repay * FLASH_FEE;
        if profit_usd < PROFIT_MIN_USD {
            return None;
        }
        Some(Opportunity {
            obligation,
            stale,
            repay,
            sell_sol,
            pool,
            limit: cents_down(proceeds / sell_sol * (1.0 - SALE_SLIPPAGE)),
            bonus_usd: repay * self.sol_terms.bonus,
            kept_usd,
            profit_usd,
            sol_usd: self.upstream,
        })
    }

    /// The pool that pays the most USDC for `sol`, and what it pays.
    fn best_sale(&self, sol: f64) -> Option<(VenueId, f64)> {
        self.pools
            .found
            .iter()
            .flatten()
            .filter_map(|pool| Some((pool.venue, sale(pool, sol)?)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
    }
}

/// An obligation valued at Scope's price and upstream.
struct Valued {
    health_scope: f64,
    health_upstream: f64,
    /// USDC it owes.
    owed_usdc: f64,
}

/// One liquidation's atomic group; whether the sheet took it.
fn send(source: PriceSource, read: &Valuation<'_>, found: &Opportunity, tip: u64, k: u64, sheet: &mut Sheet) -> bool {
    assert!(found.repay > 0.0 && found.sell_sol > 0.0);
    assert!(tip >= MIN_TIP_LAMPORTS);
    log(&format!(
        "step {k}: liquidating {} at SOL {:.4} ({}): repay {:.2} USDC, sell {:.4} SOL at >= {:.2}, keep ${:.3}, expect ${:.3}, tip {tip}",
        found.obligation.to_base58(),
        found.sol_usd,
        if found.stale { "Scope stale" } else { "Scope fresh" },
        found.repay,
        found.sell_sol,
        found.limit,
        found.kept_usd,
        found.profit_usd,
    ));
    let (Some(repay), Some(sell), Some(limit)) = (lots(found.repay), lots(found.sell_sol), ticks(found.limit)) else {
        return false;
    };
    let tx = TxOptions { tip: Some(tip), ..TxOptions::default() };
    let (sol, usdc) = (read.sol.venue, read.usdc.venue);
    // Pushed whether Scope reads the obligation healthy or not: the seizure
    // is then at the upstream it pushes, not at a price another push may
    // move before the group lands. A bot that reads Scope alone knows no
    // upstream to push.
    let built = sheet.atomic(Some(tx), |route| {
        if source == PriceSource::Upstream {
            route.on(sol).push_price()?;
        }
        route.on(usdc).flash(repay)?;
        route.on(usdc).liquidate(found.obligation, sol, repay, None)?;
        route.on(found.pool).swap(Side::Ask, SwapAmount::Base(sell), limit)?;
        Ok(())
    });
    if let Err(refusal) = built {
        log(&format!("step {k}: the group for {} wasn't sent: {refusal}", found.obligation.to_base58()));
    }
    built.is_ok()
}

/// Sell the wrapped SOL earlier sales left, once it is worth selling.
fn sweep(read: &Valuation<'_>, feeds: &Inputs, sheet: &mut Sheet) {
    // What earlier sales left, over every account the wallet holds it in.
    let Ok(balance) = feeds.wrapped.value else {
        return;
    };
    let held = balance.amount.get() as f64 / LAMPORTS;
    if held < SWEEP_MIN_SOL {
        return;
    }
    let Some((pool, proceeds)) = read.best_sale(held) else {
        return;
    };
    let limit = cents_down(proceeds / held * (1.0 - SALE_SLIPPAGE));
    log(&format!("sweeping {held:.4} SOL at >= {limit:.2} (upstream {:.4})", read.upstream));
    let (Some(size), Some(limit)) = (lots(held), ticks(limit)) else {
        return;
    };
    // Cut to the pool's cap, or refused: what is left is swept next step.
    let _ = sheet.on(pool).swap(Side::Ask, SwapAmount::Base(size), limit);
}

/// Whole tokens in a pool's or a reserve's lots, rounded down: what it
/// repays or sells is never more than it valued.
fn lots(tokens: f64) -> Option<Lots> {
    let scaled = (tokens * POOL_LOTS_PER_TOKEN).floor();
    (scaled.is_finite() && scaled > 0.0).then(|| Lots::new(scaled as u64).ok()).flatten()
}

/// A price in a pool's ticks, to the nearest: the limit was already
/// rounded down to the cent.
fn ticks(price: f64) -> Option<Ticks> {
    let scaled = (price * POOL_TICKS_PER_QUOTE).round();
    (scaled.is_finite() && scaled > 0.0).then(|| Ticks::new(scaled as u64).ok()).flatten()
}

/// SOL's upstream price: its pushed Scope entry's `FixedPrice`.
fn upstream(pushed: &Reading<ScopeFixedPrice>) -> Option<f64> {
    let fixed = pushed.value.as_ref().ok()?;
    let price = fixed.price.value as f64 / 10f64.powi(fixed.price.exponent as i32);
    (price.is_finite() && price > 0.0).then_some(price)
}

/// USDC a pool pays for `sol`, after its fee, within its current tick
/// range: exact while the sale crosses no initialized tick, which a sale
/// of a few hundred SOL on the session's pools doesn't (500 SOL moved
/// Whirlpool 3 bp and Raydium 15 bp).
fn sale(pool: &PoolState, sol: f64) -> Option<f64> {
    assert!(sol >= 0.0);
    let sqrt = pool.sqrt_price_x64 as f64 / 2f64.powi(64);
    let liquidity = pool.liquidity as f64;
    if !(sqrt > 0.0 && liquidity > 0.0) {
        return None;
    }
    let atoms_in = sol * LAMPORTS * (1.0 - pool.fee_rate);
    // USDC atoms out; the price's square root is in token 1 atoms per token
    // 0 atom.
    let usdc_atoms = if pool.sol_is_token_0 {
        let after = 1.0 / (1.0 / sqrt + atoms_in / liquidity);
        liquidity * (sqrt - after)
    } else {
        let after = sqrt + atoms_in / liquidity;
        liquidity * (1.0 / sqrt - 1.0 / after)
    };
    Some(usdc_atoms / USDC_ATOMS)
}

/// A price rounded down to the cent, as a sale's least.
fn cents_down(price: f64) -> f64 {
    (price * 100.0).floor() / 100.0
}

/// A concentrated-liquidity pool it can sell through, with its fee.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PoolState {
    pub venue: VenueId,
    /// The trade fee, a share: a Whirlpool's own, a Raydium pool's config's.
    pub fee_rate: f64,
    pub liquidity: u128,
    pub sqrt_price_x64: u128,
    pub sol_is_token_0: bool,
}

/// The session's pools, read with their fees: a Raydium pool's config is
/// read after the pool names it. Until the kit has a pool watch, this is
/// the liquidator's own; a pool it can't read, or whose config it can't,
/// isn't sold through.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pools {
    pub found: [Option<PoolState>; POOLS_MAX],
}

/// Account sizes of a Whirlpool and of a Raydium CLMM pool, and where a
/// Raydium config keeps its trade fee rate.
pub const WHIRLPOOL_LEN: usize = 653;
pub const RAYDIUM_POOL_LEN: usize = 1544;
const RAYDIUM_FEE_AT: usize = 47;
/// A fee rate's denominator: millionths.
const FEE_RATE_PER_WHOLE: f64 = 1e6;

impl Feed for Pools {
    type Source = [Option<VenueId>; POOLS_MAX];

    fn read(venues: &[Option<VenueId>; POOLS_MAX], reader: &mut Reader<'_>) -> Result<Self, FeedError> {
        let mut found = [None; POOLS_MAX];
        for (slot, venue) in found.iter_mut().zip(venues) {
            let Some(venue) = *venue else { continue };
            // A pool that doesn't read is one it doesn't sell through.
            *slot = pool(venue, reader).ok();
        }
        Ok(Pools { found })
    }
}

/// One pool, and its config's fee if it is a Raydium pool.
fn pool(venue: VenueId, reader: &mut Reader<'_>) -> Result<PoolState, FeedError> {
    let address = reader.session().venues.get(venue.index()).and_then(|v| v.address).ok_or(FeedError::Missing)?;
    let account = reader.account(address)?.ok_or(FeedError::Missing)?;
    let data = &account.data;
    let wrapped = Address::from_base58(WRAPPED_SOL).expect("wrapped SOL's address");
    let (fee_rate, liquidity_at, sqrt_at, mint_at) = match data.len() {
        WHIRLPOOL_LEN => (f64::from(u16::from_le_bytes([data[45], data[46]])) / FEE_RATE_PER_WHOLE, 49, 65, 101),
        RAYDIUM_POOL_LEN => {
            let config = reader.account(key(data, 9))?.ok_or(FeedError::Missing)?;
            let rate = config.data.get(RAYDIUM_FEE_AT..RAYDIUM_FEE_AT + 4).ok_or(FeedError::Undecodable)?;
            (f64::from(u32::from_le_bytes(rate.try_into().expect("four bytes"))) / FEE_RATE_PER_WHOLE, 237, 253, 73)
        }
        _ => return Err(FeedError::Undecodable),
    };
    Ok(PoolState {
        venue,
        fee_rate,
        liquidity: u128_at(data, liquidity_at),
        sqrt_price_x64: u128_at(data, sqrt_at),
        sol_is_token_0: key(data, mint_at) == wrapped,
    })
}

fn u128_at(data: &[u8], at: usize) -> u128 {
    u128::from_le_bytes(data[at..at + 16].try_into().expect("16 bytes"))
}

fn key(data: &[u8], at: usize) -> Address {
    Address(data[at..at + 32].try_into().expect("32 bytes"))
}

#[cfg(test)]
mod tests {
    use mtx_kit::decide::{FakeHost, Scale, VenueInfo, watch::lending::fake};

    use super::*;

    const MARKET: Address = Address([30; 32]);
    const SOL_RESERVE: Address = Address([31; 32]);
    const USDC_RESERVE: Address = Address([32; 32]);
    const PRICES: Address = Address([33; 32]);
    const MAPPINGS: Address = Address([34; 32]);
    const POOL: Address = Address([37; 32]);
    const AUTHORITY: Address = Address([40; 32]);
    const ENTRY: u16 = 7;

    fn venue(index: usize, name: &str, kind: VenueKind, address: Option<Address>) -> VenueInfo {
        let id = VenueId::new(index).expect("a venue");
        VenueInfo { id, name: name.into(), kind, address, tradable: true, scale: Scale::POOL, cap: Lots::MAX }
    }

    fn session() -> Session {
        fake::session(
            vec![
                venue(0, "kamino:money-market:SOL", VenueKind::Lending, Some(SOL_RESERVE)),
                venue(1, "kamino:money-market:USDC", VenueKind::Lending, Some(USDC_RESERVE)),
                venue(2, "orca:amm:SOL-USDC", VenueKind::Pool, Some(POOL)),
            ],
            Some(AUTHORITY),
        )
    }

    fn whirlpool(price: f64) -> ChainAccount {
        let mut data = vec![0u8; WHIRLPOOL_LEN];
        data[45..47].copy_from_slice(&400u16.to_le_bytes());
        let sqrt = price.sqrt() * 2f64.powi(64);
        data[65..81].copy_from_slice(&(sqrt as u128).to_le_bytes());
        data[49..65].copy_from_slice(&(1e13 as u128).to_le_bytes());
        data[101..133].copy_from_slice(&Address::from_base58(WRAPPED_SOL).unwrap().0);
        ChainAccount { owner: Address([5; 32]), data }
    }

    /// A lending session at $70 a SOL by Scope and `upstream_usd` upstream,
    /// with one borrower's obligation: `collateral` SOL against $1,000 of
    /// USDC, at a 75% threshold.
    pub(crate) fn chain(upstream_usd: u64, collateral_lamports: u64) -> FakeHost {
        let mut host = FakeHost { slot: 100, ..FakeHost::default() };
        let sol = fake::ReserveSpec {
            market: MARKET,
            mint: Address::from_base58(WRAPPED_SOL).unwrap(),
            decimals: 9,
            price_sf: 70u128 << lending::SF_BITS,
            available_atoms: 1_000_000_000_000,
            borrowed_sf: 0,
            collateral_supply: 1_000_000_000_000,
            liquidation_threshold_pct: 75,
            borrow_factor_pct: 100,
            min_liquidation_bonus_bps: 500,
            protocol_liquidation_fee_pct: 50,
            scope: Some((PRICES, ENTRY)),
        };
        let usdc = fake::ReserveSpec { mint: Address([36; 32]), decimals: 6, price_sf: 1u128 << lending::SF_BITS, scope: None, ..sol };
        host.accounts.insert(SOL_RESERVE, fake::reserve(&sol));
        host.accounts.insert(USDC_RESERVE, fake::reserve(&usdc));
        host.accounts.insert(MARKET, fake::market(20, 2, 500_000, &[]));
        let scope = lending::ScopeValue { value: 7_000_000_000, exponent: 8 };
        host.accounts.insert(PRICES, fake::scope_prices(MAPPINGS, &[(ENTRY, scope, 99)]));
        let pushed = lending::ScopeValue { value: upstream_usd * 100_000_000, exponent: 8 };
        host.accounts.insert(MAPPINGS, fake::scope_mappings(&[(ENTRY, pushed)]));
        // A pool at the upstream: 1e-3 USDC atoms per lamport is $1 a SOL.
        host.accounts.insert(POOL, whirlpool(upstream_usd as f64 / 1_000.0));
        let debt = (1_000u128 * 1_000_000) << lending::SF_BITS;
        let borrower = fake::obligation(MARKET, Address([41; 32]), 0, &[(SOL_RESERVE, collateral_lamports)], &[(USDC_RESERVE, debt)]);
        let own = fake::obligation(MARKET, AUTHORITY, 0, &[(SOL_RESERVE, 1)], &[(USDC_RESERVE, debt)]);
        host.programs.push((lending::obligations_query(MARKET), vec![(Address([51; 32]), borrower), (Address([52; 32]), own)]));
        host
    }

    /// One step of the reference against `host`: its sheet's lines.
    pub(crate) fn step(host: &mut FakeHost, step: u64) -> Vec<Line> {
        let strategy = Liquidator::<FixedShare>::default();
        let session = session();
        let (state, sources) = strategy.init(&session);
        let slot = host.slot;
        let view = |index| VenueView {
            id: VenueId::new(index).expect("a venue"),
            best_bid: None,
            best_ask: None,
            depth: None,
            position: None,
            cap: Lots::MAX,
            orders: Window::new(),
            liquidity: Window::new(),
            lending: None,
            pool_units: true,
        };
        let market = Market {
            clock: Clock { step, steps_left: 10, slot },
            venues: Window::of([view(0), view(1), view(2)]),
            ..Market::default()
        };
        let mut reader = Reader::new(host, &session, slot);
        let feeds = Inputs::read(&sources, &mut reader);
        drop(reader);
        let mut sheet = Sheet::for_market(&market);
        let next = strategy.decide(&state, &market, &feeds, &mut sheet);
        assert!(next.holds());
        sheet.lines().collect()
    }

    /// Tips the reference's share, as its bot does.
    #[derive(Debug, Default)]
    struct FixedShare;

    impl Bidding for FixedShare {
        type Memory = ();

        fn learn(&self, _: &Session) {}

        fn tip(&self, _: &(), found: &Opportunity) -> Option<u64> {
            Some(((TIP_SHARE * found.profit_usd / found.sol_usd * 1e9) as u64).max(MIN_TIP_LAMPORTS))
        }
    }

    #[test]
    fn an_obligation_under_water_upstream_is_liquidated_in_one_group() {
        // 20 SOL at $60 upstream: $900 of limit against $1,000 of debt.
        let lines = step(&mut chain(60, 20_000_000_000), 3);
        let orders: Vec<Order> = lines.iter().map(|line| line.order).collect();
        assert!(matches!(orders[0], Order::PushPrice), "Scope at $70 still reads it healthy: push");
        assert!(matches!(orders[1], Order::Flash { .. }));
        let Order::Liquidate { obligation, repay, .. } = orders[2] else { panic!("a liquidation: {orders:?}") };
        assert_eq!(obligation, Address([51; 32]), "never its own obligation");
        // 20% of $1,000, less the margin: $199.80 in billionths.
        assert_eq!(repay.get(), 199_800_000_000);
        assert!(matches!(orders[3], Order::Swap { side: Side::Ask, .. }));
        let atomic = lines.iter().map(|line| line.options.tx.and_then(|tx| tx.atomic)).collect::<Vec<_>>();
        assert!(atomic.iter().all(|id| *id == atomic[0] && id.is_some()), "one group");
    }

    #[test]
    fn a_healthy_obligation_is_left_alone() {
        // 20 SOL at $80: $1,200 of limit against $1,000.
        assert!(step(&mut chain(80, 20_000_000_000), 3).is_empty());
    }

    #[test]
    fn a_session_without_an_upstream_does_nothing() {
        let mut host = chain(60, 20_000_000_000);
        host.accounts.remove(&MAPPINGS);
        assert!(step(&mut host, 3).is_empty());
    }

    #[test]
    fn a_sale_pays_less_than_the_mid_and_more_for_more() {
        let pool = PoolState { venue: VenueId::OWN, fee_rate: 0.0004, liquidity: 1e13 as u128, sqrt_price_x64: ((0.07f64).sqrt() * 2f64.powi(64)) as u128, sol_is_token_0: true };
        let one = sale(&pool, 1.0).unwrap();
        let hundred = sale(&pool, 100.0).unwrap();
        assert!(one < 70.0 * (1.0 - 0.0004) + 1e-9 && one > 69.9);
        assert!(hundred / 100.0 < one, "impact");
        assert!(hundred > 99.0 * one);
    }

    #[test]
    fn amounts_round_toward_less() {
        assert_eq!(lots(1.5).unwrap().get(), 1_500_000_000);
        assert_eq!(lots(0.0), None);
        assert_eq!(lots(f64::NAN), None);
        assert_eq!(ticks(69.53).unwrap().get(), 69_530_000_000);
        assert_eq!(cents_down(69.539), 69.53);
    }
}
