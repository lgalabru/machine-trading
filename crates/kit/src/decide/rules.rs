//! What a strategy's author says its intents must never do, beyond what
//! [`Intents`] already keep (every line within its market's cap, a
//! reduce-only one within flat): a price far from the mark, new risk on the
//! last step, new risk with no drawdown left. [`Rules::check`] is plain
//! code over one step's [`Now`], the [`Perp`] it watched and the intents it
//! left: an ordinary test calls it, and [`prove`](crate::prove) checks it
//! over every step a [`Domain`](crate::prove::Domain) allows.

use super::{
    Intent, Intents, Now, Perp,
    units::{BPS_MAX, Bps},
};

/// A strategy's own rules on a perp. Every rule is off by default: the
/// author turns on what they mean.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rules {
    /// Every price on the perp (a take's limit, a resting order's price) is
    /// within this share of the mark, either way.
    pub band: Option<Bps>,
    /// On the last step, nothing that could leave the account holding more,
    /// either way, than before it.
    pub no_new_risk_on_last_step: bool,
    /// With no drawdown room left, the same.
    pub no_new_risk_without_drawdown_room: bool,
}

/// The first rule a step broke.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Violation {
    /// The line at `line`, in the order the intents were added, prices
    /// outside the band.
    OutsideBand { line: usize },
    /// The step could leave the account holding more than before it, on the
    /// last step.
    NewRiskOnLastStep,
    /// The same, with no drawdown room left.
    NewRiskWithoutDrawdownRoom,
}

impl Rules {
    /// The first rule `intents`, left by a step on `perp` at `now`, broke.
    pub fn check(&self, now: &Now, perp: &Perp, intents: &Intents) -> Result<(), Violation> {
        if let Some(band) = self.band {
            for (line, placed) in intents.lines().enumerate() {
                if placed.venue != perp.venue.venue() {
                    continue;
                }
                let price = match placed.intent {
                    Intent::Take { limit, .. } => limit,
                    Intent::Rest { price, .. } => price,
                    _ => continue,
                };
                if !within(price.get(), perp.mark.get(), band) {
                    return Err(Violation::OutsideBand { line });
                }
            }
        }
        let grows = self.adds_risk(perp, intents);
        if self.no_new_risk_on_last_step && now.is_last() && grows {
            return Err(Violation::NewRiskOnLastStep);
        }
        if self.no_new_risk_without_drawdown_room && now.drawdown_room().is_zero() && grows {
            return Err(Violation::NewRiskWithoutDrawdownRoom);
        }
        Ok(())
    }

    /// Whether the intents could leave the account holding more on `perp`,
    /// either way, than it could before the step: every resting order filled,
    /// before and after. A line that only brings the position toward flat,
    /// or cancels, adds none.
    fn adds_risk(&self, perp: &Perp, intents: &Intents) -> bool {
        let position = perp.position.wide();
        let long_before = (position + perp.resting_bids.wide()).max(0);
        let short_before = (perp.resting_asks.wide() - position).max(0);
        let long_after = intents.worst_long(perp).unwrap_or(0).max(0);
        let short_after = intents.worst_short(perp).unwrap_or(0).max(0);
        long_after > long_before || short_after > short_before
    }
}

/// Whether `price` is within `band` of `mark`, either way, exactly: no
/// division, so a proof doesn't pay for one.
fn within(price: u64, mark: u64, band: Bps) -> bool {
    let distance = u128::from(price.abs_diff(mark)) * u128::from(BPS_MAX);
    distance <= u128::from(mark) * u128::from(band.get())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decide::{
        Limits, PerpId, Position, Price, Prices, Size, Snapshot, VenueId, window::Window,
    };

    fn perp(position: i64, mark: u64) -> Perp {
        Perp {
            venue: PerpId::unchecked(VenueId::OWN),
            mark: Price::new(mark).unwrap(),
            oracle: Price::new(mark).unwrap(),
            index: Price::new(mark).unwrap(),
            mark_fine: Price::new(mark).unwrap().into(),
            oracle_fine: Price::new(mark).unwrap().into(),
            index_fine: Price::new(mark).unwrap().into(),
            best_bid: None,
            best_ask: None,
            depth: None,
            position: Position::new(position).unwrap(),
            resting_bids: Size::ZERO,
            resting_asks: Size::ZERO,
            orders: Window::new(),
            cap: Size::new(100).unwrap(),
            scale: crate::decide::Scale::POOL,
        }
    }

    fn intents_on(perp: &Perp) -> Intents {
        Intents::for_snapshot(&Snapshot {
            prices: Prices {
                mark: perp.mark,
                ..Prices::default()
            },
            account: crate::decide::Account {
                position: perp.position,
                ..Default::default()
            },
            limits: Limits {
                cap: perp.cap,
                drawdown_max: crate::decide::Money::MAX,
            },
            ..Snapshot::default()
        })
    }

    fn now(steps_left: u64) -> Now {
        let mut snapshot = Snapshot::default();
        snapshot.clock.steps_left = steps_left;
        snapshot.limits.drawdown_max = crate::decide::Money::MAX;
        snapshot.now()
    }

    #[test]
    fn a_price_outside_the_band_is_named_by_its_line() {
        let perp = perp(0, 10_000);
        let rules = Rules {
            band: Some(crate::decide::pct(1)),
            ..Rules::default()
        };
        let mut intents = intents_on(&perp);
        intents
            .on(&perp)
            .bid(Price::new(9_900).unwrap(), Size::new(1).unwrap());
        assert_eq!(rules.check(&now(5), &perp, &intents), Ok(()), "1% is in");
        intents
            .on(&perp)
            .ask(Price::new(10_101).unwrap(), Size::new(1).unwrap());
        assert_eq!(
            rules.check(&now(5), &perp, &intents),
            Err(Violation::OutsideBand { line: 1 })
        );
    }

    #[test]
    fn closing_on_the_last_step_is_no_new_risk_and_opening_is() {
        let rules = Rules {
            no_new_risk_on_last_step: true,
            ..Rules::default()
        };
        let long = perp(30, 10_000);
        let mut closing = intents_on(&long);
        closing.on(&long).target(Position::FLAT);
        assert_eq!(rules.check(&now(0), &long, &closing), Ok(()));
        let mut flipping = intents_on(&long);
        flipping.on(&long).target(Position::new(-30).unwrap());
        assert_eq!(
            rules.check(&now(0), &long, &flipping),
            Err(Violation::NewRiskOnLastStep),
            "short 30 is risk the account didn't have"
        );
        assert_eq!(
            rules.check(&now(3), &long, &flipping),
            Ok(()),
            "not the last step"
        );
    }
}
