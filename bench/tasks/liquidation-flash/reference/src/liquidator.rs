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
//! Everything it reads is a feed, named by the session's venue metadata:
//! the two reserves, the lending market, the pools (and, read in the same
//! step through [`Strategy::follow`], a Raydium pool's config), Scope's
//! mappings, the market's obligations and the wrapped SOL it holds. The
//! valuation is the research's arithmetic in `f64`; what the sheet sends is
//! in the venues' exact units.

use mtx_kit::{prelude::*, serde_json};

/// Kamino Lend.
pub const KLEND: &str = "KLend2g3cP87fffoy8q1mQqGKjrxjC8boSyAYavgmjD";
const WRAPPED_SOL: &str = "So11111111111111111111111111111111111111112";
/// Kamino's fixed-point scale, 2^60.
const SF: f64 = (1u64 << 60) as f64;
/// Scope's entries, and where `OracleMappings::generic` starts: 20 bytes
/// per entry, after a discriminator, 512 keys, types, two-byte tolerances,
/// TWAP masks and two-byte reference prices (Scope `a09283d`): a pushed
/// entry's `FixedPrice` upstream.
const SCOPE_ENTRIES: usize = 512;
const MAPPINGS_GENERIC_AT: usize = 8 + 512 * 32 + 512 + 512 * 2 + 512 + 512 * 2;
/// The bytes of a reserve the liquidator reads (klend's layout): up to its
/// borrow factor, at 5008.
const RESERVE_LEN_MIN: usize = 5016;
/// An obligation's account size, and where its parts are (klend's layout).
const OBLIGATION_LEN: u64 = 3344;
const OBLIGATION_MARKET_AT: u32 = 32;
const OBLIGATION_OWNER_AT: usize = 64;
const DEPOSITS_AT: usize = 96;
const DEPOSIT_LEN: usize = 136;
const DEPOSITS_MAX: usize = 8;
const BORROWS_AT: usize = 1208;
const BORROW_LEN: usize = 200;
const BORROWS_MAX: usize = 5;
const ELEVATION_GROUP_AT: usize = 2285;
/// A lending market's close factor, its least debt closed in full and its
/// most liquidated at once (whole USD), and its 32 elevation groups of 72
/// bytes (NOTES.md §4, `fetch_markets.py`).
const CLOSE_FACTOR_AT: usize = 126;
const MIN_FULL_AT: usize = 128;
const MAX_AT_ONCE_AT: usize = 136;
const ELEVATION_GROUPS_AT: usize = 200;
const ELEVATION_GROUP_LEN: usize = 72;
const ELEVATION_GROUPS_MAX: usize = 32;
const MARKET_LEN_MIN: usize = ELEVATION_GROUPS_AT + ELEVATION_GROUP_LEN * ELEVATION_GROUPS_MAX;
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

/// A reserve of the session: its venue, its account and its market.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ReserveVenue {
    id: VenueId,
    address: Address,
    market: Address,
}

/// What the liquidator carries from step to step: the session's venues as
/// its metadata names them, and the obligations it sent for.
#[derive(Debug, Clone, Copy)]
pub struct State<M: Copy> {
    /// The session holds SOL's and USDC's reserves and a pool: otherwise
    /// it does nothing.
    ready: bool,
    sol: ReserveVenue,
    usdc: ReserveVenue,
    pools: [Option<(VenueId, Address)>; POOLS_MAX],
    /// SOL's Scope mappings and its pushed entry, where the session pushes
    /// one.
    scope: Option<(Address, u16)>,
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
        reserves: Accounts<Reserve, 2>,
        market: LendingMarket,
        pools: Accounts<PoolState, POOLS_MAX>,
        configs: Accounts<RaydiumConfig, POOLS_MAX>,
        mappings: Accounts<ScopeMappings, 1>,
        obligations: Scan<Obligation, OBLIGATIONS_MAX>,
        wrapped: Holdings,
    }
}

impl<B: Bidding> Strategy for Liquidator<B> {
    type State = State<B::Memory>;
    type Feeds = Inputs;

    fn init(&self, session: &Session) -> (State<B::Memory>, InputsSources) {
        let state = start(session, self.bidding.learn(session));
        (state, sources(&state))
    }

    /// A Raydium pool names its fee's config: read it in the same step, at
    /// the pool's place.
    fn follow(&self, _: &State<B::Memory>, _: &Market, feeds: &Inputs, sources: &mut InputsSources) -> bool {
        let Ok(pools) = feeds.pools.value.as_ref() else {
            return false;
        };
        let mut changed = false;
        for (index, pool) in pools.iter() {
            let config = match pool {
                Ok(PoolState { kind: PoolKind::Raydium { config }, .. }) => Some(*config),
                _ => None,
            };
            if sources.configs.addresses()[index] != config {
                sources.configs.set(index, config).expect("a pool's place is a config's");
                changed = true;
            }
        }
        changed
    }

    fn decide(
        &self,
        state: &State<B::Memory>,
        market: &Market,
        feeds: &Inputs,
        sheet: &mut Sheet,
    ) -> State<B::Memory> {
        let mut next = *state;
        if !state.ready {
            return next;
        }
        log_sends(state, market);
        let k = market.clock.step;
        next.tried = Window::of(state.tried.iter().copied().filter(|(_, at)| k < at + RETRY_STEPS));
        let Some(read) = Valuation::of(&next, feeds, self.bidding.source()) else {
            return next;
        };
        for found in read.opportunities(&next) {
            let Some(tip) = self.bidding.tip(&state.memory, &found) else {
                log(&format!(
                    "step {k}: staying out of {} (profit ${:.2})",
                    found.obligation.to_base58(),
                    found.profit_usd
                ));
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

/// A reserve as the session's metadata names it.
struct ReserveKeys {
    venue: ReserveVenue,
    mint: String,
    scope: Option<(Address, u16)>,
}

/// The session's reserves, pools and Scope upstream, from its venue
/// metadata.
fn start<M: Copy>(session: &Session, memory: M) -> State<M> {
    let metadata: serde_json::Value = serde_json::from_str(&session.metadata).unwrap_or_default();
    let address = |text: &serde_json::Value| text.as_str().and_then(|t| Address::from_base58(t).ok());
    let reserves: Vec<ReserveKeys> = metadata["reserves"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let venue = ReserveVenue {
                id: session.venue(r["id"].as_str()?)?,
                address: address(&r["reserve"])?,
                market: address(&r["market"])?,
            };
            let entry = r["scope_entries"][0].as_u64().and_then(|e| u16::try_from(e).ok());
            let scope = address(&r["scope_mappings"]).zip(entry);
            Some(ReserveKeys { venue, mint: r["mint"].as_str()?.to_string(), scope })
        })
        .collect();
    let mut pools = [None; POOLS_MAX];
    let named = metadata["pools"].as_array().into_iter().flatten();
    let found = named.filter_map(|p| Some((session.venue(p["id"].as_str()?)?, address(&p["address"])?)));
    for (slot, pool) in pools.iter_mut().zip(found) {
        *slot = Some(pool);
    }
    let sol = reserves.iter().find(|r| r.mint == WRAPPED_SOL);
    let usdc = reserves.iter().find(|r| r.mint != WRAPPED_SOL);
    let ready = reserves.len() == 2 && sol.is_some() && usdc.is_some() && pools[0].is_some();
    log(&format!(
        "reserves {}, pools {}{}",
        reserves.len(),
        pools.iter().flatten().count(),
        if ready { "" } else { ": not SOL's and USDC's reserves and a pool, so nothing to do" }
    ));
    State {
        ready,
        sol: sol.map(|r| r.venue).unwrap_or_default(),
        usdc: usdc.map(|r| r.venue).unwrap_or_default(),
        pools,
        scope: sol.and_then(|r| r.scope),
        authority: session.authority,
        tried: Window::new(),
        memory,
    }
}

/// Where each feed comes from; the configs are followed within a step.
fn sources<M: Copy>(state: &State<M>) -> InputsSources {
    let mut reserves = AccountsSource::default();
    reserves.set(0, Some(state.sol.address)).expect("two reserves");
    reserves.set(1, Some(state.usdc.address)).expect("two reserves");
    let mut pools = AccountsSource::default();
    for (index, pool) in state.pools.iter().enumerate() {
        pools.set(index, pool.map(|(_, address)| address)).expect("a pool's place");
    }
    let mut mappings = AccountsSource::default();
    mappings.set(0, state.scope.map(|(address, _)| address)).expect("one mappings account");
    let market = state.sol.market;
    let filters = [
        Filter::DataSize(OBLIGATION_LEN),
        Filter::Memcmp { offset: OBLIGATION_MARKET_AT, bytes: Bytes::of(&market.0).expect("an address fits a filter") },
    ];
    InputsSources {
        reserves,
        market: Source::at(market),
        pools,
        configs: AccountsSource::default(),
        mappings,
        obligations: ScanSource::of(Address::from_base58(KLEND).expect("Kamino's address"), &filters)
            .expect("two filters fit a scan"),
        wrapped: HoldingsSource {
            // A session that names no authority: the default owner holds nothing.
            owner: state.authority.unwrap_or_default(),
            mint: Address::from_base58(WRAPPED_SOL).expect("wrapped SOL's address"),
        },
    }
}

/// What became of the last step's liquidations.
fn log_sends<M: Copy>(state: &State<M>, market: &Market) {
    for send in market.sends.iter().filter(|s| s.step + 1 == market.clock.step) {
        if send.venue == Some(state.usdc.id) {
            log(&format!("step {}: a liquidation group's line: {:?}, tip {:?}", send.step, send.state, send.tip));
        }
    }
}

/// One step's reads, valued: the venues and terms an opportunity needs.
struct Valuation<'a> {
    sol: ReserveVenue,
    usdc: ReserveVenue,
    sol_terms: Terms,
    usdc_terms: Terms,
    rules: MarketRules,
    /// SOL at the price obligations are valued at, and over Scope's.
    upstream: f64,
    ratio: f64,
    pools: Vec<(VenueId, PoolState, Option<RaydiumConfig>)>,
    obligations: &'a Scan<Obligation, OBLIGATIONS_MAX>,
}

impl<'a> Valuation<'a> {
    fn of<M: Copy>(state: &State<M>, feeds: &'a Inputs, source: PriceSource) -> Option<Valuation<'a>> {
        let reserves = feeds.reserves.value.as_ref().ok()?;
        let reserve = |index| reserves.get(index)?.as_ref().ok();
        let (sol_terms, usdc_terms) = (reserve(0)?.terms, reserve(1)?.terms);
        if !(sol_terms.price > 0.0 && usdc_terms.price > 0.0) {
            return None;
        }
        let rules = feeds.market.value.as_ref().ok()?.rules;
        let pushed = upstream(state, feeds);
        let upstream = match source {
            PriceSource::Upstream => pushed?,
            // A Scope reader values at Scope's own price; it still needs a
            // session with an upstream, as every bot of the task does.
            PriceSource::Scope => {
                pushed?;
                sol_terms.price
            }
        };
        let pools_read = feeds.pools.value.as_ref().ok()?;
        let configs = feeds.configs.value.as_ref().ok();
        let pools = state
            .pools
            .iter()
            .enumerate()
            .filter_map(|(index, venue)| {
                let pool = *pools_read.get(index)?.as_ref().ok()?;
                let config = configs.and_then(|c| c.get(index)?.as_ref().ok().copied());
                Some(((*venue)?.0, pool, config))
            })
            .collect();
        let obligations = feeds.obligations.value.as_ref().ok()?;
        Some(Valuation {
            sol: state.sol,
            usdc: state.usdc,
            sol_terms,
            usdc_terms,
            rules,
            upstream,
            ratio: upstream / sol_terms.price,
            pools,
            obligations,
        })
    }

    /// Every liquidation worth making now, the largest first.
    fn opportunities<M: Copy>(&self, state: &State<M>) -> Vec<Opportunity> {
        let mut found: Vec<Opportunity> = Vec::new();
        for (address, obligation) in self.obligations.found.iter() {
            if Some(obligation.owner) == state.authority || state.tried.iter().any(|(a, _)| a == address) {
                continue;
            }
            let group = match usize::from(obligation.elevation_group) {
                0 => None,
                id => self.rules.groups.get(id - 1).copied().flatten(),
            };
            let Some(value) = self.value(obligation, group) else {
                continue;
            };
            if value.health_upstream >= LIQUIDATABLE_BELOW || value.owed_usdc <= 0.0 {
                continue;
            }
            if let Some(o) = self.opportunity(*address, &value) {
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
        for (reserve, amount) in obligation.deposits.iter().flatten() {
            let t = self.terms_of(reserve)?;
            let value = *amount as f64 * t.rate * t.price / 10f64.powi(t.decimals);
            let threshold = group_threshold.unwrap_or(t.threshold);
            let moved = if *reserve == self.sol.address { self.ratio } else { 1.0 };
            limit_scope += value * threshold;
            limit_upstream += value * moved * threshold;
        }
        for (reserve, borrowed_sf) in obligation.borrows.iter().flatten() {
            let t = self.terms_of(reserve)?;
            let units = *borrowed_sf as f64 / SF / 10f64.powi(t.decimals);
            // In an elevation group, debt counts at its value.
            let factor = if group_threshold.is_some() { 1.0 } else { t.borrow_factor };
            let moved = if *reserve == self.sol.address { self.ratio } else { 1.0 };
            debt_scope += units * t.price * factor;
            debt_upstream += units * t.price * moved * factor;
            if *reserve != self.sol.address {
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
    fn best_sale(&self, sol: f64) -> Option<(VenueId, f64)> {
        self.pools
            .iter()
            .filter_map(|(id, pool, config)| Some((*id, sale(pool, config.as_ref(), sol)?)))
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
    let (sol, usdc) = (read.sol.id, read.usdc.id);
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

/// SOL's upstream price: its pushed Scope entry's `FixedPrice`, in its
/// mappings.
fn upstream<M: Copy>(state: &State<M>, feeds: &Inputs) -> Option<f64> {
    let entry = usize::from(state.scope?.1);
    let mappings = feeds.mappings.value.as_ref().ok()?.get(0)?.as_ref().ok()?;
    let (value, exponent) = *mappings.fixed.get(entry)?;
    let price = value as f64 / 10f64.powi(exponent as i32);
    (price.is_finite() && price > 0.0).then_some(price)
}

/// USDC a pool pays for `sol`, after its fee, within its current tick
/// range: exact while the sale crosses no initialized tick, which a sale
/// of a few hundred SOL on the session's pools doesn't (500 SOL moved
/// Whirlpool 3 bp and Raydium 15 bp). `None` for a Raydium pool whose
/// config isn't read yet.
fn sale(pool: &PoolState, config: Option<&RaydiumConfig>, sol: f64) -> Option<f64> {
    assert!(sol >= 0.0);
    let fee = match pool.kind {
        PoolKind::Whirlpool { fee_rate } => fee_rate,
        PoolKind::Raydium { .. } => config?.fee_rate,
    };
    let sqrt = pool.sqrt_price_x64 as f64 / 2f64.powi(64);
    let liquidity = pool.liquidity as f64;
    if !(sqrt > 0.0 && liquidity > 0.0) {
        return None;
    }
    let atoms_in = sol * LAMPORTS * (1.0 - fee);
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

/// A reserve's terms: its price per whole token as of its last refresh,
/// its collateral's exchange rate, liquidation threshold, borrow factor,
/// least bonus, the protocol's share of a bonus, and its decimals.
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

/// A Kamino reserve, as the liquidator reads it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reserve {
    terms: Terms,
}

impl Decode for Reserve {
    fn decode(_: &Address, data: &[u8]) -> Result<Self, FeedError> {
        if data.len() < RESERVE_LEN_MIN {
            return Err(FeedError::Undecodable);
        }
        let collateral = u64_at(data, 2592);
        let supply = u64_at(data, 224) + sf_at(data, 232) - sf_at(data, 344) - sf_at(data, 360) - sf_at(data, 376);
        let protocol_pct = data[4871];
        Ok(Reserve {
            terms: Terms {
                price: sf_at(data, 248),
                rate: if collateral > 0.0 { supply / collateral } else { 1.0 },
                threshold: f64::from(data[4873]) / 100.0,
                borrow_factor: u64_at(data, 5008) / 100.0,
                bonus: f64::from(u16::from_le_bytes([data[4874], data[4875]])) / 10_000.0,
                protocol_share: if protocol_pct <= 100 { f64::from(protocol_pct) / 100.0 } else { PROTOCOL_SHARE_DEFAULT },
                decimals: u64_at(data, 272) as i32,
            },
        })
    }
}

/// The lending market's liquidation rules.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct MarketRules {
    close_factor: f64,
    min_full_usd: f64,
    max_at_once_usd: f64,
    /// Each elevation group's liquidation threshold, at its id less one
    /// (id 0 is no group).
    groups: [Option<f64>; ELEVATION_GROUPS_MAX],
}

/// A Kamino lending market, as the liquidator reads it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LendingMarket {
    rules: MarketRules,
}

impl Decode for LendingMarket {
    fn decode(_: &Address, data: &[u8]) -> Result<Self, FeedError> {
        if data.len() < MARKET_LEN_MIN {
            return Err(FeedError::Undecodable);
        }
        let mut groups = [None; ELEVATION_GROUPS_MAX];
        for i in 0..ELEVATION_GROUPS_MAX {
            let at = ELEVATION_GROUPS_AT + ELEVATION_GROUP_LEN * i;
            let (id, threshold) = (usize::from(data[at + 2]), data[at + 4]);
            if id > 0 && id <= ELEVATION_GROUPS_MAX && threshold > 0 {
                groups[id - 1] = Some(f64::from(threshold) / 100.0);
            }
        }
        Ok(LendingMarket {
            rules: MarketRules {
                close_factor: f64::from(data[CLOSE_FACTOR_AT]) / 100.0,
                min_full_usd: u64_at(data, MIN_FULL_AT),
                max_at_once_usd: u64_at(data, MAX_AT_ONCE_AT),
                groups,
            },
        })
    }
}

/// A Kamino obligation: its owner, e-mode group, deposits (reserve,
/// collateral amount) and borrows (reserve, borrowed amount in 2^60ths).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Obligation {
    owner: Address,
    elevation_group: u8,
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
        Ok(Obligation { owner: key(data, OBLIGATION_OWNER_AT), elevation_group: data[ELEVATION_GROUP_AT], deposits, borrows })
    }
}

/// A pool's kind: a Whirlpool's fee is its own, a Raydium pool's is its
/// config's.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PoolKind {
    Whirlpool { fee_rate: f64 },
    Raydium { config: Address },
}

/// A concentrated-liquidity pool, as the liquidator reads it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PoolState {
    kind: PoolKind,
    liquidity: u128,
    sqrt_price_x64: u128,
    sol_is_token_0: bool,
}

/// Account sizes of a Whirlpool and of a Raydium CLMM pool.
const WHIRLPOOL_LEN: usize = 653;
const RAYDIUM_POOL_LEN: usize = 1544;

impl Decode for PoolState {
    fn decode(_: &Address, data: &[u8]) -> Result<Self, FeedError> {
        let wrapped = Address::from_base58(WRAPPED_SOL).expect("wrapped SOL's address");
        match data.len() {
            WHIRLPOOL_LEN => Ok(PoolState {
                kind: PoolKind::Whirlpool { fee_rate: f64::from(u16::from_le_bytes([data[45], data[46]])) / 1e6 },
                liquidity: u128_at(data, 49),
                sqrt_price_x64: u128_at(data, 65),
                sol_is_token_0: key(data, 101) == wrapped,
            }),
            RAYDIUM_POOL_LEN => Ok(PoolState {
                kind: PoolKind::Raydium { config: key(data, 9) },
                liquidity: u128_at(data, 237),
                sqrt_price_x64: u128_at(data, 253),
                sol_is_token_0: key(data, 73) == wrapped,
            }),
            _ => Err(FeedError::Undecodable),
        }
    }
}

/// A Raydium CLMM config's trade fee, a share.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RaydiumConfig {
    fee_rate: f64,
}

/// Where a Raydium config keeps its trade fee rate.
const RAYDIUM_FEE_AT: usize = 47;

impl Decode for RaydiumConfig {
    fn decode(_: &Address, data: &[u8]) -> Result<Self, FeedError> {
        let rate = data.get(RAYDIUM_FEE_AT..RAYDIUM_FEE_AT + 4).ok_or(FeedError::Undecodable)?;
        Ok(RaydiumConfig { fee_rate: f64::from(u32::from_le_bytes(rate.try_into().expect("four bytes"))) / 1e6 })
    }
}

/// Scope's mappings: every entry's `FixedPrice` (value, exponent), which a
/// pushed entry holds its upstream in.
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

#[cfg(test)]
mod tests {
    use super::*;

    fn whirlpool(price: f64) -> PoolState {
        let mut data = vec![0u8; WHIRLPOOL_LEN];
        data[45..47].copy_from_slice(&400u16.to_le_bytes());
        let sqrt = price.sqrt() * 2f64.powi(64);
        data[65..81].copy_from_slice(&(sqrt as u128).to_le_bytes());
        data[49..65].copy_from_slice(&(1e13 as u128).to_le_bytes());
        let wsol = Address::from_base58(WRAPPED_SOL).unwrap();
        data[101..133].copy_from_slice(&wsol.0);
        <PoolState as Decode>::decode(&Address::default(), &data).unwrap()
    }

    #[test]
    fn a_sale_pays_less_than_the_mid_and_more_for_more() {
        // A pool at $70 a SOL (token 1 USDC per token 0 lamport: 0.07
        // atoms) with liquidity deep enough for a few basis points.
        let pool = whirlpool(0.07);
        let one = sale(&pool, None, 1.0).unwrap();
        let hundred = sale(&pool, None, 100.0).unwrap();
        assert!(one < 70.0 * (1.0 - 0.0004) + 1e-9 && one > 69.9);
        assert!(hundred / 100.0 < one, "impact");
        assert!(hundred > 99.0 * one);
        assert_eq!(<PoolState as Decode>::decode(&Address::default(), &[0; 10]), Err(FeedError::Undecodable));
    }

    #[test]
    fn a_raydium_pool_needs_its_config() {
        let mut data = vec![0u8; RAYDIUM_POOL_LEN];
        data[9..41].copy_from_slice(&[3; 32]);
        let sqrt = (0.07f64).sqrt() * 2f64.powi(64);
        data[253..269].copy_from_slice(&(sqrt as u128).to_le_bytes());
        data[237..253].copy_from_slice(&(1e13 as u128).to_le_bytes());
        let pool = <PoolState as Decode>::decode(&Address::default(), &data).unwrap();
        assert_eq!(pool.kind, PoolKind::Raydium { config: Address([3; 32]) });
        assert!(sale(&pool, None, 1.0).is_none());
        let config = RaydiumConfig { fee_rate: 0.0004 };
        assert!(sale(&pool, Some(&config), 1.0).is_some());
    }

    #[test]
    fn amounts_round_toward_less() {
        assert_eq!(lots(1.5).unwrap().get(), 1_500_000_000);
        assert_eq!(lots(0.0), None);
        assert_eq!(lots(f64::NAN), None);
        assert_eq!(ticks(69.53).unwrap().get(), 69_530_000_000);
        assert_eq!(cents_down(69.539), 69.53);
    }

    #[test]
    fn an_obligation_reads_its_deposits_and_borrows() {
        let mut data = vec![0u8; OBLIGATION_LEN as usize];
        data[OBLIGATION_OWNER_AT..OBLIGATION_OWNER_AT + 32].copy_from_slice(&[9; 32]);
        data[DEPOSITS_AT..DEPOSITS_AT + 32].copy_from_slice(&[1; 32]);
        data[DEPOSITS_AT + 32..DEPOSITS_AT + 40].copy_from_slice(&7u64.to_le_bytes());
        data[BORROWS_AT..BORROWS_AT + 32].copy_from_slice(&[2; 32]);
        data[BORROWS_AT + 88..BORROWS_AT + 104].copy_from_slice(&(5u128 << 60).to_le_bytes());
        data[ELEVATION_GROUP_AT] = 1;
        let obligation = <Obligation as Decode>::decode(&Address::default(), &data).unwrap();
        assert_eq!(obligation.owner, Address([9; 32]));
        assert_eq!(obligation.deposits[0], Some((Address([1; 32]), 7)));
        assert_eq!(obligation.deposits[1], None);
        assert_eq!(obligation.borrows[0], Some((Address([2; 32]), 5u128 << 60)));
        assert_eq!(obligation.elevation_group, 1);
        assert!(<Obligation as Decode>::decode(&Address::default(), &data[1..]).is_err());
    }

}
