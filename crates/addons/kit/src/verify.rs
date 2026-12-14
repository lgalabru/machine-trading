//! Check that a strategy's sheets keep the rules its author sets
//! (`docs/rfd/0009-proving-strategy-invariants.md`).
//!
//! The planner already keeps every order inside the mandate's cap
//! ([`plan_sheet`](crate::plan_sheet)). What it can't know is what the
//! strategy *meant*: a buy limit a thousand times the mark, a quote whose
//! bid is above its ask, a strategy still adding risk on the last step or
//! once its drawdown is used up. Those are bugs in the strategy, and the
//! planner would send most of them.
//!
//! - [`check_sheet`] checks one sheet against [`Rules`]: a plain function,
//!   for an ordinary test, a property test or a Kani proof.
//! - [`check_strategy`] steps a strategy through markets drawn from a
//!   [`Domain`] with a fixed seed, and checks every sheet it writes: the same
//!   seed draws the same markets, so a failure can be replayed.
//!
//! ```
//! use mtx_addon_kit::prelude::*;
//! use mtx_addon_kit::verify::{Domain, Rules, check_strategy};
//!
//! #[derive(Clone, Copy)]
//! struct Careful;
//!
//! impl Strategy for Careful {
//!     type Watch = Perp;
//!
//!     // Checked on any perp the domain draws: the task's own.
//!     fn start(&mut self, session: &Session) -> Result<PerpId, Unresolved> {
//!         Ok(session.task_perp()?.id)
//!     }
//!
//!     fn step(&mut self, now: &Now, perp: &Perp, intents: &mut Intents) {
//!         if now.is_last() || now.drawdown_room().is_zero() {
//!             intents.on(perp).target(Position::FLAT);
//!         } else {
//!             intents.on(perp).target(perp.cap.half());
//!         }
//!     }
//! }
//!
//! let rules = Rules { flat_out_of_drawdown: true, no_new_risk_on_last_step: true, ..Rules::default() };
//! let report = check_strategy(|| Careful, &Domain::default(), &rules, 7, 200).unwrap();
//! assert_eq!(report.sheets_checked, 200 * u32::from(Domain::default().steps));
//! ```

use crate::{AmountUnit, Execution, Intent, LineOptions, Market, Orders, Position, Side};

/// The markets a strategy claims to handle. Every field is a bound.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Domain {
    /// The range the mark is drawn from, in USD.
    pub mark_usd_min: f64,
    pub mark_usd_max: f64,
    /// The range the mandate's cap is drawn from, in base units. The
    /// position is drawn from within the cap.
    pub cap_min: f64,
    pub cap_max: f64,
    /// The widest spread around the mark, in basis points.
    pub spread_bps_max: f64,
    /// The mandate's drawdown limit, in USD. A third of the steps are drawn
    /// past it, so a strategy is checked out of room too.
    pub max_drawdown_usd: f64,
    /// Steps in a session; the last one is [`Market::last`].
    pub steps: u16,
}

impl Default for Domain {
    fn default() -> Self {
        Domain {
            mark_usd_min: 1.0,
            mark_usd_max: 1_000.0,
            cap_min: 1.0,
            cap_max: 100.0,
            spread_bps_max: 50.0,
            max_drawdown_usd: 100.0,
            steps: 4,
        }
    }
}

/// The rules a sheet keeps. A sheet is always checked well-formed:
/// [`Violation::NotFinite`] to [`Violation::ShareOutOfRange`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rules {
    /// The most lines on one sheet.
    pub lines_max: u16,
    /// How far from the mark a buy's or a sell's price may be, in basis
    /// points: buys at no more than `mark·(1 + b)`, sells at no less than
    /// `mark·(1 − b)`, and a target's slippage no more than `b`.
    pub limit_band_bps: Option<f64>,
    /// With no drawdown room left, every line only shrinks the position.
    pub flat_out_of_drawdown: bool,
    /// On the last step, every line only shrinks the position.
    pub no_new_risk_on_last_step: bool,
    /// No target past the cap: the planner would cut it, so a strategy that
    /// writes one has its sizing wrong.
    pub targets_within_cap: bool,
}

impl Default for Rules {
    fn default() -> Self {
        Rules {
            lines_max: LINES_MAX_DEFAULT,
            limit_band_bps: None,
            flat_out_of_drawdown: false,
            no_new_risk_on_last_step: false,
            targets_within_cap: false,
        }
    }
}

/// The default most lines on a sheet: a target sends at most
/// [`MAX_TARGET_ORDERS`](crate::MAX_TARGET_ORDERS) orders, and a sheet
/// longer than that is almost certainly a loop gone wrong.
pub const LINES_MAX_DEFAULT: u16 = 64;

/// The most cases [`check_strategy`] runs: about a second of a simple
/// strategy's steps, and plenty to find what a seed finds at all.
pub const CASES_MAX: u32 = 100_000;

/// What a sheet broke, and on which line, from 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Violation {
    /// An amount or a price is NaN or infinite.
    NotFinite { line: u16 },
    /// An amount is below zero.
    NegativeAmount { line: u16 },
    /// A price, or a target's pacing, is zero or below.
    NonPositivePrice { line: u16 },
    /// A quote's or a response's bid is at or above its ask.
    CrossedQuote { line: u16 },
    /// A price range's lower bound is at or above its upper one.
    InvalidRange { line: u16 },
    /// A share or a participation is outside its range.
    ShareOutOfRange { line: u16 },
    /// More lines than [`Rules::lines_max`].
    TooManyLines { lines: u16 },
    /// A price outside [`Rules::limit_band_bps`].
    LimitOutsideBand { line: u16 },
    /// A line that may grow the position with no drawdown room left.
    GrowsOutOfDrawdown { line: u16 },
    /// A line that may grow the position on the last step.
    NewRiskOnLastStep { line: u16 },
    /// A target past the cap.
    TargetPastCap { line: u16 },
}

/// Check one sheet, written for `market`, against `rules`: the first
/// violation, in line order.
pub fn check_sheet(market: &Market, orders: &Orders, rules: &Rules) -> Result<(), Violation> {
    let lines = orders.lines().count();
    if lines > usize::from(rules.lines_max) {
        return Err(Violation::TooManyLines {
            lines: u16::try_from(lines).unwrap_or(u16::MAX),
        });
    }
    let out_of_drawdown = rules.flat_out_of_drawdown && market.drawdown_room() <= 0.0;
    let last = rules.no_new_risk_on_last_step && market.last;
    // What the sheet's lines on the reducing side may still trade before
    // they would flip the position.
    let mut reducing_left = market.position.size.abs();
    for (index, (intent, options)) in orders.lines().enumerate() {
        // At most `lines_max`, a u16, by the check above.
        let line = u16::try_from(index).expect("a line's index fits the sheet's bound");
        check_form(line, intent, options)?;
        if let Some(band_bps) = rules.limit_band_bps {
            check_band(line, intent, market.mark, band_bps)?;
        }
        if rules.targets_within_cap
            && let Intent::Target { position, .. } = intent
            && position.abs() > market.cap
        {
            return Err(Violation::TargetPastCap { line });
        }
        let grows = may_grow(intent, options, market.position.size, &mut reducing_left);
        if grows && out_of_drawdown {
            return Err(Violation::GrowsOutOfDrawdown { line });
        }
        if grows && last {
            return Err(Violation::NewRiskOnLastStep { line });
        }
    }
    Ok(())
}

/// What [`check_strategy`] checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    pub sheets_checked: u32,
    /// Steps the driver refused (a market with no exact units): the session skips
    /// their orders, so there is no sheet to check.
    pub step_errors: u32,
}

/// Why [`check_strategy`] stopped.
#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    /// The driver refused to start the session: why.
    Start(String),
    /// The domain can't be drawn from.
    Domain(DomainError),
    /// More cases than [`CASES_MAX`].
    TooManyCases,
    /// A sheet broke a rule: the case and step it was written at, and the
    /// market it was written for.
    Orders {
        case: u32,
        step: u16,
        market: Box<Market>,
        violation: Violation,
    },
}

/// Which bound of a [`Domain`] is wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DomainError {
    /// Not finite, at or below zero, or its minimum past its maximum.
    Mark,
    /// Not finite, below zero, or its minimum past its maximum.
    Cap,
    /// Not finite or below zero.
    Spread,
    /// Not finite or at or below zero.
    Drawdown,
    /// No steps.
    Steps,
}

/// Step a fresh strategy from `make` through `cases` sessions of markets
/// drawn from `domain` with `seed`, and check every sheet against `rules`.
/// The same seed draws the same markets. A panic in the strategy is not
/// caught: the test that calls this fails with it.
pub fn check_strategy<S: crate::Strategy>(
    mut make: impl FnMut() -> S,
    domain: &Domain,
    rules: &Rules,
    seed: u64,
    cases: u32,
) -> Result<Report, Failure> {
    domain.validate().map_err(Failure::Domain)?;
    if cases > CASES_MAX {
        return Err(Failure::TooManyCases);
    }
    let mut random = SplitMix64(seed);
    let mut report = Report {
        sheets_checked: 0,
        step_errors: 0,
    };
    for case in 0..cases {
        let mut strategy = crate::Driver::<S>::new(make());
        let cap = random.between(domain.cap_min, domain.cap_max);
        strategy
            .start(&session(domain, cap))
            .map_err(|why| Failure::Start(why.to_string()))?;
        for step in 0..domain.steps {
            let market = draw_market(&mut random, domain, cap, step);
            let mut orders = Orders::new();
            if strategy.step(&market, &mut orders).is_err() {
                report.step_errors += 1;
                continue;
            }
            report.sheets_checked += 1;
            if let Err(violation) = check_sheet(&market, &orders, rules) {
                return Err(Failure::Orders {
                    case,
                    step,
                    market: Box::new(market),
                    violation,
                });
            }
        }
    }
    assert_eq!(
        u64::from(report.sheets_checked) + u64::from(report.step_errors),
        u64::from(cases) * u64::from(domain.steps),
        "every step is checked or counted as an error"
    );
    Ok(report)
}

/// The session a drawn case starts: the domain's steps and limits on one
/// perp, with no venue metadata (the driver uses the pools' units).
fn session(domain: &Domain, cap: f64) -> crate::Session {
    crate::Session {
        steps: u64::from(domain.steps),
        slots_per_step: 1,
        start_slot: 0,
        end_slot: u64::from(domain.steps),
        symbol: String::new(),
        start_mark: domain.mark_usd_min,
        start_oracle: domain.mark_usd_min,
        cap,
        max_drawdown: domain.max_drawdown_usd,
        mandate: crate::Mandate::perp("phoenix", "VERIFY", cap, domain.max_drawdown_usd),
        venue: String::new(),
        authority: String::new(),
        vars: Vec::new(),
        seed: 0,
        venues: Vec::new(),
        reports: crate::Reports::default(),
        applies_tx_options: false,
    }
}

impl Domain {
    fn validate(&self) -> Result<(), DomainError> {
        let range = |min: f64, max: f64| min.is_finite() && max.is_finite() && min <= max;
        if !(range(self.mark_usd_min, self.mark_usd_max) && self.mark_usd_min > 0.0) {
            return Err(DomainError::Mark);
        }
        if !(range(self.cap_min, self.cap_max) && self.cap_min >= 0.0) {
            return Err(DomainError::Cap);
        }
        if !(self.spread_bps_max.is_finite() && self.spread_bps_max >= 0.0) {
            return Err(DomainError::Spread);
        }
        if !(self.max_drawdown_usd.is_finite() && self.max_drawdown_usd > 0.0) {
            return Err(DomainError::Drawdown);
        }
        if self.steps == 0 {
            return Err(DomainError::Steps);
        }
        Ok(())
    }
}

/// How far past the drawdown limit a step's drawdown is drawn: half again,
/// so a third of the steps have no room left.
const DRAWDOWN_DRAWN_PAST_LIMIT: f64 = 1.5;

/// The grid drawn positions sit on: a millionth of a base unit.
const POSITION_GRID_PER_UNIT: f64 = 1e6;

fn draw_market(random: &mut SplitMix64, domain: &Domain, cap: f64, step: u16) -> Market {
    let mark = random.between(domain.mark_usd_min, domain.mark_usd_max);
    let half_spread = mark * random.between(0.0, domain.spread_bps_max) / 20_000.0;
    let drawdown = random.between(0.0, domain.max_drawdown_usd * DRAWDOWN_DRAWN_PAST_LIMIT);
    let steps_left = u64::from(domain.steps - step - 1);
    let market = Market {
        k: u64::from(step),
        last: steps_left == 0,
        steps_left,
        mark,
        oracle: mark,
        index: mark,
        best_bid: Some(mark - half_spread),
        best_ask: Some(mark + half_spread),
        position: Position {
            // Venues hold whole lots: a millionth of a unit is whole in
            // every venue's lots, the pools' billionths included.
            size: (random.between(-cap, cap) * POSITION_GRID_PER_UNIT).trunc()
                / POSITION_GRID_PER_UNIT,
            entry_usd: mark,
        },
        cap,
        max_drawdown: domain.max_drawdown_usd,
        pnl: -drawdown,
        peak_pnl: 0.0,
        drawdown,
        ..Market::default()
    };
    assert!(
        market.position.size.abs() <= cap,
        "the position is drawn within the cap"
    );
    assert!(
        market.best_bid <= market.best_ask,
        "the book is drawn uncrossed"
    );
    market
}

/// A small, fast, seeded generator (Steele, Lea and Flood, 2014): the
/// checks need reproducible draws, not cryptographic ones, and no
/// dependency for them.
struct SplitMix64(u64);

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform in `[min, max]`.
    fn between(&mut self, min: f64, max: f64) -> f64 {
        // The top 53 bits: exactly the doubles in [0, 1) a step of 2^-53 apart.
        let unit = (self.next() >> 11) as f64 / (1u64 << 53) as f64;
        let value = min + (max - min) * unit;
        value.clamp(min, max)
    }
}

/// The line's numbers are numbers, its amounts at least zero, its prices
/// above zero, its quotes and ranges uncrossed and its shares in range.
fn check_form(line: u16, intent: &Intent, options: &LineOptions) -> Result<(), Violation> {
    if let Some(share) = options.participation
        && !(share > 0.0 && share <= 1.0)
    {
        return Err(Violation::ShareOutOfRange { line });
    }
    match intent {
        &Intent::Target {
            position,
            execution,
        } => check_target(line, position, execution),
        &Intent::Market { size, limit, .. } => {
            amount(line, size)?;
            // A sell's limit of zero takes any price.
            amount(line, limit)
        }
        &Intent::Limit { price: p, size, .. } => {
            amount(line, size)?;
            price(line, p)
        }
        &Intent::Quote { bid, ask, size } => {
            amount(line, size)?;
            uncrossed(line, Some(bid), Some(ask))
        }
        Intent::Respond { bid, ask, size, .. } => {
            amount_if(line, *size)?;
            uncrossed(line, *bid, *ask)
        }
        &Intent::Swap {
            amount: a, limit, ..
        } => {
            amount(line, a)?;
            amount(line, limit)
        }
        Intent::AddLiquidity {
            base, quote, range, ..
        } => {
            amount(line, *base)?;
            amount(line, *quote)?;
            match range {
                Some(range) => check_range(line, range.lower, range.upper),
                None => Ok(()),
            }
        }
        _ => check_other_form(line, intent),
    }
}

/// [`check_form`] for the lines that move no position.
fn check_other_form(line: u16, intent: &Intent) -> Result<(), Violation> {
    match intent {
        Intent::RemoveLiquidity {
            share,
            min_base,
            min_quote,
            ..
        } => {
            if !share.is_finite() {
                return Err(Violation::NotFinite { line });
            }
            if !(0.0..=1.0).contains(share) {
                return Err(Violation::ShareOutOfRange { line });
            }
            amount_if(line, *min_base)?;
            amount_if(line, *min_quote)
        }
        &Intent::Deposit { amount: a }
        | &Intent::Withdraw { amount: a }
        | &Intent::Borrow { amount: a }
        | &Intent::Repay { amount: a } => amount_if(line, a),
        &Intent::Liquidate {
            repay,
            min_received,
            ..
        } => {
            amount(line, repay)?;
            amount_if(line, min_received)
        }
        &Intent::Flash { amount: a } => amount(line, a),
        Intent::CancelAll | Intent::Cancel { .. } | Intent::Cycle { .. } | Intent::PushPrice => {
            Ok(())
        }
        Intent::Target { .. }
        | Intent::Market { .. }
        | Intent::Limit { .. }
        | Intent::Quote { .. }
        | Intent::Respond { .. }
        | Intent::Swap { .. }
        | Intent::AddLiquidity { .. } => unreachable!("check_form checks the lines that trade"),
    }
}

fn check_target(line: u16, position: f64, execution: Execution) -> Result<(), Violation> {
    let paced = [execution.slice, execution.min_trade, execution.slippage_bps];
    if !position.is_finite() || paced.iter().any(|n| !n.is_finite()) {
        return Err(Violation::NotFinite { line });
    }
    // An unbounded step is the default: trade the whole way at once.
    if execution.max_per_step.is_nan() {
        return Err(Violation::NotFinite { line });
    }
    if execution.slippage_bps < 0.0 {
        return Err(Violation::NegativeAmount { line });
    }
    let pacing = [execution.slice, execution.min_trade, execution.max_per_step];
    if pacing.iter().any(|n| *n <= 0.0) {
        return Err(Violation::NonPositivePrice { line });
    }
    Ok(())
}

fn amount(line: u16, value: f64) -> Result<(), Violation> {
    if !value.is_finite() {
        return Err(Violation::NotFinite { line });
    }
    if value < 0.0 {
        return Err(Violation::NegativeAmount { line });
    }
    Ok(())
}

fn amount_if(line: u16, value: Option<f64>) -> Result<(), Violation> {
    value.map_or(Ok(()), |value| amount(line, value))
}

fn price(line: u16, value: f64) -> Result<(), Violation> {
    if !value.is_finite() {
        return Err(Violation::NotFinite { line });
    }
    if value <= 0.0 {
        return Err(Violation::NonPositivePrice { line });
    }
    Ok(())
}

fn uncrossed(line: u16, bid: Option<f64>, ask: Option<f64>) -> Result<(), Violation> {
    if let Some(bid) = bid {
        price(line, bid)?;
    }
    if let Some(ask) = ask {
        price(line, ask)?;
    }
    match (bid, ask) {
        (Some(bid), Some(ask)) if bid >= ask => Err(Violation::CrossedQuote { line }),
        _ => Ok(()),
    }
}

fn check_range(line: u16, lower: f64, upper: f64) -> Result<(), Violation> {
    price(line, lower)?;
    price(line, upper)?;
    if lower >= upper {
        return Err(Violation::InvalidRange { line });
    }
    Ok(())
}

/// Every price the line names lies within `band_bps` of the mark on its
/// side. A market with no positive mark has no band to hold a price to.
fn check_band(line: u16, intent: &Intent, mark: f64, band_bps: f64) -> Result<(), Violation> {
    if !(mark > 0.0 && mark.is_finite()) {
        return Ok(());
    }
    let band = band_bps / 10_000.0;
    let within = |side: Side, price: f64| match side {
        Side::Bid => price <= mark * (1.0 + band),
        Side::Ask => price >= mark * (1.0 - band),
    };
    let held = match *intent {
        Intent::Target { execution, .. } => execution.slippage_bps <= band_bps,
        Intent::Market { side, limit, .. } => within(side, limit),
        Intent::Limit { side, price, .. } => within(side, price),
        Intent::Swap { side, limit, .. } => within(side, limit),
        Intent::Quote { bid, ask, .. } => within(Side::Bid, bid) && within(Side::Ask, ask),
        // Listed rather than `_`, so an intent added later that names a
        // price must decide here whether the band holds it.
        // TODO(owner): `Respond` carries an optional bid and ask, and
        // `AddLiquidity` a price range; the band doesn't check them today.
        Intent::CancelAll
        | Intent::Cancel { .. }
        | Intent::Respond { .. }
        | Intent::Cycle { .. }
        | Intent::AddLiquidity { .. }
        | Intent::RemoveLiquidity { .. }
        | Intent::Deposit { .. }
        | Intent::Withdraw { .. }
        | Intent::Borrow { .. }
        | Intent::Repay { .. }
        | Intent::Liquidate { .. }
        | Intent::Flash { .. }
        | Intent::PushPrice => true,
    };
    if held {
        Ok(())
    } else {
        Err(Violation::LimitOutsideBand { line })
    }
}

/// Whether the line may grow the position, or open risk elsewhere.
/// `reducing_left` is what the sheet's lines on the reducing side may still
/// trade before they flip the position: a line within it doesn't grow the
/// position even if every one of them fills.
fn may_grow(
    intent: &Intent,
    options: &LineOptions,
    position: f64,
    reducing_left: &mut f64,
) -> bool {
    let (side, size) = match *intent {
        // Toward zero, and not past it.
        Intent::Target {
            position: target, ..
        } => {
            return !(target * position >= 0.0 && target.abs() <= position.abs());
        }
        Intent::Market { side, size, .. } | Intent::Limit { side, size, .. } => (side, size),
        Intent::Swap {
            side,
            amount,
            unit,
            limit,
        } => match unit {
            AmountUnit::Base => (side, amount),
            AmountUnit::Quote if limit > 0.0 => (side, amount / limit),
            // No price to count it in base units at.
            AmountUnit::Quote => return true,
        },
        // Two sides: one of them grows, unless the planner cuts it.
        Intent::Quote { .. } => return !options.reduce_only,
        Intent::CancelAll
        | Intent::Cancel { .. }
        | Intent::Withdraw { .. }
        | Intent::Repay { .. }
        | Intent::RemoveLiquidity { .. }
        | Intent::PushPrice => return false,
        Intent::Respond { .. }
        | Intent::Cycle { .. }
        | Intent::AddLiquidity { .. }
        | Intent::Deposit { .. }
        | Intent::Borrow { .. }
        | Intent::Liquidate { .. }
        | Intent::Flash { .. } => return true,
    };
    // The planner cuts a reduce-only line to what can't grow the position.
    if options.reduce_only {
        return false;
    }
    let reducing = match side {
        Side::Bid => position < 0.0,
        Side::Ask => position > 0.0,
    };
    if reducing && size <= *reducing_left {
        *reducing_left -= size;
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::PriceRange;

    fn market() -> Market {
        Market {
            mark: 100.0,
            cap: 10.0,
            max_drawdown: 50.0,
            position: Position {
                size: 4.0,
                entry_usd: 100.0,
            },
            ..Market::default()
        }
    }

    fn one(intent: Intent) -> Orders {
        let mut orders = Orders::new();
        orders.push(intent, LineOptions::default());
        orders
    }

    fn strict() -> Rules {
        Rules {
            lines_max: 4,
            limit_band_bps: Some(100.0),
            flat_out_of_drawdown: true,
            no_new_risk_on_last_step: true,
            targets_within_cap: true,
        }
    }

    #[test]
    fn a_sensible_sheet_passes_every_rule() {
        let mut orders = Orders::new();
        orders
            .bid(99.5, 1.0)
            .post_only()
            .ask(100.5, 1.0)
            .post_only();
        // The default execution's 200 bps of slippage is past the band.
        let execution = Execution {
            slippage_bps: 50.0,
            ..Execution::default()
        };
        orders.target_position_with(5.0, execution);
        assert_eq!(check_sheet(&market(), &orders, &strict()), Ok(()));
    }

    #[test]
    fn each_malformed_line_is_named() {
        let line = 0;
        let cases = [
            (
                Intent::Limit {
                    side: Side::Bid,
                    price: f64::NAN,
                    size: 1.0,
                },
                Violation::NotFinite { line },
            ),
            (
                Intent::Market {
                    side: Side::Bid,
                    size: f64::INFINITY,
                    limit: 101.0,
                },
                Violation::NotFinite { line },
            ),
            (
                Intent::Limit {
                    side: Side::Bid,
                    price: 99.0,
                    size: -1.0,
                },
                Violation::NegativeAmount { line },
            ),
            (
                Intent::Limit {
                    side: Side::Ask,
                    price: 0.0,
                    size: 1.0,
                },
                Violation::NonPositivePrice { line },
            ),
            (
                Intent::Quote {
                    bid: 101.0,
                    ask: 100.0,
                    size: 1.0,
                },
                Violation::CrossedQuote { line },
            ),
            (
                Intent::Respond {
                    id: "r".into(),
                    bid: Some(100.0),
                    ask: Some(100.0),
                    size: None,
                },
                Violation::CrossedQuote { line },
            ),
            (
                Intent::AddLiquidity {
                    base: 1.0,
                    quote: 1.0,
                    range: Some(PriceRange {
                        lower: 110.0,
                        upper: 90.0,
                    }),
                    position: None,
                    shape: None,
                },
                Violation::InvalidRange { line },
            ),
            (
                Intent::RemoveLiquidity {
                    position: None,
                    share: 1.5,
                    min_base: None,
                    min_quote: None,
                },
                Violation::ShareOutOfRange { line },
            ),
            (
                Intent::Withdraw { amount: Some(-1.0) },
                Violation::NegativeAmount { line },
            ),
            (
                Intent::Target {
                    position: 1.0,
                    execution: Execution {
                        min_trade: 0.0,
                        ..Execution::default()
                    },
                },
                Violation::NonPositivePrice { line },
            ),
        ];
        for (intent, violation) in cases {
            let sheet = one(intent.clone());
            assert_eq!(
                check_sheet(&market(), &sheet, &Rules::default()),
                Err(violation),
                "{intent:?}"
            );
        }
    }

    #[test]
    fn a_participation_out_of_range_is_named() {
        let mut orders = Orders::new();
        orders.target_position(1.0).participation(0.0);
        assert_eq!(
            check_sheet(&market(), &orders, &Rules::default()),
            Err(Violation::ShareOutOfRange { line: 0 })
        );
    }

    #[test]
    fn a_sheet_past_its_line_bound_is_refused() {
        let mut orders = Orders::new();
        for _ in 0..5 {
            orders.cancel_all();
        }
        assert_eq!(
            check_sheet(&market(), &orders, &strict()),
            Err(Violation::TooManyLines { lines: 5 })
        );
    }

    #[test]
    fn a_price_far_from_the_mark_is_outside_the_band() {
        let rules = strict();
        let cases = [
            (
                Intent::Market {
                    side: Side::Bid,
                    size: 1.0,
                    limit: 102.0,
                },
                true,
            ),
            (
                Intent::Limit {
                    side: Side::Ask,
                    price: 98.0,
                    size: 1.0,
                },
                true,
            ),
            // A far ask sells above the band: patient, not a fat finger.
            (
                Intent::Quote {
                    bid: 99.5,
                    ask: 150.0,
                    size: 1.0,
                },
                false,
            ),
            (
                Intent::Target {
                    position: 1.0,
                    execution: Execution {
                        slippage_bps: 200.0,
                        ..Execution::default()
                    },
                },
                true,
            ),
        ];
        for (intent, outside) in cases {
            let result = check_sheet(&market(), &one(intent.clone()), &rules);
            assert_eq!(
                result == Err(Violation::LimitOutsideBand { line: 0 }),
                outside,
                "{intent:?}"
            );
        }
    }

    #[test]
    fn out_of_drawdown_only_reducing_lines_pass() {
        let mut market = market();
        market.drawdown = market.max_drawdown;
        let rules = Rules {
            flat_out_of_drawdown: true,
            ..Rules::default()
        };
        let mut reducing = Orders::new();
        reducing
            .sell(3.0, 99.0)
            .sell(1.0, 99.0)
            .target_position(0.0)
            .cancel_all();
        assert_eq!(check_sheet(&market, &reducing, &rules), Ok(()));
        // Past flat: the second sell would flip the long.
        let mut flipping = Orders::new();
        flipping.sell(3.0, 99.0).sell(2.0, 99.0);
        assert_eq!(
            check_sheet(&market, &flipping, &rules),
            Err(Violation::GrowsOutOfDrawdown { line: 1 })
        );
        let mut growing = Orders::new();
        growing.target_position(-1.0);
        assert_eq!(
            check_sheet(&market, &growing, &rules),
            Err(Violation::GrowsOutOfDrawdown { line: 0 })
        );
        // The planner cuts a reduce-only line to what shrinks the position.
        let mut cut = Orders::new();
        cut.buy(10.0, 101.0).reduce_only();
        assert_eq!(check_sheet(&market, &cut, &rules), Ok(()));
    }

    #[test]
    fn the_last_step_takes_no_new_risk() {
        let market = Market {
            last: true,
            ..market()
        };
        let rules = Rules {
            no_new_risk_on_last_step: true,
            ..Rules::default()
        };
        let mut quote = Orders::new();
        quote.quote(99.0, 101.0, 1.0);
        assert_eq!(
            check_sheet(&market, &quote, &rules),
            Err(Violation::NewRiskOnLastStep { line: 0 })
        );
        let mut borrow = Orders::new();
        borrow.cancel_all().borrow(1.0);
        assert_eq!(
            check_sheet(&market, &borrow, &rules),
            Err(Violation::NewRiskOnLastStep { line: 1 })
        );
        let earlier = Market {
            last: false,
            ..market
        };
        assert_eq!(check_sheet(&earlier, &quote, &rules), Ok(()));
    }

    #[test]
    fn a_target_past_the_cap_is_named() {
        let rules = Rules {
            targets_within_cap: true,
            ..Rules::default()
        };
        let mut orders = Orders::new();
        orders.target_position(-11.0);
        assert_eq!(
            check_sheet(&market(), &orders, &rules),
            Err(Violation::TargetPastCap { line: 0 })
        );
    }

    /// Buys its whole cap on every step, the last one included.
    #[derive(Clone, Copy)]
    struct Reckless;
    impl crate::Strategy for Reckless {
        type Watch = crate::decide::Perp;

        fn start(
            &mut self,
            session: &crate::decide::Session,
        ) -> Result<crate::decide::PerpId, crate::decide::Unresolved> {
            Ok(session.task_perp()?.id)
        }

        fn step(
            &mut self,
            _: &crate::decide::Now,
            perp: &crate::decide::Perp,
            intents: &mut crate::decide::Intents,
        ) {
            // At the cap already: the line is refused, and logged.
            intents.on(perp).target(perp.cap);
        }
    }

    fn reckless() -> Reckless {
        Reckless
    }

    /// Does nothing: a strategy whose every step converts and decides.
    #[derive(Clone, Copy)]
    struct Idle;
    impl crate::Strategy for Idle {
        type Watch = ();

        fn start(&mut self, _: &crate::decide::Session) -> Result<(), crate::decide::Unresolved> {
            Ok(())
        }

        fn step(&mut self, _: &crate::decide::Now, _: &(), _: &mut crate::decide::Intents) {}
    }

    #[test]
    fn the_runner_finds_risk_on_the_last_step_and_replays_it() {
        let rules = Rules {
            no_new_risk_on_last_step: true,
            ..Rules::default()
        };
        let domain = Domain::default();
        let first = check_strategy(reckless, &domain, &rules, 11, 50);
        let Err(Failure::Orders {
            case,
            step,
            market,
            violation,
        }) = first.clone()
        else {
            panic!("a reckless strategy is caught: {first:?}");
        };
        assert!(market.last);
        assert_eq!(step, domain.steps - 1);
        assert_eq!(violation, Violation::NewRiskOnLastStep { line: 0 });
        // Its first session already ends long of a drawn position.
        assert_eq!(case, 0);
        let again = check_strategy(reckless, &domain, &rules, 11, 50);
        assert_eq!(again, first, "the same seed replays");
    }

    #[test]
    fn the_runner_checks_every_step_it_draws() {
        // Every drawn market converts to exact units, so no step is skipped.
        let domain = Domain::default();
        let report = check_strategy(|| Idle, &domain, &Rules::default(), 1, 10).unwrap();
        assert_eq!(
            report,
            Report {
                sheets_checked: 10 * u32::from(domain.steps),
                step_errors: 0
            }
        );
    }

    #[test]
    fn the_runner_refuses_bad_bounds() {
        let base = Domain::default();
        let bad = [
            (
                Domain {
                    mark_usd_min: 0.0,
                    ..base
                },
                DomainError::Mark,
            ),
            (
                Domain {
                    cap_min: 200.0,
                    ..base
                },
                DomainError::Cap,
            ),
            (
                Domain {
                    spread_bps_max: f64::NAN,
                    ..base
                },
                DomainError::Spread,
            ),
            (
                Domain {
                    max_drawdown_usd: 0.0,
                    ..base
                },
                DomainError::Drawdown,
            ),
            (Domain { steps: 0, ..base }, DomainError::Steps),
        ];
        for (domain, error) in bad {
            let result = check_strategy(|| Idle, &domain, &Rules::default(), 1, 1);
            assert_eq!(result, Err(Failure::Domain(error)));
        }
        let many = check_strategy(|| Idle, &base, &Rules::default(), 1, CASES_MAX + 1);
        assert_eq!(many, Err(Failure::TooManyCases));
    }

    proptest! {
        /// Whatever it asks, a sheet of reduce-only orders and a target
        /// toward flat never grows the position out of drawdown.
        #[test]
        fn reduce_only_sheets_pass_out_of_drawdown(
            position in -10.0f64..10.0,
            sizes in prop::collection::vec((any::<bool>(), 0.0f64..100.0), 0..8),
            toward in 0.0f64..=1.0,
        ) {
            let market = Market {
                position: Position { size: position, entry_usd: 100.0 },
                drawdown: 50.0,
                ..market()
            };
            let mut orders = Orders::new();
            for (buy, size) in sizes {
                if buy {
                    orders.buy(size, 101.0).reduce_only();
                } else {
                    orders.sell(size, 99.0).reduce_only();
                }
            }
            orders.target_position(position * toward);
            let rules = Rules { flat_out_of_drawdown: true, ..Rules::default() };
            prop_assert_eq!(check_sheet(&market, &orders, &rules), Ok(()));
        }

        /// A post-only quote around the mark inside the band is always
        /// well-formed and inside it.
        #[test]
        fn quotes_inside_the_band_pass(half_spread_bps in 1.0f64..100.0, size in 0.0f64..1e6) {
            let bid = 100.0 * (1.0 - half_spread_bps / 10_000.0);
            let ask = 100.0 * (1.0 + half_spread_bps / 10_000.0);
            let mut orders = Orders::new();
            orders.quote(bid, ask, size).post_only();
            let rules = Rules { limit_band_bps: Some(100.0), ..Rules::default() };
            prop_assert_eq!(check_sheet(&market(), &orders, &rules), Ok(()));
        }
    }
}
