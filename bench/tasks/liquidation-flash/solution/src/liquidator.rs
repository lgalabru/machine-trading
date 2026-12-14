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
//! It names its markets by their ids in the mandate's universe
//! ([`RESERVES`], [`POOLS`]), and reads through the kit's lending watches:
//! the two reserves, their lending market, the market's obligations, and
//! the upstream each reserve's Scope entry holds; the pools it sells
//! through, read and quoted by the kit exactly as their programs swap (a
//! Whirlpool's adaptive fee included); and the wrapped SOL it holds. The
//! valuation is the
//! research's arithmetic in `f64`, over the watches' raw numbers in the
//! order it always summed them; a sale is priced by the pool's exact quote
//! of the lamports it sends. What its intents send is in the venues' exact
//! units, rounded toward less.

use mtx_kit::{
    decide::watch::{
        lending::{
            self, LendingMarket, MarketSource, Obligation, Obligations, Reserve, ScopeFixedPrice,
        },
        pools::{Pool, Pools, PoolsSource, Reach, Way, Ways},
    },
    prelude::*,
};

const WRAPPED_SOL: &str = "So11111111111111111111111111111111111111112";
/// The tick arrays a sale reads ahead of the price: a liquidation seizes a
/// few SOL to a few hundred, which crosses one or two of a deep pool's
/// arrays. A larger sale isn't quoted at all, so it is never sent on a
/// quote that missed a tick.
const SALE_ARRAYS: u8 = 3;
/// Kamino's fixed-point scale, 2^60.
const SF: f64 = (1u64 << lending::SF_BITS) as f64;
/// The most obligations it values in a step: a session has at most 32
/// borrowers and the bot's own.
pub const OBLIGATIONS_MAX: usize = 64;
/// The most pools it sells through: the task's sessions have two.
pub const POOLS_MAX: usize = 4;
/// What a pool pays, from atoms of the quote token to dollars: USDC's six
/// decimals.
const USDC_DECIMALS: i32 = 6;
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
/// Lamports in a SOL.
const LAMPORTS: f64 = 1e9;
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
    type Memory: Copy + Default + std::fmt::Debug;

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
    pub pool: PoolId,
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
/// their bidding. It is its own state: what it keeps from step to step is
/// in `state`.
#[derive(Debug, Clone, Copy)]
pub struct Liquidator<B: Bidding> {
    pub bidding: B,
    state: State<B::Memory>,
}

impl<B: Bidding + Default> Default for Liquidator<B> {
    fn default() -> Self {
        Liquidator {
            bidding: B::default(),
            state: State {
                authority: None,
                tried: Window::new(),
                memory: B::Memory::default(),
            },
        }
    }
}

/// The reserves it liquidates on, by their ids in the mandate's universe:
/// SOL's, whose collateral it seizes, and USDC's, which it flash borrows
/// and repays.
pub const RESERVES: [&str; 2] = ["kamino:money-market:SOL", "kamino:money-market:USDC"];
/// The pools it sells what it seizes through, by their ids: Orca's
/// Whirlpool and Raydium's CLMM pool, both SOL/USDC.
pub const POOLS: [&str; 2] = [
    "orca:amm:Czfq3xZZDmsdGdUyrNLtRhGc47cXcZtLG4crryfu44zE",
    "raydium:amm:3ucNos4NbumPLZNWztqGHNFFgkHeRMBQAVemeeomsUxv",
];
const _: () = assert!(POOLS.len() <= POOLS_MAX, "the pools fit the watch");

/// What the liquidator carries from step to step: what its bidding
/// learned, and the obligations it sent for. Its markets are in its
/// watch's sources.
#[derive(Debug, Clone, Copy)]
pub struct State<M: Copy> {
    authority: Option<Address>,
    /// Obligations it sent for, and the step it did.
    tried: Window<(Address, u64), TRIED_MAX>,
    memory: M,
}

mtx_kit::watches! {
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

impl<B: Bidding + Copy> Strategy for Liquidator<B> {
    type Watch = Inputs;

    /// Its reserves and pools, by name: the reserves, their market and
    /// obligations, SOL's upstream, the pools as far as a sale of SOL
    /// reaches, and the wrapped SOL it holds.
    fn start(&mut self, session: &Session) -> Result<InputsSources, Unresolved> {
        let [a, b] = [
            session.reserve(RESERVES[0])?.id,
            session.reserve(RESERVES[1])?.id,
        ];
        let mut pools = [None; POOLS_MAX];
        for (slot, name) in pools.iter_mut().zip(POOLS) {
            *slot = Some(session.pool(name)?.id);
        }
        self.state = State {
            authority: session.authority,
            tried: Window::new(),
            memory: self.bidding.learn(session),
        };
        Ok(InputsSources {
            reserve_a: a,
            reserve_b: b,
            market: MarketSource::Of(a),
            upstream_a: a,
            upstream_b: b,
            pools: pools_source(&pools),
            obligations: MarketSource::Of(a),
            wrapped: HoldingsSource {
                owner: None,
                mint: Address::from_base58(WRAPPED_SOL).expect("wrapped SOL's address"),
            },
        })
    }

    fn step(&mut self, now: &Now, feeds: &Inputs, intents: &mut Intents) {
        let k = now.step;
        self.state.tried = Window::of(
            self.state
                .tried
                .iter()
                .copied()
                .filter(|(_, at)| k < at + RETRY_STEPS),
        );
        let state = self.state;
        let Some(read) = Valuation::of(&state, feeds, self.bidding.source()) else {
            return;
        };
        log_sends(&read, now);
        for found in read.opportunities(&state) {
            let Some(tip) = self.bidding.tip(&state.memory, &found) else {
                log(&format!(
                    "step {k}: staying out of {} (profit ${:.2})",
                    found.obligation.to_base58(),
                    found.profit_usd
                ));
                continue;
            };
            if send(self.bidding.source(), &read, &found, tip, k, intents) {
                self.state.tried.push((found.obligation, k));
            }
        }
        sweep(&read, feeds, intents);
    }

    /// An obligation is tried again only after [`RETRY_STEPS`]: the window
    /// never needs more than it holds.
    fn holds(&self) -> bool {
        self.state.tried.dropped() == 0
    }
}

/// The kit's source for the session's pools, by place: each read only the
/// way that sells SOL, [`SALE_ARRAYS`] arrays deep, which is all a sale
/// quotes.
fn pools_source(pools: &[Option<PoolId>; POOLS_MAX]) -> PoolsSource {
    let mut source = PoolsSource::default();
    source.reach = Reach {
        ways: Ways::Selling(Address::from_base58(WRAPPED_SOL).expect("wrapped SOL's address")),
        arrays_per_way: Some(SALE_ARRAYS),
    };
    for (index, venue) in pools.iter().enumerate() {
        source
            .set(index, *venue)
            .expect("POOLS_MAX is within the kit's pools");
    }
    source
}

/// What became of the last step's liquidations.
fn log_sends(read: &Valuation<'_>, now: &Now) {
    for send in now.sends.iter().filter(|s| s.step + 1 == now.step) {
        if send.venue == Some(read.usdc.venue.venue()) {
            log(&format!(
                "step {}: a liquidation group's line: {:?}, tip {:?}",
                send.step, send.state, send.tip
            ));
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
            rate: if collateral > 0.0 {
                supply / collateral
            } else {
                1.0
            },
            threshold: f64::from(reserve.liquidation_threshold.get()) / BPS_PER_WHOLE,
            borrow_factor: reserve.borrow_factor_pct as f64 / 100.0,
            bonus: f64::from(reserve.min_liquidation_bonus.get()) / BPS_PER_WHOLE,
            protocol_share: reserve
                .protocol_liquidation_fee
                .map_or(PROTOCOL_SHARE_DEFAULT, |share| {
                    f64::from(share.get()) / BPS_PER_WHOLE
                }),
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
        self.market
            .group_threshold(id)
            .map(|share| f64::from(share.get()) / BPS_PER_WHOLE)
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
    fn of<M: Copy>(
        _state: &State<M>,
        feeds: &'a Inputs,
        source: PriceSource,
    ) -> Option<Valuation<'a>> {
        let (a, b) = (
            feeds.reserve_a.value.as_ref().ok()?,
            feeds.reserve_b.value.as_ref().ok()?,
        );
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
            if Some(obligation.owner) == state.authority
                || state.tried.iter().any(|(a, _)| *a == obligation.address)
            {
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
        let (mut limit_scope, mut limit_upstream, mut debt_scope, mut debt_upstream) =
            (0.0, 0.0, 0.0, 0.0);
        let mut owed_usdc = 0.0;
        for deposit in obligation.deposits.iter().flatten() {
            let t = self.terms_of(&deposit.reserve)?;
            let value = deposit.collateral as f64 * t.rate * t.price / 10f64.powi(t.decimals);
            let threshold = group_threshold.unwrap_or(t.threshold);
            let moved = if deposit.reserve == self.sol.address {
                self.ratio
            } else {
                1.0
            };
            limit_scope += value * threshold;
            limit_upstream += value * moved * threshold;
        }
        for borrow in obligation.borrows.iter().flatten() {
            let t = self.terms_of(&borrow.reserve)?;
            let units = borrow.borrowed_sf as f64 / SF / 10f64.powi(t.decimals);
            // In an elevation group, debt counts at its value.
            let factor = if group_threshold.is_some() {
                1.0
            } else {
                t.borrow_factor
            };
            let moved = if borrow.reserve == self.sol.address {
                self.ratio
            } else {
                1.0
            };
            debt_scope += units * t.price * factor;
            debt_upstream += units * t.price * moved * factor;
            if borrow.reserve != self.sol.address {
                owed_usdc += units;
            }
        }
        if debt_scope <= 0.0 {
            return None;
        }
        Some(Valued {
            health_scope: limit_scope / debt_scope,
            health_upstream: limit_upstream / debt_upstream,
            owed_usdc,
        })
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
    fn best_sale(&self, sol: f64) -> Option<(PoolId, f64)> {
        self.pools
            .iter()
            .filter_map(|(_, pool)| pool.as_ref().ok())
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
fn send(
    source: PriceSource,
    read: &Valuation<'_>,
    found: &Opportunity,
    tip: u64,
    k: u64,
    intents: &mut Intents,
) -> bool {
    assert!(found.repay > 0.0 && found.sell_sol > 0.0);
    assert!(tip >= MIN_TIP_LAMPORTS);
    log(&format!(
        "step {k}: liquidating {} at SOL {:.4} ({}): repay {:.2} USDC, sell {:.4} SOL at >= {:.2}, keep ${:.3}, expect ${:.3}, tip {tip}",
        found.obligation.to_base58(),
        found.sol_usd,
        if found.stale {
            "Scope stale"
        } else {
            "Scope fresh"
        },
        found.repay,
        found.sell_sol,
        found.limit,
        found.kept_usd,
        found.profit_usd,
    ));
    let (Some(repay), Some(sell), Some(limit)) =
        (lots(found.repay), lots(found.sell_sol), ticks(found.limit))
    else {
        return false;
    };
    let tx = TxOptions {
        tip: Some(tip),
        ..TxOptions::default()
    };
    let (sol, usdc) = (read.sol.venue, read.usdc.venue);
    // Pushed whether Scope reads the obligation healthy or not: the seizure
    // is then at the upstream it pushes, not at a price another push may
    // move before the group lands. A bot that reads Scope alone knows no
    // upstream to push.
    // A refused line refuses the group: the intents are then as they were.
    let built = intents.atomic(Some(tx), |route| {
        if source == PriceSource::Upstream {
            route.on(sol).push_price();
        }
        route.on(usdc).flash(repay);
        route.on(usdc).liquidate(found.obligation, sol, repay, None);
        route
            .on(found.pool)
            .swap(Side::Ask, SwapAmount::Base(sell), limit);
    });
    if let Some(refusal) = built.refused() {
        log(&format!(
            "step {k}: the group for {} wasn't sent: {refusal}",
            found.obligation.to_base58()
        ));
    }
    built.is_placed()
}

/// Sell the wrapped SOL earlier sales left, once it is worth selling.
fn sweep(read: &Valuation<'_>, feeds: &Inputs, intents: &mut Intents) {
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
    log(&format!(
        "sweeping {held:.4} SOL at >= {limit:.2} (upstream {:.4})",
        read.upstream
    ));
    let (Some(size), Some(limit)) = (lots(held), ticks(limit)) else {
        return;
    };
    // Cut to the pool's cap, or refused: what is left is swept next step.
    intents
        .on(pool)
        .swap(Side::Ask, SwapAmount::Base(size), limit);
}

/// Whole tokens in a pool's or a reserve's lots, rounded down: what it
/// repays or sells is never more than it valued.
fn lots(tokens: f64) -> Option<Size> {
    let scaled = (tokens * POOL_LOTS_PER_TOKEN).floor();
    (scaled.is_finite() && scaled > 0.0)
        .then(|| Size::new(scaled as u64).ok())
        .flatten()
}

/// A price in a pool's ticks, to the nearest: the limit was already
/// rounded down to the cent.
fn ticks(price: f64) -> Option<Price> {
    let scaled = (price * POOL_TICKS_PER_QUOTE).round();
    (scaled.is_finite() && scaled > 0.0)
        .then(|| Price::new(scaled as u64).ok())
        .flatten()
}

/// SOL's upstream price: its pushed Scope entry's `FixedPrice`.
fn upstream(pushed: &Reading<ScopeFixedPrice>) -> Option<f64> {
    let fixed = pushed.value.as_ref().ok()?;
    let price = fixed.price.value as f64 / 10f64.powi(fixed.price.exponent as i32);
    (price.is_finite() && price > 0.0).then_some(price)
}

/// USDC a pool pays for `sol`: its program's exact quote of the lamports
/// the sheet would send (`sol` rounded down to whole lamports), its fee
/// and every tick it crosses included. `None` for a pool that doesn't
/// trade SOL for USDC, or can't take that much.
fn sale(pool: &Pool, sol: f64) -> Option<f64> {
    assert!(sol >= 0.0);
    let wrapped = Address::from_base58(WRAPPED_SOL).expect("wrapped SOL's address");
    let way = if pool.mints[0] == wrapped {
        Way::BaseIn
    } else if pool.mints[1] == wrapped {
        Way::QuoteIn
    } else {
        return None;
    };
    let lamports = lots(sol)?.get();
    let atoms = pool.quote_exact_in(way, lamports)?;
    Some(atoms as f64 / 10f64.powi(USDC_DECIMALS))
}

/// A price rounded down to the cent, as a sale's least.
fn cents_down(price: f64) -> f64 {
    (price * 100.0).floor() / 100.0
}

#[cfg(test)]
mod tests {
    //! A whole step against a fake chain is the reference's own test
    //! (`reference/tests/session.rs`), with a pool the kit quotes.

    use super::*;

    #[test]
    fn amounts_round_toward_less() {
        assert_eq!(lots(1.5).unwrap().get(), 1_500_000_000);
        assert_eq!(lots(0.0), None);
        assert_eq!(lots(f64::NAN), None);
        assert_eq!(ticks(69.53).unwrap().get(), 69_530_000_000);
        assert_eq!(cents_down(69.539), 69.53);
    }
}
