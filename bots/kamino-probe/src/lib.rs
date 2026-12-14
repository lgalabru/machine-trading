//! A probe of a Kamino lending session (`bench/checks/kamino`): it deposits
//! 10 SPCX and borrows 300 USDC against it, tries a 1 USDC borrow every 25
//! steps (and repays it), and each step liquidates the first obligation in
//! the market it finds below health 1, from the accounts as the keeper
//! last refreshed them. Its log says what became of every line.
//!
//! It reads through the kit's lending watches: its two reserves, by name
//! (the collateral first, the debt second) and their market's obligations.

use mtx_kit::{
    decide::watch::lending::{MarketSource, Obligations, Reserve, SF_BITS},
    prelude::*,
};

/// The most obligations it looks through: a probed market has a few.
const OBLIGATIONS_MAX: usize = 64;
/// Kamino's fixed-point scale, 2^60.
const SF: f64 = (1u64 << SF_BITS) as f64;
/// A reserve's units ([`Scale::POOL`]): a billionth of a token per lot.
const LOTS_PER_TOKEN: u64 = 1_000_000_000;
/// What it deposits, borrows and probes with, in whole tokens.
const DEPOSIT_TOKENS: u64 = 10;
const BORROW_TOKENS: u64 = 300;
const PROBE_TOKENS: u64 = 1;
/// Every this many steps it probes a 1 USDC borrow, and repays it the step
/// after.
const PROBE_EVERY_STEPS: u64 = 25;
/// The share of an obligation's debt it repays.
const REPAY_SHARE: f64 = 0.2;
/// A share in basis points, as a fraction of one.
const BPS_PER_WHOLE: f64 = 10_000.0;
/// The reserves it lends on, by their ids in the mandate's universe: the
/// collateral, SPCX, and the debt, USDC.
const RESERVES: [&str; 2] = [
    "kamino:money-market:SPCX-BACKPACK",
    "kamino:money-market:USDC-BACKPACK",
];

/// The probe: its reserves, collateral first and debt second,
/// and its own authority.
#[derive(Debug, Clone, Copy, Default)]
pub struct Probe {
    reserves: [Option<ReserveId>; 2],
    authority: Option<Address>,
}

mtx_kit::watches! {
    pub struct Inputs, sources InputsSources {
        collateral: Reserve,
        debt: Reserve,
        obligations: Obligations<OBLIGATIONS_MAX>,
    }
}

impl Strategy for Probe {
    type Watch = Inputs;

    /// Its two reserves, by name: a session without either is refused
    /// before its first step.
    fn start(&mut self, session: &Session) -> Result<InputsSources, Unresolved> {
        self.authority = session.authority;
        let collateral = session.reserve(RESERVES[0])?.id;
        let debt = session.reserve(RESERVES[1])?.id;
        self.reserves = [Some(collateral), Some(debt)];
        log(&format!("reserves: {}, {}", RESERVES[0], RESERVES[1]));
        Ok(InputsSources {
            collateral,
            debt,
            obligations: MarketSource::Of(collateral),
        })
    }

    fn step(&mut self, now: &Now, feeds: &Inputs, intents: &mut Intents) {
        for send in now.sends.iter() {
            log(&format!(
                "step {}: {:?} at {:?}: {:?}",
                send.step, send.source, send.venue, send.state
            ));
        }
        let [Some(collateral), Some(debt)] = self.reserves else {
            return;
        };
        let tokens =
            |count: u64| Size::new(count * LOTS_PER_TOKEN).expect("a few tokens fit in lots");
        // A refusal is a line the host logs as missing; the probe goes on.
        match now.step {
            0 => {
                intents.on(collateral).deposit(Some(tokens(DEPOSIT_TOKENS)));
                return;
            }
            1 => {
                intents.on(debt).borrow(Some(tokens(BORROW_TOKENS)));
                return;
            }
            k if k > 2 && k % PROBE_EVERY_STEPS == 0 => {
                log(&format!("step {k}: probing a 1 USDC borrow"));
                intents.on(debt).borrow(Some(tokens(PROBE_TOKENS)));
            }
            k if k > 2 && k % PROBE_EVERY_STEPS == 1 => {
                intents.on(debt).repay(Some(tokens(PROBE_TOKENS)));
            }
            _ => {}
        }
        if let Some((obligation, take, owed)) = liquidatable(self, feeds) {
            log(&format!(
                "step {}: liquidating {}, {owed:.2} owed",
                now.step,
                obligation.to_base58()
            ));
            let repay = (owed * REPAY_SHARE * LOTS_PER_TOKEN as f64).floor();
            if let Ok(repay) = Size::new(repay as u64) {
                intents.on(debt).liquidate(obligation, take, repay, None);
            }
        }
    }
}

/// What the probe values a reserve at: its price per atom, collateral
/// exchange rate, liquidation threshold and borrow factor, from the
/// watch's raw numbers in the order it always summed them.
#[derive(Debug, Clone, Copy)]
struct Terms {
    venue: ReserveId,
    address: Address,
    price_per_atom: f64,
    rate: f64,
    liquidation: f64,
    borrow_factor: f64,
}

impl Terms {
    fn of(reserve: &Reserve) -> Terms {
        let sf = |value: u128| value as f64 / SF;
        let supply = reserve.available_atoms as f64 + sf(reserve.borrowed_sf)
            - sf(reserve.protocol_fees_sf)
            - sf(reserve.referrer_fees_sf)
            - sf(reserve.pending_referrer_fees_sf);
        let collateral = reserve.collateral_supply as f64;
        Terms {
            venue: reserve.venue,
            address: reserve.address,
            price_per_atom: sf(reserve.price_sf) / 10f64.powi(i32::from(reserve.decimals)),
            rate: if collateral > 0.0 {
                supply / collateral
            } else {
                1.0
            },
            liquidation: f64::from(reserve.liquidation_threshold.get()) / BPS_PER_WHOLE,
            borrow_factor: reserve.borrow_factor_pct as f64 / 100.0,
        }
    }
}

/// The first obligation of someone else's below health 1, in address
/// order: its address, the reserve to take collateral at, and its debt in
/// the debt asset's units (a dollar).
fn liquidatable(probe: &Probe, feeds: &Inputs) -> Option<(Address, ReserveId, f64)> {
    let reserves = [
        feeds.collateral.value.as_ref().ok().map(Terms::of),
        feeds.debt.value.as_ref().ok().map(Terms::of),
    ];
    let of = |address: &Address| {
        reserves
            .iter()
            .flatten()
            .find(|t| t.address == *address)
            .copied()
    };
    for obligation in feeds.obligations.value.as_ref().ok()?.found.iter() {
        if Some(obligation.owner) == probe.authority {
            continue;
        }
        let (mut threshold, mut debt) = (0.0, 0.0);
        let (mut best_collateral, mut best_debt): ((f64, Option<ReserveId>), f64) =
            ((0.0, None), 0.0);
        for deposit in obligation.deposits.iter().flatten() {
            let Some(t) = of(&deposit.reserve) else {
                continue;
            };
            let value = deposit.collateral as f64 * t.rate * t.price_per_atom;
            threshold += value * t.liquidation;
            if value > best_collateral.0 {
                best_collateral = (value, Some(t.venue));
            }
        }
        for borrow in obligation.borrows.iter().flatten() {
            let Some(t) = of(&borrow.reserve) else {
                continue;
            };
            let value = borrow.borrowed_sf as f64 / SF * t.price_per_atom;
            debt += value * t.borrow_factor;
            best_debt = best_debt.max(value);
        }
        if debt > 0.0 && threshold / debt < 1.0 {
            return Some((obligation.address, best_collateral.1?, best_debt));
        }
    }
    None
}

mtx_kit::export!(Probe);
