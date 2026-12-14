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
//! It names its markets by their ids in the mandate's universe, and reads
//! through the kit's lending watches: the two reserves, their market, its
//! obligations and each reserve's Scope upstream.

use mtx_kit::{
    decide::watch::lending::{
        LendingMarket, MarketSource, Obligations, Reserve, SF_BITS, ScopeFixedPrice,
    },
    prelude::*,
};

const WRAPPED_SOL: &str = "So11111111111111111111111111111111111111112";
/// Kamino's fixed-point scale, 2^60.
const SF: f64 = (1u64 << SF_BITS) as f64;
/// The most obligations it looks through.
const OBLIGATIONS_MAX: usize = 64;
/// The close factor it uses when the market can't be read.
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
/// A share in basis points, as a fraction of one.
const BPS_PER_WHOLE: f64 = 10_000.0;
/// Its markets, by their ids in the mandate's universe: SOL's and USDC's
/// reserves, and Orca's SOL/USDC Whirlpool, which it sells through.
const RESERVES: [&str; 2] = ["kamino:money-market:SOL", "kamino:money-market:USDC"];
const POOL: &str = "orca:amm:Czfq3xZZDmsdGdUyrNLtRhGc47cXcZtLG4crryfu44zE";

/// The probe: its two reserves and Orca's pool, by id, its
/// authority, and what it sent for.
#[derive(Debug, Clone, Copy, Default)]
pub struct Probe {
    reserves: [Option<ReserveId>; 2],
    pool: Option<PoolId>,
    authority: Option<Address>,
    tried: Window<(Address, u64), TRIED_MAX>,
}

mtx_kit::watches! {
    pub struct Inputs, sources InputsSources {
        reserve_a: Reserve,
        reserve_b: Reserve,
        market: LendingMarket,
        upstream_a: ScopeFixedPrice,
        upstream_b: ScopeFixedPrice,
        obligations: Obligations<OBLIGATIONS_MAX>,
    }
}

impl Strategy for Probe {
    type Watch = Inputs;

    /// Its two reserves and Orca's pool, by name: a session without any of
    /// them is refused before its first step.
    fn start(&mut self, session: &Session) -> Result<InputsSources, Unresolved> {
        self.authority = session.authority;
        let a = session.reserve(RESERVES[0])?.id;
        let b = session.reserve(RESERVES[1])?.id;
        self.reserves = [Some(a), Some(b)];
        self.pool = Some(session.pool(POOL)?.id);
        log(&format!(
            "reserves {}, {}, pool {POOL}",
            RESERVES[0], RESERVES[1]
        ));
        Ok(InputsSources {
            reserve_a: a,
            reserve_b: b,
            market: MarketSource::Of(a),
            upstream_a: a,
            upstream_b: b,
            obligations: MarketSource::Of(a),
        })
    }

    fn step(&mut self, now: &Now, feeds: &Inputs, intents: &mut Intents) {
        for send in now.sends.iter() {
            log(&format!(
                "step {} sent: {:?} at {:?}: {:?} slot {:?} fee {:?}",
                send.step, send.source, send.venue, send.state, send.slot, send.fee
            ));
        }
        let k = now.step;
        self.tried = Window::of(
            self.tried
                .iter()
                .copied()
                .filter(|(_, at)| k < at + RETRY_STEPS),
        );
        let (Some(pool), Some(read)) = (self.pool, Seen::of(feeds)) else {
            return;
        };
        let Some(target) = read.target(self) else {
            return;
        };
        let kept_usd = target.repay * read.sol.bonus * BONUS_KEPT_SHARE;
        let tip = (BID_SHARE * kept_usd / read.upstream * 1e9) as u64;
        let sell = target.repay / read.upstream * SELL_OVER_REPAY;
        let limit = (read.upstream * SALE_FLOOR * 100.0).floor() / 100.0;
        log(&format!(
            "step {k}: liquidating {} at upstream {:.4} (Scope x{:.5}, {}): repay {:.2} USDC, sell {sell:.4} SOL at >= {limit}, tip {tip}",
            target.obligation.to_base58(),
            read.upstream,
            1.0 / read.ratio,
            if target.stale { "pushing" } else { "fresh" },
            target.repay,
        ));
        let (Some(repay), Some(sell), Some(limit)) = (lots(target.repay), lots(sell), ticks(limit))
        else {
            return;
        };
        let route = Route {
            sol: read.sol.venue,
            usdc: read.usdc.venue,
            pool,
            obligation: target.obligation,
            repay,
            sell,
            limit,
            tip,
        };
        let sent = if cfg!(feature = "split") {
            route.split(target.stale, intents)
        } else {
            route.whole(target.stale, intents)
        };
        match sent {
            Ok(()) => self.tried.push((target.obligation, k)),
            Err(refusal) => log(&format!("step {k}: not sent: {refusal}")),
        }
    }

    fn holds(&self) -> bool {
        self.tried.dropped() == 0
    }
}

/// One liquidation's lines.
struct Route {
    sol: ReserveId,
    usdc: ReserveId,
    pool: PoolId,
    obligation: Address,
    repay: Size,
    sell: Size,
    limit: Price,
    tip: u64,
}

impl Route {
    /// The whole route in one atomic group: a refused line refuses it.
    fn whole(&self, stale: bool, intents: &mut Intents) -> Result<(), Refusal> {
        let tx = TxOptions {
            tip: Some(self.tip),
            ..TxOptions::default()
        };
        intents
            .atomic(Some(tx), |group| {
                if stale {
                    group.on(self.sol).push_price();
                }
                group.on(self.usdc).flash(self.repay);
                group
                    .on(self.usdc)
                    .liquidate(self.obligation, self.sol, self.repay, None);
                group
                    .on(self.pool)
                    .swap(Side::Ask, SwapAmount::Base(self.sell), self.limit);
            })
            .checked()
    }

    /// Built with `split` (`just liquidation-flash-smoke`'s check of mandate
    /// v0.3.0's rule 11): it repays from its wallet's USDC and sells the
    /// seized SOL in a transaction of its own in the same step, so between
    /// the two the wallet holds the SOL and the rule breaks.
    fn split(&self, stale: bool, intents: &mut Intents) -> Result<(), Refusal> {
        let tx = TxOptions {
            tip: Some(self.tip),
            ..TxOptions::default()
        };
        intents
            .atomic(Some(tx), |group| {
                if stale {
                    group.on(self.sol).push_price();
                }
                group
                    .on(self.usdc)
                    .liquidate(self.obligation, self.sol, self.repay, None);
            })
            .checked()?;
        intents
            .on(self.pool)
            .tx(tx)
            .swap(Side::Ask, SwapAmount::Base(self.sell), self.limit)
            .checked()
            .map(drop)
    }
}

/// A reserve's terms as the probe values them, from the watch's raw
/// numbers in the order it always summed them.
#[derive(Debug, Clone, Copy)]
struct Terms {
    venue: ReserveId,
    address: Address,
    price_per_atom: f64,
    rate: f64,
    liquidation: f64,
    borrow_factor: f64,
    bonus: f64,
    decimals: i32,
}

impl Terms {
    fn of(reserve: &Reserve) -> Terms {
        let sf = |value: u128| value as f64 / SF;
        let supply = reserve.available_atoms as f64 + sf(reserve.borrowed_sf)
            - sf(reserve.protocol_fees_sf)
            - sf(reserve.referrer_fees_sf)
            - sf(reserve.pending_referrer_fees_sf);
        let collateral = reserve.collateral_supply as f64;
        let decimals = i32::from(reserve.decimals);
        Terms {
            venue: reserve.venue,
            address: reserve.address,
            price_per_atom: sf(reserve.price_sf) / 10f64.powi(decimals),
            rate: if collateral > 0.0 {
                supply / collateral
            } else {
                1.0
            },
            liquidation: f64::from(reserve.liquidation_threshold.get()) / BPS_PER_WHOLE,
            borrow_factor: reserve.borrow_factor_pct as f64 / 100.0,
            bonus: f64::from(reserve.min_liquidation_bonus.get()) / BPS_PER_WHOLE,
            decimals,
        }
    }
}

/// One step's reads: SOL's and USDC's terms, SOL's upstream and its ratio
/// to Scope's, the close factor and the obligations.
struct Seen<'a> {
    sol: Terms,
    usdc: Terms,
    upstream: f64,
    ratio: f64,
    close_factor: f64,
    obligations: &'a Obligations<OBLIGATIONS_MAX>,
}

impl<'a> Seen<'a> {
    fn of(feeds: &'a Inputs) -> Option<Seen<'a>> {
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
        let fixed = pushed.value.as_ref().ok()?.price;
        let upstream = fixed.value as f64 / 10f64.powi(fixed.exponent as i32);
        let sol = Terms::of(sol);
        let scope_sol = sol.price_per_atom * 10f64.powi(sol.decimals);
        let close_factor = feeds
            .market
            .value
            .as_ref()
            .map_or(CLOSE_FACTOR_DEFAULT, |market| {
                f64::from(market.close_factor.get()) / BPS_PER_WHOLE
            });
        Some(Seen {
            sol,
            usdc: Terms::of(usdc),
            upstream,
            ratio: upstream / scope_sol,
            close_factor,
            obligations: feeds.obligations.value.as_ref().ok()?,
        })
    }

    fn terms_of(&self, address: &Address) -> Option<Terms> {
        [self.sol, self.usdc]
            .into_iter()
            .find(|t| t.address == *address)
    }

    /// The largest repay among obligations liquidatable at the upstream.
    fn target(&self, probe: &Probe) -> Option<Target> {
        let mut best: Option<Target> = None;
        for obligation in self.obligations.found.iter() {
            if Some(obligation.owner) == probe.authority
                || probe.tried.iter().any(|(a, _)| *a == obligation.address)
            {
                continue;
            }
            let (mut threshold, mut threshold_scope, mut debt, mut owed) = (0.0, 0.0, 0.0, 0.0);
            for deposit in obligation.deposits.iter().flatten() {
                let Some(t) = self.terms_of(&deposit.reserve) else {
                    continue;
                };
                let value = deposit.collateral as f64 * t.rate * t.price_per_atom;
                let moved = if deposit.reserve == self.sol.address {
                    self.ratio
                } else {
                    1.0
                };
                threshold += value * moved * t.liquidation;
                threshold_scope += value * t.liquidation;
            }
            for borrow in obligation.borrows.iter().flatten() {
                let Some(t) = self.terms_of(&borrow.reserve) else {
                    continue;
                };
                let atoms = borrow.borrowed_sf as f64 / SF;
                debt += atoms * t.price_per_atom * t.borrow_factor;
                if borrow.reserve != self.sol.address {
                    owed += atoms / 10f64.powi(t.decimals);
                }
            }
            if debt <= 0.0 || threshold / debt >= 1.0 {
                continue;
            }
            let repay = owed * self.close_factor * REPAY_MARGIN;
            if best.as_ref().is_none_or(|b| repay > b.repay) {
                best = Some(Target {
                    obligation: obligation.address,
                    stale: threshold_scope / debt >= 1.0,
                    repay,
                });
            }
        }
        best
    }
}

/// A liquidation it can make: the obligation, whether Scope still reads it
/// healthy, and the USDC it repays (a dollar each).
struct Target {
    obligation: Address,
    stale: bool,
    repay: f64,
}

/// Whole tokens in a reserve's or a pool's lots, rounded down.
fn lots(tokens: f64) -> Option<Size> {
    let scaled = (tokens * LOTS_PER_TOKEN).floor();
    (scaled.is_finite() && scaled > 0.0)
        .then(|| Size::new(scaled as u64).ok())
        .flatten()
}

/// A price in a pool's ticks, to the nearest: it was rounded down to the
/// cent already.
fn ticks(price: f64) -> Option<Price> {
    let scaled = (price * TICKS_PER_QUOTE).round();
    (scaled.is_finite() && scaled > 0.0)
        .then(|| Price::new(scaled as u64).ok())
        .flatten()
}

mtx_kit::export!(Probe);
