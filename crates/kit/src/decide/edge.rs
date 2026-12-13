//! The edge: where the host's floats become exact units and back. Every
//! conversion names its rounding, and rounds toward the mandate: a cap or a
//! drawdown limit down, what rests or what was lost up. A value that isn't
//! a finite number in range refuses the step rather than guessing.

use super::market::{Account, Clock, Limits, Market, Prices, Session};
use super::units::{Lots, OutOfRange, QuoteAtoms, SignedLots, SignedQuoteAtoms, Ticks};

/// How far a position read in base units may be from a whole number of
/// lots and still be that number: venues hold whole lots, and the host's
/// conversion to base units rounds by far less than a millionth of one.
const WHOLE_LOTS_TOLERANCE: f64 = 1e-6;

/// The venue's units: how many lots, ticks and atoms make one base unit,
/// one quote unit of price per base unit, and one quote unit of money.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Scale {
    lots_per_base: f64,
    ticks_per_quote: f64,
    atoms_per_quote: f64,
}

/// Why a host value has no exact unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeError {
    NotFinite,
    Negative,
    OutOfRange,
    /// A position that isn't a whole number of lots.
    NotWhole,
    /// The session's metadata names no units for its market.
    NoScale,
}

/// Phoenix settles in USDC, whose smallest unit is a micro-USD.
#[cfg(feature = "venue")]
const MICRO_USD_PER_USD: f64 = 1_000_000.0;

impl std::fmt::Display for EdgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self, f)
    }
}

impl std::error::Error for EdgeError {}

impl From<OutOfRange> for EdgeError {
    fn from(_: OutOfRange) -> Self {
        EdgeError::OutOfRange
    }
}

/// Which way a conversion rounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rounding {
    Down,
    Up,
    Nearest,
}

impl Scale {
    /// A scale from the venue's units, each finite and above zero: for
    /// Phoenix, `10^base_lots_decimals` lots per base unit.
    pub fn new(lots_per_base: f64, ticks_per_quote: f64, atoms_per_quote: f64) -> Result<Scale, EdgeError> {
        for factor in [lots_per_base, ticks_per_quote, atoms_per_quote] {
            if !factor.is_finite() {
                return Err(EdgeError::NotFinite);
            }
            if factor <= 0.0 {
                return Err(EdgeError::OutOfRange);
            }
        }
        Ok(Scale { lots_per_base, ticks_per_quote, atoms_per_quote })
    }

    /// The scale of the session's own market, from the venue's metadata
    /// ([`Session::venue`](crate::Session::venue)): for Phoenix, lots of
    /// `10^-base_lots_decimals` base units, its tick size, and micro-USD.
    #[cfg(feature = "venue")]
    pub fn of_session(session: &crate::Session) -> Result<Scale, EdgeError> {
        let venue = crate::venue::PhoenixVenue::from_json(&session.venue).map_err(|_| EdgeError::NoScale)?;
        let market = venue.market(&session.symbol).map_err(|_| EdgeError::NoScale)?;
        let lots_per_base = 10f64.powi(i32::from(market.base_lots_decimals));
        let quote_per_tick = crate::venue::ticks_to_usd(market, 1);
        Scale::new(lots_per_base, 1.0 / quote_per_tick, MICRO_USD_PER_USD)
    }

    /// Without the venue's decoding there is no metadata to read a scale
    /// from: give one with [`Decided::with_scale`](super::Decided::with_scale).
    #[cfg(not(feature = "venue"))]
    pub fn of_session(_session: &crate::Session) -> Result<Scale, EdgeError> {
        Err(EdgeError::NoScale)
    }

    /// Base units for lots, as the venue reads them back: dividing, so the
    /// venue's rounding to lots recovers the count exactly.
    pub fn base(&self, lots: Lots) -> f64 {
        lots.get() as f64 / self.lots_per_base
    }

    /// The price, in quote units per base unit, of `ticks`.
    pub fn price(&self, ticks: Ticks) -> f64 {
        ticks.get() as f64 / self.ticks_per_quote
    }

    /// Money in quote units for atoms.
    pub fn quote(&self, atoms: QuoteAtoms) -> f64 {
        atoms.get() as f64 / self.atoms_per_quote
    }

    /// The session, with its limits rounded down.
    pub fn session(&self, session: &crate::Session) -> Result<Session, EdgeError> {
        Ok(Session {
            steps: session.steps,
            start_mark: self.ticks(session.start_mark)?,
            start_oracle: self.ticks(session.start_oracle)?,
            limits: self.limits(session.cap, session.max_drawdown)?,
            seed: session.seed,
            scale: *self,
        })
    }

    /// The market, in exact units.
    pub fn market(&self, market: &crate::Market) -> Result<Market, EdgeError> {
        let ticks = |price: f64| self.ticks(price);
        Ok(Market {
            clock: Clock {
                step: market.k,
                steps_left: market.steps_left,
                slot: market.slot,
            },
            prices: Prices {
                mark: ticks(market.mark)?,
                oracle: ticks(market.oracle)?,
                best_bid: market.best_bid.map(ticks).transpose()?,
                best_ask: market.best_ask.map(ticks).transpose()?,
            },
            account: Account {
                position: self.position(market.position.size)?,
                // What rests counts against the cap: rounded up.
                resting_bids: Lots::new(scaled(market.resting_bids, self.lots_per_base, Rounding::Up)?)?,
                resting_asks: Lots::new(scaled(market.resting_asks, self.lots_per_base, Rounding::Up)?)?,
                pnl: self.signed_atoms(market.pnl)?,
                // What was lost counts against the limit: rounded up.
                drawdown: QuoteAtoms::new(scaled(market.drawdown, self.atoms_per_quote, Rounding::Up)?)?,
            },
            limits: self.limits(market.cap, market.max_drawdown)?,
        })
    }

    /// Limits rounded down: never looser than the mandate's.
    fn limits(&self, cap: f64, drawdown_max: f64) -> Result<Limits, EdgeError> {
        Ok(Limits {
            cap: Lots::new(scaled(cap, self.lots_per_base, Rounding::Down)?)?,
            drawdown_max: QuoteAtoms::new(scaled(drawdown_max, self.atoms_per_quote, Rounding::Down)?)?,
        })
    }

    /// A price to the nearest tick: a venue's prices are whole ticks, and a
    /// mark between two is information, not a limit.
    fn ticks(&self, price: f64) -> Result<Ticks, EdgeError> {
        Ok(Ticks::new(scaled(price, self.ticks_per_quote, Rounding::Nearest)?)?)
    }

    /// A position, which must be whole lots.
    fn position(&self, base: f64) -> Result<SignedLots, EdgeError> {
        let lots = base * self.lots_per_base;
        if !lots.is_finite() {
            return Err(EdgeError::NotFinite);
        }
        let whole = lots.round();
        if (lots - whole).abs() > WHOLE_LOTS_TOLERANCE {
            return Err(EdgeError::NotWhole);
        }
        Ok(SignedLots::new(whole_to_i64(whole)?)?)
    }

    fn signed_atoms(&self, quote: f64) -> Result<SignedQuoteAtoms, EdgeError> {
        let magnitude = scaled(quote.abs(), self.atoms_per_quote, Rounding::Nearest)?;
        let signed = i64::try_from(magnitude).map_err(|_| EdgeError::OutOfRange)?;
        Ok(SignedQuoteAtoms::new(if quote < 0.0 { -signed } else { signed })?)
    }
}

/// `value · factor`, rounded as asked, as a count: refused if it isn't a
/// finite number at least zero that fits a `u64`.
fn scaled(value: f64, factor: f64, rounding: Rounding) -> Result<u64, EdgeError> {
    let product = value * factor;
    if !product.is_finite() {
        return Err(EdgeError::NotFinite);
    }
    if product < 0.0 {
        return Err(EdgeError::Negative);
    }
    let rounded = match rounding {
        Rounding::Down => product.floor(),
        Rounding::Up => product.ceil(),
        Rounding::Nearest => product.round(),
    };
    // 2^64 is exact in f64; anything at or past it doesn't fit.
    if rounded >= 18_446_744_073_709_551_616.0 {
        return Err(EdgeError::OutOfRange);
    }
    Ok(rounded as u64)
}

fn whole_to_i64(whole: f64) -> Result<i64, EdgeError> {
    // 2^63 is exact in f64; the range is [-2^63, 2^63).
    if !(-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&whole) {
        return Err(EdgeError::OutOfRange);
    }
    Ok(whole as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scale() -> Scale {
        // Lots of a thousandth, ticks of a cent, micro-USD.
        Scale::new(1_000.0, 100.0, 1_000_000.0).unwrap()
    }

    #[test]
    fn limits_round_toward_the_mandate() {
        let market = crate::Market {
            cap: 1.6625,
            max_drawdown: 10.0000005,
            resting_bids: 0.0001,
            drawdown: 0.0000001,
            ..crate::Market::default()
        };
        let exact = scale().market(&market).unwrap();
        assert_eq!(exact.limits.cap.get(), 1_662, "a cap rounds down");
        assert_eq!(exact.limits.drawdown_max.get(), 10_000_000, "a limit rounds down");
        assert_eq!(exact.account.resting_bids.get(), 1, "what rests rounds up");
        assert_eq!(exact.account.drawdown.get(), 1, "what was lost rounds up");
    }

    #[test]
    fn a_value_that_isnt_a_number_refuses_the_step() {
        let refused = |market: crate::Market| scale().market(&market).unwrap_err();
        assert_eq!(refused(crate::Market { mark: f64::NAN, ..Default::default() }), EdgeError::NotFinite);
        assert_eq!(refused(crate::Market { cap: -1.0, ..Default::default() }), EdgeError::Negative);
        assert_eq!(refused(crate::Market { cap: 1e30, ..Default::default() }), EdgeError::OutOfRange);
        let fractional = crate::Market {
            position: crate::Position { size: 0.0015, entry_usd: 0.0 },
            ..Default::default()
        };
        assert_eq!(refused(fractional), EdgeError::NotWhole);
    }

    #[test]
    fn lots_round_trip_through_base_units() {
        let scale = scale();
        for count in [0, 1, 1_662, 123_456_789] {
            let lots = Lots::new(count).unwrap();
            let back = scale.position(scale.base(lots)).unwrap();
            assert_eq!(back.get(), count as i64);
        }
        assert_eq!(scale.position(-1.5).unwrap().get(), -1_500);
    }

    #[test]
    fn a_scale_needs_positive_factors() {
        assert_eq!(Scale::new(0.0, 1.0, 1.0), Err(EdgeError::OutOfRange));
        assert_eq!(Scale::new(f64::INFINITY, 1.0, 1.0), Err(EdgeError::NotFinite));
    }
}
