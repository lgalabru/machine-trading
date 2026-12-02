//! Market scenarios: the price path a trading session replays.
//!
//! A scenario is a list of waypoints, each a mark price relative to the mark
//! at the start of the session. It is independent of any one snapshot: the
//! same file replays on any snapshot of the same market. Waypoints compile to
//! Surfpool overrides that walk Phoenix's oracle and book to each level in
//! steps Phoenix accepts.

use std::{collections::BTreeMap, path::Path};

use mtx_core::mandate::{Mandate, MarketKind, MarketRef};
use serde::{Deserialize, Serialize};
use solana_pubkey::Pubkey;

use crate::{
    Error, Result,
    chain::Override,
    error::io_error,
    making::{Making, level_at},
    offhours::OffHours,
    phoenix::{SLOTS_BETWEEN_STEPS, market_move, oracle_move},
    spot::Spot,
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    pub name: String,
    pub description: String,
    pub symbol: String,
    /// Session length, counted from when the bot starts. The account is
    /// marked to market at this slot.
    pub duration_slots: u64,
    /// What the bot may trade and the limits it must stay within: the
    /// scenario's market, with a position cap and a drawdown limit (see
    /// `specs/mandate.md`). Without a cap, PnL in dollars rewards size as
    /// much as skill: a bot betting several times the reference's size beats
    /// it on any profitable family. The reference trades up to the cap, so
    /// the reward compares strategies at equal size. The drawdown limit is a
    /// prop desk's loss limit: PnL alone pays a bot that goes deep underwater
    /// and gets lucky; the limit makes surviving the path part of the score.
    pub mandate: Mandate,
    pub path: Vec<Waypoint>,
    /// For a market-making scenario: the competing makers and the taker
    /// flow the grader sends. Without it, nobody trades but the bot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub making: Option<Making>,
    /// For a scenario where the underlying's own market is closed: the
    /// closed period before it reopens, Phoenix's index through it, and the
    /// taker flow the grader sends (see [`crate::offhours`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offhours: Option<OffHours>,
    /// Phoenix's funding parameters for the session's market, set when the
    /// session starts. Without it, the snapshot's own apply (hourly).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub funding: Option<Funding>,
    /// Outside market making: taker orders the grader sends from its own
    /// accounts, priced off the book, as anyone trading the market would.
    /// They keep Phoenix's book price, and with it a book-priced mark, fresh.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tape: Vec<crate::making::TakerOrder>,
    /// For a spot session: the spot markets the bot trades and what its
    /// wallet starts with (see [`crate::spot`]). The mandate's universe is
    /// those markets and `symbol` their pair, such as `SOL-USDC`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spot: Option<Spot>,
    /// Execution faults on the bot's sends and reads, planned from the
    /// faults' own seed (see [`crate::faults`]). Without them the guard
    /// forwards at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub faults: Option<crate::faults::Faults>,
    /// The market's other participants, from the actor library (see
    /// [`crate::actors::library`]). Without it, only the takers and maker
    /// the scenario lists elsewhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actors: Option<crate::actors::Library>,
    /// What the takers' limits are priced off (see
    /// [`Pricing`](crate::actors::Pricing)). Without it, the scenario's
    /// kind picks: the level for making and off hours, the book for a tape.
    /// `fair` needs [`Scenario::fair_path`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takers_pricing: Option<crate::actors::Pricing>,
    /// For a spot session: what each step message carries beyond the clock
    /// (see [`crate::spot::TurnData`]). Without it, none of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_data: Option<crate::spot::TurnData>,
    /// A quantity the bot has to trade by the end, and what a broker would
    /// charge to do it for the bot (see [`crate::orders::ExecutionOrder`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<crate::orders::ExecutionOrder>,
    /// For a perp session: the position the bot starts holding in each
    /// market, in signed base units, by symbol (see [`crate::perp`]).
    /// Empty, it starts flat.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub start_positions: BTreeMap<String, f64>,
    /// For a perp session: the markets, by symbol, whose residual position a
    /// broker takes at the close (see [`crate::orders::CloseOut`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub close_out: BTreeMap<String, crate::orders::CloseOut>,
    /// For a spot session: a charge on the bot's share of a venue's traded
    /// volume (see [`crate::orders::Participation`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub participation: Option<crate::orders::Participation>,
    /// For a spot session where the bot starts with inventory and trades
    /// both ways: score the PnL net of the starting holding's price drift,
    /// with optional priced charges (see [`crate::orders::NetScoring`]).
    /// Not with an `order`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net: Option<crate::orders::NetScoring>,
    /// The prices venues read, written by the grader over the session, and
    /// how they fail (see [`crate::oracles`]). Without it, none are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oracles: Option<crate::oracles::Oracles>,
    /// A lending session's reserves, wallet, borrowers and liquidators
    /// (see [`crate::lending`]). With it, the session runs on Kamino.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lending: Option<crate::lending::Lending>,
    /// Opt-in, beside `lending`: the cloned pools the session trades
    /// (see [`crate::pools::AmmVenue`]), each a seat of the bot's and in
    /// the session's lookup table. v2 only (`venues.amm`): v1 never gains
    /// fields, so a v1 file can't say it, and [`Scenario::save`] refuses a
    /// scenario that has it.
    #[serde(skip)]
    pub amm: Option<crate::pools::AmmVenue>,
    /// Jumps of the session's clock, for interest over days (see
    /// [`crate::lending::Warp`]). Lending sessions only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warps: Vec<crate::lending::Warp>,
    /// PnL the reference bot makes on this scenario; a score of 1 matches it.
    /// Written by `mtx calibrate`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_pnl_usd: Option<f64>,
    /// PnL the task's informed bot makes on this scenario: scoring's 1
    /// (see [`crate::scoring`]). It knows everything the task's data could
    /// tell (the informed takers, the regime, the fair-value model, the
    /// funding process, the costs) but not the session's randomness. Written
    /// by `mtx calibrate --informed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub informed_pnl_usd: Option<f64>,
    /// The deepest the reference's and the informed bot's accounts fell
    /// below their running peaks on this scenario: the anchor of scoring
    /// the near-breach charge. Written by `mtx calibrate` (`--informed`)
    /// with the PnL; a grade that runs the reference measures its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_max_drawdown_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub informed_max_drawdown_usd: Option<f64>,
    /// Opt-in: the scenario's fair value, as waypoints in the same terms as
    /// [`Scenario::path`]. The session records it at every step, and the
    /// grade reports each session's PnL split by
    /// [`mtx_kit::core::MarkoutMeter`]
    /// (markout, luck and a residual). Absent, sessions, grades and rewards
    /// are exactly what they are without it.
    ///
    /// The fair value is what the scenario's author plans, never a forecast
    /// of the walk's future: a bot has no edge in knowing it only by being
    /// told. It is not shown to the bot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fair_path: Option<Vec<Waypoint>>,
    /// Which path the hindsight bound is valued on: the scenario's `path`
    /// (the default), or its `fair_path`, for a scenario whose faults heal
    /// by the end.
    #[serde(default, skip_serializing_if = "BoundOn::is_default")]
    pub bound_on: BoundOn,
    /// Opt-in: the market calibration the path was drawn from, and what was
    /// drawn (see [`crate::market::model`]). The path and fair value above
    /// are what sessions replay; this records where they came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub market_model: Option<crate::market::MarketModelRecord>,
    /// Opt-in: a strategy component may build transactions itself, for
    /// what its sheet can't say, and the grader signs them (`send`, see
    /// [`crate::raw`]). Absent, the session refuses every one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_sends: Option<RawSends>,
    /// For a session on several perp markets of one cross-margin account:
    /// each market's path, funding and flow, in symbol order. `symbol` is
    /// then the primary market, the one `MTX_SYMBOL` names, and the flat
    /// fields above that describe one market (`path`, `fair_path`,
    /// `funding`, `making`, `tape`, `takers_pricing`, `market_model`) are
    /// empty. Empty for a session on one market, which those fields are.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markets: Vec<MarketScenario>,
    /// Opt-in: the joint draw the markets' paths came from (see
    /// [`JointDraw`]). Sessions replay the paths; this records where they
    /// came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joint: Option<JointDraw>,
    /// Opt-in: the transaction layer (see [`crate::txlayer`]). The bot's
    /// sends go into a pool and land as a seeded block builder orders them,
    /// against background demand for block space, with fees and Jito tips
    /// paid from the bot's wallet. Absent, sends land on receipt, as ever.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tx_layer: Option<crate::txlayer::TxLayer>,
    /// Opt-in: a drawdown past the mandate's limit is priced instead of
    /// disqualifying. The grader's risk desk closes the position through the
    /// book, as market orders signed with the bot's key, and the session
    /// ends there (see [`crate::session`]). Absent, the breach disqualifies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_out: Option<StopOut>,
    /// Opt-in: a competing keeper liquidates the bot on Phoenix when its
    /// account crosses maintenance margin, and an account that ends the
    /// session liquidatable is priced instead of disqualifying (see
    /// [`crate::keeper`]). Absent, nothing liquidates during the session and
    /// ending liquidatable disqualifies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub liquidator: Option<crate::keeper::Liquidator>,
    /// Opt-in: price impact. The book stays where trades leave it, part of
    /// that for good and part for a while, and the path is played by a
    /// script that adds it (see [`crate::impact`]). Absent, the book is
    /// where the path puts it whatever anyone trades.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub impact: Option<crate::impact::Impact>,
}

/// The grader's risk desk: which mandate limits it enforces by closing the
/// position instead of disqualifying the session, and how. Opt-in per
/// scenario; the mandate itself is unchanged (`specs/mandate.md`: what
/// follows a breach is the enforcer's policy).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct StopOut {
    /// The limits whose breach the desk closes: `drawdown` only, so far.
    pub on: Vec<StopRule>,
    /// How it closes: `market`, market orders through the book.
    pub close: CloseMode,
    /// The largest single order, in base units: one that crosses much of
    /// the book can exceed a transaction's compute budget. Absent, one
    /// order closes the whole position.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slice_base: Option<f64>,
}

/// A mandate limit the risk desk can enforce by closing.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StopRule {
    /// The account's value fell more than `max_drawdown_usd` below its
    /// running peak, as the session measures it every step.
    Drawdown,
}

/// How the risk desk closes a position.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CloseMode {
    /// Cancel the account's orders, then send market orders against the
    /// position through the book, each at most [`STOP_OUT_LIMIT_BPS`] from
    /// the best price, until it is flat.
    Market,
}

/// How far through the book a stop-out's order may fill, in basis points
/// from the best price when it is sent: inside Phoenix's 5% oracle band.
pub const STOP_OUT_LIMIT_BPS: f64 = 400.0;

impl StopOut {
    /// Whether a breach of `rule` is closed rather than disqualifying.
    pub fn covers(&self, rule: StopRule) -> bool {
        self.on.contains(&rule)
    }

    /// At least one rule, none twice, and a positive slice.
    pub fn validate(&self) -> std::result::Result<(), String> {
        if self.on.is_empty() {
            return Err("stop_out: `on` lists no limit: leave stop_out out to turn it off".into());
        }
        if self
            .on
            .iter()
            .enumerate()
            .any(|(i, r)| self.on[..i].contains(r))
        {
            return Err("stop_out: `on` repeats a limit".into());
        }
        if let Some(slice) = self.slice_base
            && !(slice.is_finite() && slice > 0.0)
        {
            return Err("stop_out: slice_base must be a positive number".into());
        }
        Ok(())
    }
}

/// One market of a session on several perp markets (see
/// [`Scenario::markets`]): what the flat fields of a one-market scenario
/// say about its market.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct MarketScenario {
    pub symbol: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path: Vec<Waypoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fair_path: Option<Vec<Waypoint>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub funding: Option<Funding>,
    /// The market's competing maker and its flow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub making: Option<Making>,
    /// Outside market making: the market's taker tape.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tape: Vec<crate::making::TakerOrder>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takers_pricing: Option<crate::actors::Pricing>,
    /// The calibration the market's path was drawn from on its own; a joint
    /// draw records every market's in [`Scenario::joint`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub market_model: Option<crate::market::MarketModelRecord>,
}

/// Where several markets' paths were drawn from together
/// ([`crate::market::model::draw_joint`]): the correlation used, and each
/// asset's draw. Like a single draw, it never records its seed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct JointDraw {
    /// Where the matrix came from: `design` for one the scenario's author
    /// states, or a correlation file's id.
    pub matrix_source: String,
    /// The correlation file's SHA-256, when the matrix came from one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matrix_sha256: Option<String>,
    /// The assets in the matrix's order, and the matrix.
    pub assets: Vec<String>,
    pub matrix: Vec<Vec<f64>>,
    /// Each asset's draw.
    pub records: BTreeMap<String, crate::market::MarketModelRecord>,
}

/// What a scenario's raw sends may do.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RawSends {
    /// The programs, base58, a raw transaction may run, at the top level or
    /// through another program. The compute budget program is always
    /// allowed: it only sets the transaction's own limits and fee.
    pub programs: Vec<String>,
}

/// The programs a raw send may be allowed to run: those whose effects the
/// grader's audit of a raw send measures (Phoenix's main trader account, the
/// wallet's tokens), and the system, associated token and compute budget
/// programs. A venue's program joins when its venue adds its own audit;
/// until then a position it holds would go unmeasured.
pub const RAW_SEND_PROGRAMS: [(&str, &str); 5] = [
    ("Phoenix", "EtrnLzgbS7nMMy5fbD42kXiUzGg8XQzJ972Xtk1cjWih"),
    ("system", "11111111111111111111111111111111"),
    ("token", "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA"),
    (
        "associated token",
        "ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL",
    ),
    (
        "compute budget",
        "ComputeBudget111111111111111111111111111111",
    ),
];

impl RawSends {
    /// The programs, parsed and in order.
    pub fn programs(&self) -> std::result::Result<Vec<Pubkey>, String> {
        let mut programs = Vec::with_capacity(self.programs.len());
        for program in &self.programs {
            let key = program
                .parse::<Pubkey>()
                .map_err(|_| format!("{program} is not a base58 address"))?;
            if !RAW_SEND_PROGRAMS.iter().any(|(_, p)| p == program) {
                let audited: Vec<&str> = RAW_SEND_PROGRAMS.iter().map(|(name, _)| *name).collect();
                return Err(format!(
                    "{program}: raw sends can't run it yet, since the audit can't measure what it holds; only the {} programs",
                    audited.join(", ")
                ));
            }
            if programs.contains(&key) {
                return Err(format!("{program} is listed twice"));
            }
            programs.push(key);
        }
        if programs.is_empty() {
            return Err("no programs: leave raw_sends out to turn raw sends off".into());
        }
        Ok(programs)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Waypoint {
    /// Slot, relative to the session start, at which the move begins.
    pub slot: u64,
    /// Target mark relative to the session's starting mark, in percent:
    /// `-8.0` is 8% below it, `0.0` is back to where it started.
    pub level_pct: f64,
    /// The order book's premium over the level, in percent of the level:
    /// the oracle (Phoenix's index) goes to the level, and the makers
    /// re-centre their quotes `premium_pct` above it (below, when negative).
    /// Zero moves both to the level, as every waypoint did before premiums.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub premium_pct: f64,
}

/// The path a scenario's hindsight bound is valued on.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BoundOn {
    #[default]
    Path,
    FairPath,
}

impl BoundOn {
    pub(crate) fn is_default(&self) -> bool {
        *self == Self::Path
    }
}

/// Total variation, in percent, of a path of levels from the starting mark.
fn fair_variation_pct(path: &[Waypoint]) -> f64 {
    let mut level = 0.0;
    let mut total = 0.0;
    for waypoint in path {
        total += (waypoint.level_pct - level).abs();
        level = waypoint.level_pct;
    }
    total
}

fn is_zero(value: &f64) -> bool {
    *value == 0.0
}

impl Waypoint {
    /// A waypoint that moves the oracle and the book together.
    pub fn at(slot: u64, level_pct: f64) -> Self {
        Self {
            slot,
            level_pct,
            premium_pct: 0.0,
        }
    }

    /// Where the book's makers centre, relative to the session's starting
    /// mark, in percent.
    pub fn book_pct(&self) -> f64 {
        if self.premium_pct == 0.0 {
            return self.level_pct;
        }
        ((1.0 + self.level_pct / 100.0) * (1.0 + self.premium_pct / 100.0) - 1.0) * 100.0
    }
}

/// Phoenix's funding parameters for one market, as the
/// `phoenix-market-funding` template sets them: funding accrues on the gap
/// between Phoenix's mark and its index, and settles every interval at that
/// gap's average over the interval times `interval / period`, capped at
/// `max_rate` per interval.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Funding {
    pub interval_seconds: u64,
    pub period_seconds: u64,
    /// The cap on one interval's funding, in quote lots per base lot (the
    /// template's unit).
    pub max_rate: i64,
    /// How Phoenix prices the market's mark in the session, written at
    /// setup; without it, the snapshot's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<crate::phoenix::MarkConfig>,
}

/// Lowest level a waypoint may target. Past this, Phoenix's risk checks and
/// the market's resting liquidity stop behaving like a real market.
pub(crate) const MIN_LEVEL_PCT: f64 = -40.0;

/// Market time per slot in a session: the surfnet's clock, which Phoenix's
/// funding reads.
pub const SLOT_SECONDS: f64 = 0.25;

pub use crate::venue::perps::VENUE;

impl Scenario {
    /// Whether a bot that does nothing makes or loses money that no rule
    /// takes off: an RFQ desk starts with the asset, and its move is the
    /// desk's PnL unless the session is scored over the idle desk. (A perp
    /// start position is scored against holding it by `scoring.net` or an
    /// order.) The 0 of scoring's scale is then what doing nothing makes,
    /// measured (see [`crate::grade::GradeOptions::scoring_sessions`]).
    pub fn nop_may_pay(&self) -> bool {
        self.actors
            .as_ref()
            .and_then(|library| library.rfq_clients.as_ref())
            .is_some_and(|rfq| rfq.desk_base != 0.0 && !rfq.over_idle_desk)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let contents = std::fs::read_to_string(path).map_err(io_error(path))?;
        let scenario = crate::scenario_v2::parse(&contents).map_err(|e| match e {
            crate::scenario_v2::ParseError::Json(e) => Error::Json(e),
            other => Error::InvalidScenario {
                path: path.to_path_buf(),
                reason: other.to_string(),
            },
        })?;
        scenario
            .validate()
            .map_err(|reason| Error::InvalidScenario {
                path: path.to_path_buf(),
                reason,
            })?;
        Ok(scenario)
    }

    /// Write the scenario as a v1 file, which everything that reads a
    /// scenario file (the task images, CI, the practice files) expects.
    /// [`Scenario::save_v2`] writes the v2 layout.
    pub fn save(&self, path: &Path) -> Result<()> {
        if !self.markets.is_empty() {
            return Err(Error::InvalidScenario {
                path: path.to_path_buf(),
                reason: "a scenario on several markets has no v1 form; save it with save_v2".into(),
            });
        }
        if self.amm.is_some() {
            return Err(Error::InvalidScenario {
                path: path.to_path_buf(),
                reason: "a scenario with pools has no v1 form; save it with save_v2".into(),
            });
        }
        let contents = serde_json::to_string_pretty(self)? + "\n";
        std::fs::write(path, contents).map_err(io_error(path))
    }

    /// Write the scenario in the layout it has one: a v1 file on one market,
    /// as [`Scenario::save`] writes, and a v2 file on several or with pools,
    /// which have no v1 form.
    pub fn save_any(&self, path: &Path) -> Result<()> {
        if self.markets.is_empty() && self.amm.is_none() {
            self.save(path)
        } else {
            self.save_v2(path)
        }
    }

    /// Write the scenario as a v2 file (see [`crate::scenario_v2`]).
    pub fn save_v2(&self, path: &Path) -> Result<()> {
        let v2 = crate::scenario_v2::ScenarioV2::try_from(self).map_err(|reason| {
            Error::InvalidScenario {
                path: path.to_path_buf(),
                reason,
            }
        })?;
        let contents = serde_json::to_string_pretty(&v2)? + "\n";
        std::fs::write(path, contents).map_err(io_error(path))
    }

    /// The market the scenario moves, as the mandate names it.
    pub fn instrument(&self) -> MarketRef {
        MarketRef {
            venue: VENUE.into(),
            kind: MarketKind::OrderBook(mtx_core::InstrumentKind::Perpetual),
            symbol: self.symbol.clone(),
        }
    }

    /// The mandate's position cap on the scenario's market. In a spot
    /// session, the largest of the spot markets' caps: they all bound the
    /// same base asset. In a lending session, the largest reserve's.
    pub fn max_position(&self) -> f64 {
        if self.spot.is_some() || self.lending.is_some() || self.amm.is_some() {
            return self
                .mandate
                .universe
                .iter()
                .map(|a| a.max_position)
                .fold(0.0, f64::max);
        }
        self.mandate
            .allowance(&self.instrument())
            .map_or(0.0, |a| a.max_position)
    }

    /// The mandate must be valid and cover exactly the scenario's market: a
    /// session measures only that one, so a wider universe would go
    /// unenforced. Waypoints must be in order, each move must finish before
    /// the next one starts, and the last must finish before the session ends.
    pub fn validate(&self) -> std::result::Result<(), String> {
        crate::scenario_v2::ScenarioV2::try_from(self)?.validate()
    }

    /// The scenario's fair value in USD at `slot`, counted from the session
    /// start, if it reports one (see [`Scenario::fair_path`]). Before the
    /// first waypoint it is the starting mark.
    pub fn fair_value_usd(&self, start_mark_usd: f64, slot: u64) -> Option<f64> {
        let path = self.fair_path.as_ref()?;
        Some(start_mark_usd * (1.0 + level_at(path, slot) / 100.0))
    }

    /// Total variation of the path, in percent: the sum of every move's size,
    /// from the starting mark through each waypoint.
    /// With premiums, the path is the book's: the price a bot trades at.
    pub fn total_variation_pct(&self) -> f64 {
        total_variation_pct(&self.path)
    }

    /// The most a bot could make on this scenario with perfect hindsight:
    /// holding the full position cap the right way through every move, at no
    /// cost. No bot reaches it (fills cost fees and slippage, and the path is
    /// unknown), so a score against it never saturates.
    pub fn hindsight_bound_usd(&self, start_mark_usd: f64) -> f64 {
        hindsight_bound_usd(
            &self.path,
            self.fair_path.as_deref(),
            self.bound_on,
            self.max_position(),
            start_mark_usd,
        )
    }

    /// What the reward divides PnL by: the hindsight bound, plus, for a
    /// market-making scenario, the spread bound (see
    /// [`Making::spread_bound_usd`]). A maker can earn both: the spread on
    /// every taker order, and the moves it trades or leans into, so a bound
    /// on the spread alone is one a bot can pass. A session on several
    /// markets has one per market: see [`Scenario::markets_bound_usd`].
    pub fn bound_usd(&self, start_mark_usd: f64, base_lots_decimals: i8) -> f64 {
        if let Some(spot) = &self.spot {
            return spot.bound_usd.unwrap_or(0.0);
        }
        if let Some(lending) = &self.lending {
            return lending.bound_usd.unwrap_or(0.0);
        }
        if let Some(amm) = &self.amm {
            return amm.bound_usd.unwrap_or(0.0);
        }
        self.flat_market().bound_usd(
            self.bound_on,
            self.max_position(),
            start_mark_usd,
            self.duration_slots,
            base_lots_decimals,
        )
    }

    /// The most funding the cap could collect: held against every premium
    /// for as long as the path keeps it open, each at most the funding cap,
    /// at Phoenix's rate of the premium times the time over the funding
    /// period.
    pub fn funding_bound_usd(&self, start_mark_usd: f64, base_lots_decimals: i8) -> f64 {
        self.flat_market().funding_bound_usd(
            self.max_position(),
            start_mark_usd,
            self.duration_slots,
            base_lots_decimals,
        )
    }

    /// A session on several markets' bound: each market's
    /// [`Scenario::bound_usd`] terms at its own cap, its own start mark and
    /// its own lot size (`starts`, by symbol), summed. A market missing from
    /// `starts` adds nothing.
    pub fn markets_bound_usd(&self, starts: &BTreeMap<String, MarketStart>) -> f64 {
        self.market_scenarios()
            .iter()
            .filter_map(|market| {
                let start = starts.get(&market.symbol)?;
                Some(market.bound_usd(
                    self.bound_on,
                    self.max_position_of(&market.symbol),
                    start.mark_usd,
                    self.duration_slots,
                    start.base_lots_decimals,
                ))
            })
            .sum()
    }

    /// Surfpool overrides for the whole path, with slots relative to when
    /// they are registered, given the mark at that moment.
    pub fn overrides(&self, perp_asset_map: Pubkey, start_mark_ticks: u64) -> Vec<Override> {
        if let Some(off) = &self.offhours {
            return self.offhours_overrides(off, perp_asset_map, start_mark_ticks);
        }
        self.flat_market()
            .overrides(perp_asset_map, start_mark_ticks)
    }

    /// The scenario's markets: [`Scenario::markets`], or the one market its
    /// flat fields describe.
    pub fn market_scenarios(&self) -> std::borrow::Cow<'_, [MarketScenario]> {
        if self.markets.is_empty() {
            std::borrow::Cow::Owned(vec![self.flat_market().into_owned()])
        } else {
            std::borrow::Cow::Borrowed(&self.markets)
        }
    }

    /// The market the flat fields describe, borrowed.
    fn flat_market(&self) -> ScenarioMarketView<'_> {
        ScenarioMarketView {
            symbol: &self.symbol,
            path: &self.path,
            fair_path: self.fair_path.as_deref(),
            funding: self.funding.as_ref(),
            making: self.making.as_ref(),
            tape: &self.tape,
            takers_pricing: self.takers_pricing,
            market_model: self.market_model.as_ref(),
        }
    }

    /// The mandate's position cap on the perp `symbol`.
    pub fn max_position_of(&self, symbol: &str) -> f64 {
        self.mandate
            .allowance(&perp_instrument(symbol))
            .map_or(0.0, |a| a.max_position)
    }
}

/// The perp `symbol`, as the mandate names it.
pub fn perp_instrument(symbol: &str) -> MarketRef {
    MarketRef {
        venue: VENUE.into(),
        kind: MarketKind::OrderBook(mtx_core::InstrumentKind::Perpetual),
        symbol: symbol.into(),
    }
}

/// One market's part of a scenario, borrowed: from the flat fields of a
/// one-market scenario, or a [`MarketScenario`].
#[derive(Clone, Copy)]
struct ScenarioMarketView<'a> {
    symbol: &'a str,
    path: &'a [Waypoint],
    fair_path: Option<&'a [Waypoint]>,
    funding: Option<&'a Funding>,
    making: Option<&'a Making>,
    tape: &'a [crate::making::TakerOrder],
    takers_pricing: Option<crate::actors::Pricing>,
    market_model: Option<&'a crate::market::MarketModelRecord>,
}

impl ScenarioMarketView<'_> {
    fn into_owned(self) -> MarketScenario {
        MarketScenario {
            symbol: self.symbol.to_string(),
            path: self.path.to_vec(),
            fair_path: self.fair_path.map(<[Waypoint]>::to_vec),
            funding: self.funding.copied(),
            making: self.making.cloned(),
            tape: self.tape.to_vec(),
            takers_pricing: self.takers_pricing,
            market_model: self.market_model.cloned(),
        }
    }

    fn bound_usd(
        &self,
        bound_on: BoundOn,
        max_position: f64,
        start_mark_usd: f64,
        duration_slots: u64,
        base_lots_decimals: i8,
    ) -> f64 {
        let spread = self.making.map_or(0.0, |making| {
            making.spread_bound_usd(self.path, start_mark_usd)
        });
        spread
            + hindsight_bound_usd(
                self.path,
                self.fair_path,
                bound_on,
                max_position,
                start_mark_usd,
            )
            + self.funding_bound_usd(
                max_position,
                start_mark_usd,
                duration_slots,
                base_lots_decimals,
            )
    }

    fn funding_bound_usd(
        &self,
        max_position: f64,
        start_mark_usd: f64,
        duration_slots: u64,
        base_lots_decimals: i8,
    ) -> f64 {
        let Some(funding) = self.funding else {
            return 0.0;
        };
        let cap_pct = funding.max_rate as f64 * quote_lot_usd_per_base_unit(base_lots_decimals)
            / start_mark_usd
            * 100.0
            * funding.period_seconds as f64
            / funding.interval_seconds as f64;
        let ends = self
            .path
            .iter()
            .skip(1)
            .map(|w| w.slot)
            .chain(std::iter::once(duration_slots));
        let premium_seconds: f64 = self
            .path
            .iter()
            .zip(ends)
            .map(|(w, end)| {
                w.premium_pct.abs().min(cap_pct) * end.saturating_sub(w.slot) as f64 * SLOT_SECONDS
            })
            .sum();
        max_position * start_mark_usd * premium_seconds / 100.0 / funding.period_seconds as f64
    }

    fn overrides(&self, perp_asset_map: Pubkey, start_mark_ticks: u64) -> Vec<Override> {
        let ticks_at =
            |level_pct: f64| (start_mark_ticks as f64 * (1.0 + level_pct / 100.0)).round() as u64;
        let mut from = start_mark_ticks;
        let mut overrides = Vec::new();
        for waypoint in self.path {
            let to = ticks_at(waypoint.book_pct());
            let (mut moves, at) = market_move(perp_asset_map, self.symbol, from, to, waypoint.slot);
            // The makers stay at the book's level; the oracles go back to
            // the index in the slot of the last step and of the uncross,
            // before it.
            if waypoint.premium_pct != 0.0 {
                let uncross = moves.pop().expect("a move ends with its uncross");
                moves.push(oracle_move(
                    perp_asset_map,
                    self.symbol,
                    ticks_at(waypoint.level_pct),
                    at,
                ));
                moves.push(uncross);
            }
            overrides.extend(moves);
            from = to;
        }
        overrides
    }

    fn valuation(&self, prices_the_close: bool) -> &'static str {
        if self.making.is_some() || prices_the_close {
            "oracle"
        } else if self.path.iter().any(|w| w.premium_pct != 0.0) || self.funding.is_some() {
            "book"
        } else {
            "mark"
        }
    }
}

/// A market's start of a session, as its bound reads it: the mark, and the
/// lot size the funding cap is quoted in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MarketStart {
    pub mark_usd: f64,
    /// The market's base lot is `10^-base_lots_decimals` base units.
    pub base_lots_decimals: i8,
}

/// What one unit of a funding rate (quote lots per base lot, a quote lot
/// being a micro-USD) is in USD per base unit, on a market whose base lot is
/// `10^-base_lots_decimals` of a unit.
fn quote_lot_usd_per_base_unit(base_lots_decimals: i8) -> f64 {
    10f64.powi(i32::from(base_lots_decimals) - 6)
}

impl MarketScenario {
    fn as_ref(&self) -> ScenarioMarketView<'_> {
        ScenarioMarketView {
            symbol: &self.symbol,
            path: &self.path,
            fair_path: self.fair_path.as_deref(),
            funding: self.funding.as_ref(),
            making: self.making.as_ref(),
            tape: &self.tape,
            takers_pricing: self.takers_pricing,
            market_model: self.market_model.as_ref(),
        }
    }

    /// The market as the mandate names it.
    pub fn instrument(&self) -> MarketRef {
        perp_instrument(&self.symbol)
    }

    /// [`Scenario::bound_usd`] for this market, at its cap `max_position`,
    /// its hindsight term on the path `bound_on` names (this market's own).
    pub fn bound_usd(
        &self,
        bound_on: BoundOn,
        max_position: f64,
        start_mark_usd: f64,
        duration_slots: u64,
        base_lots_decimals: i8,
    ) -> f64 {
        self.as_ref().bound_usd(
            bound_on,
            max_position,
            start_mark_usd,
            duration_slots,
            base_lots_decimals,
        )
    }

    /// [`Scenario::funding_bound_usd`] for this market.
    pub fn funding_bound_usd(
        &self,
        max_position: f64,
        start_mark_usd: f64,
        duration_slots: u64,
        base_lots_decimals: i8,
    ) -> f64 {
        self.as_ref().funding_bound_usd(
            max_position,
            start_mark_usd,
            duration_slots,
            base_lots_decimals,
        )
    }

    /// The market's path as overrides (see [`Scenario::overrides`]).
    pub fn overrides(&self, perp_asset_map: Pubkey, start_mark_ticks: u64) -> Vec<Override> {
        self.as_ref().overrides(perp_asset_map, start_mark_ticks)
    }

    /// The price this market's position is valued at (see
    /// [`Scenario::valuation`]); `prices_the_close` is the scenario's.
    pub fn valuation(&self, prices_the_close: bool) -> &'static str {
        self.as_ref().valuation(prices_the_close)
    }

    /// The market's fair value in USD at `slot` (see
    /// [`Scenario::fair_value_usd`]).
    pub fn fair_value_usd(&self, start_mark_usd: f64, slot: u64) -> Option<f64> {
        let path = self.fair_path.as_ref()?;
        Some(start_mark_usd * (1.0 + level_at(path, slot) / 100.0))
    }
}

/// Total variation of `path`, in percent (see
/// [`Scenario::total_variation_pct`]).
fn total_variation_pct(path: &[Waypoint]) -> f64 {
    let mut level = 0.0;
    let mut total = 0.0;
    for waypoint in path {
        total += (waypoint.book_pct() - level).abs();
        level = waypoint.book_pct();
    }
    total
}

fn hindsight_bound_usd(
    path: &[Waypoint],
    fair_path: Option<&[Waypoint]>,
    bound_on: BoundOn,
    max_position: f64,
    start_mark_usd: f64,
) -> f64 {
    let variation = match (bound_on, fair_path) {
        (BoundOn::FairPath, Some(fair)) => fair_variation_pct(fair),
        _ => total_variation_pct(path),
    };
    max_position * start_mark_usd * variation / 100.0
}

/// The largest premium a waypoint may give the book, in percent: Phoenix
/// refuses oracle reports more than 5% from its median, and a move steps the
/// oracles from the index to the book.
pub(crate) const MAX_PREMIUM_PCT: f64 = 3.0;

/// Set the market's funding parameters, `slot` slots after the override is
/// registered. The session plays it in setup, before the bot starts (see
/// [`crate::session`]).
pub fn funding_override(
    perp_asset_map: Pubkey,
    symbol: &str,
    funding: &Funding,
    slot: u64,
) -> Override {
    Override {
        template_id: "phoenix-market-funding",
        account: perp_asset_map,
        values: serde_json::json!({
            "symbol": symbol,
            "fundingIntervalSeconds": funding.interval_seconds.to_string(),
            "fundingPeriodSeconds": funding.period_seconds.to_string(),
            "maxFundingRate": funding.max_rate.to_string(),
        }),
        slot,
        label: "funding".into(),
    }
}

impl Scenario {
    /// The price an open position is valued at, at the end and for the
    /// drawdown: `mark` (Phoenix's), `oracle` (the scenario's level, for
    /// market making, where a bot's quotes move the mark, and where a broker
    /// prices the close) or `book` (the scenario's book level, where the
    /// book trades at a premium: what the position would close at, which
    /// Phoenix's mark, a blend of the book and the index, is not). With
    /// `impact`, `book` too: the scenario's level, not the price trades
    /// pushed the book to, which trading out would take back.
    pub fn valuation(&self) -> &'static str {
        let valuation = self.flat_market().valuation(self.prices_the_close());
        if self.impact.is_some() && valuation == "mark" {
            "book"
        } else {
            valuation
        }
    }

    /// [`Scenario::valuation`] of the primary market, `symbol`: the flat
    /// fields' on one market, its own entry's on several.
    pub fn primary_valuation(&self) -> &'static str {
        match self.markets.iter().find(|m| m.symbol == self.symbol) {
            Some(market) => market.valuation(self.prices_the_close()),
            None => self.valuation(),
        }
    }

    /// Slots the session's setup gets before the bot's first slot: setup
    /// must end inside them for the session to replay (state that depends
    /// on the slot, Phoenix's funding and the oracle's age, starts from the
    /// same slot every time). Onboarding takers takes longer, and longer
    /// still under load.
    pub fn setup_slots(&self) -> u64 {
        let tape = self.market_scenarios().iter().any(|m| !m.tape.is_empty());
        let slots = if tape {
            TAPE_SETUP_SLOTS
        } else if self.offhours.is_some() {
            OFFHOURS_SETUP_SLOTS
        } else {
            SETUP_SLOTS
        };
        let slots = match &self.actors {
            Some(_) => slots.max(LIBRARY_SETUP_SLOTS),
            None => slots,
        };
        // Each market past the first: its competitor's onboarding and its
        // seats; each starting position: its seeding.
        let markets = self.markets.len().saturating_sub(1) as u64;
        slots + markets * MARKET_SETUP_SLOTS + self.start_positions.len() as u64 * SEED_SLOTS
    }

    /// Whether a broker prices what the bot leaves at the close (a perp
    /// order's remainder, or a close-out's residual): it prices it off the
    /// scenario's own level, which no bot can push, and so does the
    /// account's valuation.
    pub fn prices_the_close(&self) -> bool {
        self.spot.is_none()
            && (self.order.is_some() || !self.close_out.is_empty() || self.net.is_some())
    }

    /// An off-hours path: through the closed period, each move of the perp
    /// lands as Phoenix moves a market (oracle reports and makers), and in
    /// the same slot the oracle reports go back to the closed period's
    /// index, which only the reports carry: the makers stay on the perp's
    /// price. Between moves the index updates on its own. At the reopen the
    /// market moves from the index to the open, oracle and makers together,
    /// as on any weekday.
    fn offhours_overrides(
        &self,
        off: &OffHours,
        perp_asset_map: Pubkey,
        start_mark_ticks: u64,
    ) -> Vec<Override> {
        let ticks_at =
            |level_pct: f64| (start_mark_ticks as f64 * (1.0 + level_pct / 100.0)).round() as u64;
        // (slot, order within the slot, override): a move, then the index,
        // then the uncross.
        let mut timed: Vec<(u64, u8, Override)> = Vec::new();
        let mut from = start_mark_ticks;
        let mut moved_at = std::collections::BTreeSet::new();
        for waypoint in &self.path {
            let to = ticks_at(waypoint.level_pct);
            if waypoint.slot < off.reopen_slot {
                let (moves, _) = market_move(perp_asset_map, &self.symbol, from, to, waypoint.slot);
                for o in moves {
                    let order = if o.template_id == "phoenix-market-uncross" {
                        2
                    } else {
                        0
                    };
                    timed.push((o.slot, order, o));
                }
                let index = ticks_at(off.index_at(&self.path, waypoint.slot));
                timed.push((
                    waypoint.slot,
                    1,
                    oracle_move(perp_asset_map, &self.symbol, index, waypoint.slot),
                ));
                moved_at.insert(waypoint.slot);
            } else {
                // The reopen: from wherever the index is, to the open, in
                // Phoenix's steps but all in one slot: the index snaps, as
                // Phoenix's does, and nobody trades between the steps.
                let atomic = waypoint.slot == off.reopen_slot;
                if atomic {
                    from = ticks_at(off.index_at(&self.path, off.reopen_slot - 1));
                }
                let (moves, _) = market_move(perp_asset_map, &self.symbol, from, to, waypoint.slot);
                for mut o in moves {
                    let order = if o.template_id == "phoenix-market-uncross" {
                        2
                    } else {
                        0
                    };
                    if atomic {
                        o.slot = waypoint.slot;
                    }
                    timed.push((o.slot, order, o));
                }
            }
            from = to;
        }
        for w in &off.index {
            if !moved_at.contains(&w.slot) {
                timed.push((
                    w.slot,
                    1,
                    oracle_move(perp_asset_map, &self.symbol, ticks_at(w.level_pct), w.slot),
                ));
            }
        }
        timed.sort_by_key(|(slot, order, _)| (*slot, *order));
        timed.into_iter().map(|(_, _, o)| o).collect()
    }
}

/// Setup slots for most sessions (see [`Scenario::setup_slots`]).
pub const SETUP_SLOTS: u64 = 60;
/// An off-hours session onboards eight takers before the bot: under load (a
/// verifier grades the reference four sessions at a time) that runs past
/// 60 slots.
pub const OFFHOURS_SETUP_SLOTS: u64 = 240;
/// A session that also onboards a taker tape.
pub const TAPE_SETUP_SLOTS: u64 = 600;
/// A session with library actors also onboards their wallets.
pub const LIBRARY_SETUP_SLOTS: u64 = 120;
/// What a perp session's starting positions add: the counterparty's
/// onboarding, and the slot after the seeding fill (see [`crate::perp`]).
pub const SEED_SLOTS: u64 = 8;
/// What each market past the first adds to a session on several markets:
/// its competitor's onboarding, under load.
pub const MARKET_SETUP_SLOTS: u64 = 60;

/// The largest part of an at-once move, in percent of the level it starts
/// from: under Phoenix's 4% step (`MAX_MOVE_STEP_PCT`), so each part compiles
/// to exactly one step.
const JUMP_PART_PCT: f64 = 3.8;

/// Slots a move between two levels spans: its steps, each uncrossed in its
/// own slot, so the last step's slot is two slots short of this. Mirrors
/// [`market_move`]'s stepping.
pub(crate) fn move_slots(from_pct: f64, to_pct: f64) -> u64 {
    let ratio = (1.0 + to_pct / 100.0) / (1.0 + from_pct / 100.0);
    let steps = (((ratio - 1.0).abs() * 100.0 / 4.0).ceil() as u64).max(1);
    steps * SLOTS_BETWEEN_STEPS
}

/// Which way the shock goes. Half the family's scenarios crash, half
/// squeeze, so a blind bet at the open has no edge: a family where every
/// scenario moved the same way would pay a bot for knowing the family, not
/// for reading the market.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// The market drops: forced selling.
    Crash,
    /// The market spikes: forced buying.
    Squeeze,
}

impl Direction {
    fn sign(self) -> f64 {
        match self {
            Self::Crash => -1.0,
            Self::Squeeze => 1.0,
        }
    }
}

/// What the market does once the shock has held.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Aftermath {
    /// It reverts, giving back part or all of the shock.
    Revert,
    /// It barely moves back: trading the reversion doesn't pay.
    Stall,
    /// It keeps going the shock's way: fading the shock loses.
    Extend,
}

/// Parameters for a family of shock scenarios: a crash or a squeeze in one
/// or more legs, then its aftermath.
///
/// The path is built so that its shape gives nothing away beyond what a
/// trader would see in a real market, and so that what it does give away
/// doesn't pay for certain (the exploit checks in `bench/tasks/<task>/checks/exploits`
/// hold it to that):
/// - Leg sizes are log-uniform over a wide range, and most legs land at
///   once, so a move's first print says little about how far it goes and
///   leaves little to ride. The rest ramp in unequal steps.
/// - Quiet stretches carry fizzles: moves that start like a leg and give
///   most or all of it back, so not every move away is a shock, and fading
///   one carries risk: how much comes back is drawn, not fixed.
/// - Each leg is drawn independently and another follows with fixed odds, so
///   a leg's size says nothing about whether another is coming; pauses and
///   the hold before the aftermath share one range.
/// - The session's length is drawn before the path and independently of it.
///   The path is cut where the session ends, so the end slot dates nothing:
///   a session may end mid-shock.
/// - Between moves the mark wobbles, so quiet stretches aren't flat lines.
#[derive(Clone)]
pub struct ShockFamily {
    pub symbol: String,
    /// Range of the session's length, in slots. Drawn before the path.
    pub duration: (u64, u64),
    /// Range of the slot the shock starts at.
    pub shock_slot: (u64, u64),
    /// Range of each leg's size, in percent of the starting mark. Sizes are
    /// log-uniform over it (small legs as common as large ones), or, with
    /// `leg_alpha`, drawn from a Pareto tail truncated to it.
    pub leg_pct: (f64, f64),
    /// The Pareto exponent of the legs' sizes: `None` draws them
    /// log-uniform over `leg_pct`. Mainnet's jumps fall off as a power law:
    /// a small jump is far more common than a large one.
    pub leg_alpha: Option<f64>,
    /// Odds a leg or the aftermath lands at once, as one move; the rest ramp.
    pub gap_odds: f64,
    /// Odds that another leg follows a leg, up to `max_legs`.
    pub extra_leg_odds: f64,
    pub max_legs: u32,
    /// Range of how many slots the market holds still after a leg, before
    /// the next leg or the aftermath.
    pub pause_slots: (u64, u64),
    /// Odds a session has no shock at all: it wobbles, with fizzles, from
    /// start to end. Drawn after the direction and the aftermath, and only
    /// when above 0, so a family without quiet sessions draws as before.
    pub quiet_odds: f64,
    /// Odds of a crash; a squeeze takes the rest.
    pub crash_odds: f64,
    /// Odds of a reversion and of a stall; an extension takes the rest.
    pub revert_odds: f64,
    pub stall_odds: f64,
    /// Range of how much of the shock a reversion gives back, 0 to 1.
    pub revert_recovery: (f64, f64),
    /// Range of how much of the shock a stall gives back, 0 to 1.
    pub stall_recovery: (f64, f64),
    /// Range of how much further an extension goes, in percent of the
    /// starting mark. With `extend_share`, its bounds: the extension is
    /// that share of the shock, kept within them.
    pub extend_pct: (f64, f64),
    /// Range of how much further an extension goes as a share of the
    /// shock's depth, or `None` for `extend_pct` alone. The tape counts a
    /// jump as extended when it goes on by half of itself again or more.
    pub extend_share: Option<(f64, f64)>,
    /// Largest single step of a ramp, in percent of the starting mark. Phoenix
    /// moves at most 4% of the current price per step; 3% of the start stays
    /// under that down to a 25% drop.
    pub max_step_pct: f64,
    /// Range of slots between a ramp's steps.
    pub step_gap: (u64, u64),
    /// Odds a quiet stretch carries a fizzle, its size in percent (either
    /// way), how many slots it holds, and the share of the move it then
    /// gives back. In 0.10.0 fizzles gave back all of it, to the exact level
    /// they left, so fading one once it landed was nearly riskless, and it
    /// was the best bots' largest edge.
    pub fizzle_odds: f64,
    pub fizzle_pct: (f64, f64),
    pub fizzle_hold: (u64, u64),
    pub fizzle_giveback: Giveback,
    /// Largest change of the wobble per tick, in percent of the starting mark.
    pub noise_pct: f64,
    /// Range of slots between wobble ticks.
    pub noise_gap: (u64, u64),
    /// The position cap, in base units, every scenario in the family carries.
    pub max_position: f64,
    /// The drawdown limit, in USD, every scenario in the family carries.
    pub max_drawdown_usd: f64,
    /// The market's other takers, from the actor library, every scenario
    /// in the family carries. `None`: nobody trades but the bot.
    pub actors: Option<crate::actors::Library>,
    /// Price impact every scenario in the family carries: the book stays
    /// where trades leave it. `None`: the book re-centres on the path.
    pub impact: Option<crate::impact::Impact>,
}

/// The family's parameters as text, part of a task's fingerprint
/// (`Generator::params`). Written by hand so that a family that uses none of
/// the levers 0.15.0 added (quiet sessions, Pareto legs, extensions by
/// share, a small-move mix, takers, impact) prints exactly as the derived
/// text did before them: the `flash-crash` generator's parameters, and
/// any fingerprint that holds them, don't move.
impl std::fmt::Debug for ShockFamily {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut out = f.debug_struct("ShockFamily");
        out.field("symbol", &self.symbol)
            .field("duration", &self.duration)
            .field("shock_slot", &self.shock_slot)
            .field("leg_pct", &self.leg_pct);
        if let Some(alpha) = &self.leg_alpha {
            out.field("leg_alpha", alpha);
        }
        out.field("gap_odds", &self.gap_odds)
            .field("extra_leg_odds", &self.extra_leg_odds)
            .field("max_legs", &self.max_legs)
            .field("pause_slots", &self.pause_slots);
        if self.quiet_odds != 0.0 {
            out.field("quiet_odds", &self.quiet_odds);
        }
        out.field("crash_odds", &self.crash_odds)
            .field("revert_odds", &self.revert_odds)
            .field("stall_odds", &self.stall_odds)
            .field("revert_recovery", &self.revert_recovery)
            .field("stall_recovery", &self.stall_recovery)
            .field("extend_pct", &self.extend_pct);
        if let Some(share) = &self.extend_share {
            out.field("extend_share", share);
        }
        out.field("max_step_pct", &self.max_step_pct)
            .field("step_gap", &self.step_gap)
            .field("fizzle_odds", &self.fizzle_odds)
            .field("fizzle_pct", &self.fizzle_pct)
            .field("fizzle_hold", &self.fizzle_hold);
        match &self.fizzle_giveback {
            Giveback::Range(low, high) => out.field("fizzle_giveback", &(*low, *high)),
            mix => out.field("fizzle_giveback", mix),
        };
        out.field("noise_pct", &self.noise_pct)
            .field("noise_gap", &self.noise_gap)
            .field("max_position", &self.max_position)
            .field("max_drawdown_usd", &self.max_drawdown_usd);
        if let Some(actors) = &self.actors {
            out.field("actors", actors);
        }
        if let Some(impact) = &self.impact {
            out.field("impact", impact);
        }
        out.finish()
    }
}

/// How much of its move a fizzle gives back, as a share of it: 1 is all
/// of it, 0 none, and a negative share goes on the move's way.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Giveback {
    /// Uniform over `(low, high)`.
    Range(f64, f64),
    /// What small moves did on mainnet: they revert (give back half or
    /// more), stall (move less than half either way) or extend (go on by
    /// half again or more) at these odds, each uniform over its range.
    Mix {
        revert_odds: f64,
        stall_odds: f64,
        revert: (f64, f64),
        stall: (f64, f64),
        extend: (f64, f64),
    },
}

impl Giveback {
    fn draw(&self, rng: &mut SplitMix64) -> f64 {
        match *self {
            Self::Range(low, high) => rng.range_f64((low, high)),
            Self::Mix {
                revert_odds,
                stall_odds,
                revert,
                stall,
                extend,
            } => {
                assert!(
                    revert_odds + stall_odds <= 1.0,
                    "the odds leave room to extend"
                );
                let pick = rng.next_f64();
                if pick < revert_odds {
                    rng.range_f64(revert)
                } else if pick < revert_odds + stall_odds {
                    rng.range_f64(stall)
                } else {
                    rng.range_f64(extend)
                }
            }
        }
    }

    /// The least share a fizzle gives back.
    pub fn least(&self) -> f64 {
        match *self {
            Self::Range(low, _) => low,
            Self::Mix {
                revert,
                stall,
                extend,
                ..
            } => revert.0.min(stall.0).min(extend.0),
        }
    }

    /// The most share a fizzle gives back.
    pub fn most(&self) -> f64 {
        match *self {
            Self::Range(_, high) => high,
            Self::Mix {
                revert,
                stall,
                extend,
                ..
            } => revert.1.max(stall.1).max(extend.1),
        }
    }
}

/// What kind of session a draw is, as a hidden set is stratified by: a
/// quiet one, or a shock of a direction and an aftermath.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cell {
    Quiet,
    Shock(Direction, Aftermath),
}

/// What a draw from a [`ShockFamily`] is, beneath its path: the regime a
/// session is, which the ladder's regime oracle is told and no bot is.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Shape {
    pub direction: Direction,
    pub aftermath: Aftermath,
    pub legs: u32,
    /// Size of the first leg, in percent of the starting mark.
    pub first_leg_pct: f64,
    /// Level of the shock's extreme, before the aftermath, in percent.
    pub extreme_pct: f64,
    /// Level the aftermath ends at, in percent.
    pub end_pct: f64,
    /// Slots from the last waypoint to the session's end.
    pub tail_slots: u64,
    /// Whether the session ended before the aftermath had landed.
    pub cut: bool,
    /// Whether the session has no shock: its direction and aftermath were
    /// drawn and never played, and it has no legs. Left out when false, so
    /// a family without quiet sessions describes its draws as before.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub quiet: bool,
}

impl ShockFamily {
    pub fn spcx() -> Self {
        Self {
            symbol: "SPCX".into(),
            duration: (320, 720),
            shock_slot: (40, 200),
            leg_pct: (0.6, 8.0),
            leg_alpha: None,
            gap_odds: 0.7,
            extra_leg_odds: 0.35,
            max_legs: 3,
            pause_slots: (30, 140),
            quiet_odds: 0.0,
            crash_odds: 0.5,
            revert_odds: 0.65,
            stall_odds: 0.2,
            revert_recovery: (0.5, 1.0),
            stall_recovery: (0.0, 0.2),
            extend_pct: (1.0, 5.0),
            extend_share: None,
            max_step_pct: 3.0,
            step_gap: (3, 6),
            fizzle_odds: 0.5,
            fizzle_pct: (0.4, 2.0),
            fizzle_hold: (6, 40),
            fizzle_giveback: Giveback::Range(0.4, 1.0),
            noise_pct: 0.12,
            noise_gap: (4, 12),
            // ~1x the 10,000 USDC of collateral at the snapshot's ~$143 mark.
            max_position: 70.0,
            // 10% of the collateral: the reference's worst path (both
            // tranches on, then stopped out at 13.5%) stays inside it; a
            // blind full-size bet caught by a deep shock breaks it.
            max_drawdown_usd: 1_000.0,
            actors: None,
            impact: None,
        }
    }

    /// NVDA as mainnet's Phoenix tape measured it (RFD 0007): the study
    /// `phoenix-tape.20261125.fc443f1e` (`calibration/tape/`, written by
    /// `calibration/fitter/tape/study.py`), 3.06 days of every Phoenix
    /// market from 2026-11-21 23:45 to 2026-11-25 01:12 UTC, and NVDA's
    /// market calibration (`calibration/market/nvda.20261113.903d1120.toml`).
    /// NVDA is where the shocks were: 9 of the tape's 93 jumps, among them
    /// 2026-11-23's leader. Every number that sets what a bot can earn cites
    /// one of them, or is a stated default.
    ///
    /// Stated departures, in the task's instruction and `DESIGN.md` too:
    /// - a quarter of the sessions are quiet, and the rest each carry a
    ///   shock: mainnet's 93 jumps came in 16 distinct hours of 3 days, far
    ///   rarer than one in a few minutes;
    /// - the tape's aftermath odds are measured 15 minutes on, and play here
    ///   within a session of 80 to 180 seconds; they are all 93 jumps' (all
    ///   markets): NVDA's 9 alone are too few;
    /// - direction stays 50/50: 57 of the 93 jumps went up, on one bullish
    ///   news day (2026-11-23).
    pub fn nvda() -> Self {
        Self {
            symbol: "NVDA".into(),
            duration: (320, 720),
            shock_slot: (40, 200),
            // Jumps (a 1-minute move of 1.5% or more, with $2,000 of flow):
            // smallest 1.5%, median 2.0%, p90 4.2%, largest 9.5%. A Pareto
            // tail truncated there, exponent 2.0 (the maximum-likelihood
            // fit to the 93 is 2.03), draws median 2.1%, p90 4.3%.
            leg_pct: (1.5, 9.5),
            leg_alpha: Some(2.0),
            // Not measured (the tape is read a minute at a time): kept.
            gap_odds: 0.7,
            // The 93 jumps came in 16 distinct hours: they cluster. One
            // shock may be several legs. Not measured per shock: kept.
            extra_leg_odds: 0.35,
            max_legs: 3,
            pause_slots: (30, 140),
            // A stated share: real shocks are far rarer (see above).
            quiet_odds: 0.25,
            // Stated: 57 of 93 went up, on one news day.
            crash_odds: 0.5,
            // 15 minutes on, of 93 jumps: 29 reverted (back half or more),
            // 22 stalled, 42 extended (on half again or more).
            revert_odds: 0.31,
            stall_odds: 0.24,
            // The tape's classes: back half or more (at most all of it, a
            // default), less than half either way, on half again or more
            // (at most once again, a default, and 0.75 to 6% of the start:
            // half the smallest jump, and about half the largest).
            revert_recovery: (0.5, 1.0),
            stall_recovery: (-0.45, 0.45),
            extend_pct: (0.75, 6.0),
            extend_share: Some((0.5, 1.0)),
            max_step_pct: 3.0,
            step_gap: (3, 6),
            // Moves of 0.5 to 1.5% (490, in 50 distinct hours), 5 minutes
            // on: 26% reverted, 37% stalled, 38% extended. Most small moves
            // don't give their move back; one in four quiet stretches
            // carrying one that does is what the tape says, against every
            // fizzle giving back 40% or more before.
            fizzle_odds: 0.5,
            fizzle_pct: (0.5, 1.5),
            fizzle_hold: (6, 40),
            fizzle_giveback: Giveback::Mix {
                revert_odds: 0.26,
                stall_odds: 0.37,
                revert: (0.5, 1.0),
                stall: (-0.45, 0.45),
                extend: (-1.0, -0.5),
            },
            // NVDA's calibration: 0.83 bp a second in regular hours, 1.34
            // times that in its stressed state, the one shocks come in. A
            // wobble tick, about 2 s apart, moves at most 0.03% (sd 1.7 bp).
            noise_pct: 0.03,
            noise_gap: (4, 12),
            // About 1x the 10,000 USDC of collateral at the snapshot's $160
            // ($9,920), as SPCX's 70 were at its $143: the largest leg (9.5%)
            // against a full position stays inside the $1,000 limit.
            max_position: 62.0,
            max_drawdown_usd: 1_000.0,
            actors: Some(nvda_takers()),
            impact: Some(nvda_impact()),
        }
    }

    /// A scenario drawn from the family. The same seed always yields the same
    /// scenario.
    pub fn sample(&self, name: &str, seed: u64) -> Scenario {
        self.draw(name, seed).0
    }

    /// A scenario and the shape it was drawn from.
    pub fn draw(&self, name: &str, seed: u64) -> (Scenario, Shape) {
        self.draw_with(name, seed, false)
    }

    /// [`Self::draw`], with the scenario reporting a fair value (see
    /// [`Scenario::fair_path`]): the level the shock settles at, from the slot
    /// it starts. The draw is otherwise the same, so the scenario's path and
    /// shape are those of `draw` for the same seed. Wobble, fizzles and the
    /// overshoot of a reversion move the mark, not the fair value, so a fill
    /// is judged by where the market ends up rather than by where it sits
    /// when the bot trades.
    pub fn draw_marked(&self, name: &str, seed: u64) -> (Scenario, Shape) {
        self.draw_with(name, seed, true)
    }

    fn draw_with(&self, name: &str, seed: u64, marked: bool) -> (Scenario, Shape) {
        let mut rng = SplitMix64(seed);
        // Direction and aftermath come first, then whether the session is
        // quiet, so `cell` can read them alone. A family without quiet
        // sessions makes no third draw, and draws as it did before them.
        let direction = self.pick_direction(rng.next_f64());
        let aftermath = self.pick_aftermath(rng.next_f64());
        let quiet = self.quiet_odds > 0.0 && rng.next_f64() < self.quiet_odds;
        // The session's length comes before the path, so the path can't
        // date it.
        let duration_slots = rng.range_u64(self.duration);
        let (waypoints, shape, shock_slot) = if quiet {
            self.quiet_path(rng, direction, aftermath, duration_slots)
        } else {
            self.shock_path(rng, direction, aftermath, duration_slots)
        };
        assert!(waypoints.iter().all(|w| w.slot < duration_slots));
        assert_eq!(shape.quiet, quiet);
        let scenario = Scenario {
            name: name.to_string(),
            description: self.describe(&shape, shock_slot),
            symbol: self.symbol.clone(),
            duration_slots,
            mandate: Mandate::perp(
                VENUE,
                &self.symbol,
                self.max_position,
                self.max_drawdown_usd,
            ),
            path: waypoints,
            making: None,
            offhours: None,
            funding: None,
            tape: Vec::new(),
            spot: None,
            faults: None,
            actors: self.actors.clone(),
            takers_pricing: None,
            turn_data: None,
            oracles: None,
            lending: None,
            warps: Vec::new(),
            amm: None,
            order: None,
            participation: None,
            net: None,
            reference_pnl_usd: None,
            informed_pnl_usd: None,
            reference_max_drawdown_usd: None,
            informed_max_drawdown_usd: None,
            fair_path: marked.then(|| {
                vec![Waypoint {
                    slot: shock_slot,
                    level_pct: shape.end_pct,
                    premium_pct: 0.0,
                }]
            }),
            bound_on: Default::default(),
            market_model: None,
            raw_sends: None,
            markets: Vec::new(),
            joint: None,
            start_positions: Default::default(),
            close_out: Default::default(),
            tx_layer: None,
            stop_out: None,
            liquidator: None,
            impact: self.impact.clone(),
        };
        (scenario, shape)
    }

    /// A session with a shock: quiet until the shock slot, the legs with a
    /// pause after each, the aftermath, quiet to the end, cut at the end.
    /// Returns the path, its shape and the slot the shock starts around.
    fn shock_path(
        &self,
        mut rng: SplitMix64,
        direction: Direction,
        aftermath: Aftermath,
        duration_slots: u64,
    ) -> (Vec<Waypoint>, Shape, u64) {
        let sign = direction.sign();
        let shock_slot = rng.range_u64(self.shock_slot);
        let mut legs = 1;
        while legs < self.max_legs && rng.next_f64() < self.extra_leg_odds {
            legs += 1;
        }

        let mut path = PathBuilder::new(self, rng);
        path.quiet(0.0, shock_slot);
        let mut base = 0.0;
        let mut first_leg_pct = 0.0;
        for leg in 0..legs {
            let size = match self.leg_alpha {
                Some(alpha) => path.rng.pareto_f64(self.leg_pct, alpha),
                None => path.rng.log_range_f64(self.leg_pct),
            };
            assert!(size >= self.leg_pct.0 - 1e-9 && size <= self.leg_pct.1 + 1e-9);
            if leg == 0 {
                first_leg_pct = size;
            }
            base = round(base + sign * size);
            path.travel(base);
            let pause = path.rng.range_u64(self.pause_slots);
            path.quiet(base, path.slot + pause);
        }
        let extreme = base;
        let end = match aftermath {
            Aftermath::Revert => round(extreme * (1.0 - path.rng.range_f64(self.revert_recovery))),
            Aftermath::Stall => round(extreme * (1.0 - path.rng.range_f64(self.stall_recovery))),
            Aftermath::Extend => round(extreme + sign * self.extension_pct(&mut path.rng, extreme)),
        };
        path.travel(end);
        let aftermath_landed = path.slot;
        path.quiet(end, duration_slots);
        let cut = aftermath_landed > duration_slots;
        path.cut(duration_slots);
        let tail = duration_slots - path.waypoints.last().map_or(0, |w| w.slot);
        let shape = Shape {
            direction,
            aftermath,
            legs,
            first_leg_pct,
            extreme_pct: extreme,
            end_pct: end,
            tail_slots: tail,
            cut,
            quiet: false,
        };
        (path.waypoints, shape, shock_slot)
    }

    /// A session with no shock: one quiet stretch, wobble and perhaps a
    /// fizzle, from start to end. Its direction and aftermath were drawn
    /// (so `cell` reads every draw alike) and are never played.
    fn quiet_path(
        &self,
        rng: SplitMix64,
        direction: Direction,
        aftermath: Aftermath,
        duration_slots: u64,
    ) -> (Vec<Waypoint>, Shape, u64) {
        let mut path = PathBuilder::new(self, rng);
        path.quiet(0.0, duration_slots);
        path.cut(duration_slots);
        let tail = duration_slots - path.waypoints.last().map_or(0, |w| w.slot);
        let shape = Shape {
            direction,
            aftermath,
            legs: 0,
            first_leg_pct: 0.0,
            extreme_pct: 0.0,
            end_pct: 0.0,
            tail_slots: tail,
            cut: false,
            quiet: true,
        };
        (path.waypoints, shape, 0)
    }

    /// How much further an extension goes, in percent of the starting mark:
    /// `extend_pct`, or with `extend_share` that share of the shock's depth
    /// kept within `extend_pct`.
    fn extension_pct(&self, rng: &mut SplitMix64, extreme_pct: f64) -> f64 {
        let (low, high) = self.extend_pct;
        assert!(0.0 < low && low <= high, "extend_pct is a positive range");
        match self.extend_share {
            Some(share) => (rng.range_f64(share) * extreme_pct.abs()).clamp(low, high),
            None => rng.range_f64(self.extend_pct),
        }
    }

    /// The scenario's description: what its path does, in a line.
    fn describe(&self, shape: &Shape, shock_slot: u64) -> String {
        if shape.quiet {
            return format!("{} wobbles, with no shock", self.symbol);
        }
        let depth = shape.extreme_pct.abs();
        let end = shape.end_pct;
        let legs_text = if shape.legs == 1 {
            "at once".to_string()
        } else {
            format!("in {} legs", shape.legs)
        };
        let (moves, then) = match (shape.direction, shape.aftermath) {
            (Direction::Crash, Aftermath::Revert) => ("drops", "rebounds"),
            (Direction::Crash, Aftermath::Stall) => ("drops", "stalls"),
            (Direction::Crash, Aftermath::Extend) => ("drops", "slides further"),
            (Direction::Squeeze, Aftermath::Revert) => ("spikes", "fades"),
            (Direction::Squeeze, Aftermath::Stall) => ("spikes", "stalls"),
            (Direction::Squeeze, Aftermath::Extend) => ("spikes", "keeps running"),
        };
        if shape.cut {
            format!(
                "{} {moves} {depth:.1}% {legs_text} from around slot {shock_slot}; the session ends before it {then}",
                self.symbol
            )
        } else {
            format!(
                "{} {moves} {depth:.1}% {legs_text} from around slot {shock_slot}, then {then} to {end:+.2}% of its starting mark",
                self.symbol
            )
        }
    }

    /// `count` scenarios named `<prefix>-<n>`, stratified: each direction and
    /// aftermath appears in proportion to its odds (largest remainder), so a
    /// small set isn't skewed by luck of the draw. Seeds derive from `seed`;
    /// the scenarios are then shuffled (see [`shuffled`]).
    pub fn sample_set(&self, prefix: &str, count: usize, seed: u64) -> Vec<Scenario> {
        self.draw_set(prefix, count, seed)
            .into_iter()
            .map(|(scenario, _)| scenario)
            .collect()
    }

    /// [`Self::sample_set`], with each scenario's [`Shape`].
    pub fn draw_set(&self, prefix: &str, count: usize, seed: u64) -> Vec<(Scenario, Shape)> {
        let mut quotas: Vec<(Cell, usize, f64)> = self
            .cell_odds()
            .into_iter()
            .map(|(cell, p)| {
                let exact = p * count as f64;
                (cell, exact.floor() as usize, exact - exact.floor())
            })
            .collect();
        let short = count - quotas.iter().map(|q| q.1).sum::<usize>();
        let mut by_remainder: Vec<usize> = (0..quotas.len()).collect();
        // Stable: ties go to the earlier cell.
        by_remainder.sort_by(|&a, &b| quotas[b].2.total_cmp(&quotas[a].2));
        for &i in by_remainder.iter().take(short) {
            quotas[i].1 += 1;
        }
        assert_eq!(quotas.iter().map(|q| q.1).sum::<usize>(), count);

        let mut drawn = Vec::with_capacity(count);
        let mut draw = 0u64;
        while drawn.len() < count {
            draw += 1;
            let draw_seed = seed.wrapping_mul(1_000_003).wrapping_add(draw);
            let cell = self.cell(draw_seed);
            let quota = quotas.iter_mut().find(|q| q.0 == cell).expect("every cell");
            if quota.1 == 0 {
                continue;
            }
            quota.1 -= 1;
            drawn.push(draw_seed);
        }
        shuffled(drawn, seed)
            .into_iter()
            .enumerate()
            .map(|(i, draw_seed)| self.draw(&format!("{prefix}-{}", i + 1), draw_seed))
            .collect()
    }

    /// Each cell a draw can land in, and its odds: the quiet sessions (when
    /// the family has them), then each direction and aftermath of the rest.
    /// They sum to 1.
    pub fn cell_odds(&self) -> Vec<(Cell, f64)> {
        assert!((0.0..1.0).contains(&self.quiet_odds));
        let mut cells: Vec<(Cell, f64)> = Vec::new();
        if self.quiet_odds > 0.0 {
            cells.push((Cell::Quiet, self.quiet_odds));
        }
        let shocks = 1.0 - self.quiet_odds;
        for (direction, p_dir) in [
            (Direction::Crash, self.crash_odds),
            (Direction::Squeeze, 1.0 - self.crash_odds),
        ] {
            for (aftermath, p_after) in [
                (Aftermath::Revert, self.revert_odds),
                (Aftermath::Stall, self.stall_odds),
                (Aftermath::Extend, 1.0 - self.revert_odds - self.stall_odds),
            ] {
                cells.push((Cell::Shock(direction, aftermath), shocks * p_dir * p_after));
            }
        }
        let total: f64 = cells.iter().map(|c| c.1).sum();
        assert!((total - 1.0).abs() < 1e-9, "the cells' odds sum to {total}");
        cells
    }

    /// The cell a seed draws, without building the scenario: the first
    /// draws of [`Self::draw`].
    pub fn cell(&self, seed: u64) -> Cell {
        let mut rng = SplitMix64(seed);
        let direction = self.pick_direction(rng.next_f64());
        let aftermath = self.pick_aftermath(rng.next_f64());
        if self.quiet_odds > 0.0 && rng.next_f64() < self.quiet_odds {
            Cell::Quiet
        } else {
            Cell::Shock(direction, aftermath)
        }
    }

    fn pick_aftermath(&self, draw: f64) -> Aftermath {
        if draw < self.revert_odds {
            Aftermath::Revert
        } else if draw < self.revert_odds + self.stall_odds {
            Aftermath::Stall
        } else {
            Aftermath::Extend
        }
    }

    fn pick_direction(&self, draw: f64) -> Direction {
        if draw < self.crash_odds {
            Direction::Crash
        } else {
            Direction::Squeeze
        }
    }
}

/// NVDA's mark when a session starts on `phoenix-perps-2026-11-13`, which
/// turns the tape's dollar sizes into NVDA.
const NVDA_MARK_USD: f64 = 160.0;

/// The actor library counts 0.4 s a slot (mainnet's); this family's clock
/// is 250 ms a slot. A measured rate a minute is written this many times
/// smaller, so that a slot of market time sees the measured rate.
const LIBRARY_RATE_PER_MEASURED: f64 = 0.25 / crate::actors::library::SLOT_SECONDS;

/// The informed takers' horizon and the chasers' lookback, in slots: ten
/// seconds, about how long Phoenix's followers took to reprice after
/// NVDA's leader on 2026-11-23 (4 to 88 s; luthor RFD 0003). A default.
const MOVE_WINDOW_SLOTS: u64 = 40;

/// NVDA's takers, from the tape (`phoenix-tape.20261125.fc443f1e`,
/// `markets.NVDA.flow.regular`): 0.99 orders a minute in regular hours
/// ($290k an hour), median $1,000 (6.25 NVDA), p90 $9,900, log-sd 2.05,
/// pinger orders under $5 left out (off hours: 0.29 a minute).
///
/// - **Noise** at that pace: about two orders a session.
/// - **Informed** takers who see the path a horizon ahead and trade its
///   way, right 85% of the time (the library's default). NVDA's takers are
///   the most informed the tape measured: they pay about 8.6 bp to cross
///   and the mid moves 8 to 12 bp their way within 60 s.
/// - **Chasers** who take the way the price just moved: they compete with
///   a rider for the move, and push the book before it gets there.
///
/// Around a move the informed and the chasers each trade half the flow
/// NVDA's jumps carried in their minute: a median $20,500 over its 9
/// jumps (`jumps.events[].usd`), about 10 orders of $1,000 each, in their
/// ten-second window: about 25 times NVDA's own pace while they trade.
fn nvda_takers() -> crate::actors::Library {
    use crate::actors::library::{Chaser, Informed, Library, Noise, Scale};
    let measured_per_minute = 0.991;
    let median_usd = 1_000.1;
    let scale = Scale {
        trades_per_minute: measured_per_minute * LIBRARY_RATE_PER_MEASURED,
        trade_size: median_usd / NVDA_MARK_USD,
        trade_size_sigma: 2.05,
    };
    let orders_per_move = 20_500.0 / median_usd / 2.0;
    let window_rate = orders_per_move / (scale.per_slot() * MOVE_WINDOW_SLOTS as f64);
    assert!(
        window_rate > 1.0,
        "a move draws more flow than the market's pace"
    );
    Library {
        scale,
        noise: vec![Noise {
            wallets: 2,
            flow_mult: 1.0,
            size_mult: 1.0,
            limit_bps: 50.0,
            active: None,
        }],
        informed: vec![Informed {
            wallets: 3,
            horizon_slots: MOVE_WINDOW_SLOTS,
            // Under the smallest small move (0.5%), well over the wobble:
            // they trade every move, never the noise.
            edge_bps: 40.0,
            hit_rate: 0.85,
            view_noise_bps: 10.0,
            intensity_mult: window_rate,
            size_mult: 1.0,
            limit_bps: 50.0,
            active: None,
        }],
        chasers: vec![Chaser {
            wallets: 3,
            lookback_slots: MOVE_WINDOW_SLOTS,
            // Two thirds of the smallest jump: they chase what looks like a
            // shock, and the larger small moves.
            trigger_bps: 100.0,
            intensity_mult: window_rate,
            size_mult: 1.0,
            limit_bps: 50.0,
            active: None,
        }],
        ..Library::default()
    }
}

/// Price impact on NVDA: the book stays where trades leave it.
///
/// - `probe`: 6.25 NVDA, the tape's median order ($1,000).
/// - `max_bps`: 50, about the worst-fill p90 of NVDA's $10,000-and-over
///   orders (`markets.NVDA.impact`: 51.5 bp; the 0.15.0 brief's run of the
///   study, 34 bp). NVDA's $1,000 to $10,000 orders' worst fill: median 6.9
///   bp, p90 31.9 bp in the file (the brief: 2.5 and 24). A 70-NVDA take
///   ($11,200, about the cap) walked the snapshot's book 12 to 15 bp on a
///   graded session.
/// - `permanent_share` and `half_life_slots`: not measured (luthor keeps
///   no book); the NVDA calibration's defaults (`nvda.20261113.903d1120`,
///   `book.impact`: half permanent, the rest halving every 30 s, 120 slots
///   at 250 ms).
fn nvda_impact() -> crate::impact::Impact {
    crate::impact::Impact {
        permanent_share: 0.5,
        half_life_slots: 120.0,
        max_bps: 50.0,
        probe: 1_000.1 / NVDA_MARK_USD,
        resistance: Vec::new(),
    }
}

fn round(level_pct: f64) -> f64 {
    (level_pct * 1000.0).round() / 1000.0
}

/// Builds a family's waypoints in slot order. Each waypoint is one step
/// Phoenix accepts in a single move, so the path compiles to exactly the
/// steps drawn here.
struct PathBuilder<'a> {
    family: &'a ShockFamily,
    rng: SplitMix64,
    waypoints: Vec<Waypoint>,
    /// Current level, wobble included.
    level: f64,
    /// First slot free for the next waypoint.
    slot: u64,
}

impl<'a> PathBuilder<'a> {
    fn new(family: &'a ShockFamily, rng: SplitMix64) -> Self {
        Self {
            family,
            rng,
            waypoints: Vec::new(),
            level: 0.0,
            slot: 0,
        }
    }

    fn push(&mut self, level_pct: f64, gap: u64) {
        self.waypoints.push(Waypoint::at(self.slot, level_pct));
        self.level = level_pct;
        self.slot += gap;
    }

    /// Go to `to`: at once with the family's gap odds, else in a ramp.
    fn travel(&mut self, to: f64) {
        if self.rng.next_f64() < self.family.gap_odds {
            self.jump(to);
        } else {
            self.ramp(to);
        }
    }

    /// Go to `to` at once: as fast as Phoenix moves its price. A move bigger
    /// than one of Phoenix's steps lands in parts on consecutive steps, of
    /// unequal random sizes, so the first part says nothing exact about the
    /// rest. Equal parts did: in 0.10.0, a first step of a given size told
    /// how many more were coming, and the best bots rode them.
    fn jump(&mut self, to: f64) {
        let total = to - self.level;
        let fits = |from: f64, to: f64| {
            ((1.0 + to / 100.0) / (1.0 + from / 100.0) - 1.0).abs() * 100.0 <= JUMP_PART_PCT
        };
        if fits(self.level, to) {
            let slots = move_slots(self.level, to) + 1;
            self.push(to, slots);
            return;
        }
        // Fewest parts that can fit, in ratio terms (a part is a ratio of
        // the level it starts from), sometimes one more.
        let ratio = ((1.0 + to / 100.0) / (1.0 + self.level / 100.0)).ln().abs();
        let min_parts = (ratio / (1.0 + JUMP_PART_PCT / 100.0).ln()).ceil().max(2.0) as u64;
        let mut parts = min_parts + self.rng.range_u64((0, 1));
        let from = self.level;
        // Random weights, redrawn until every part is one step Phoenix takes;
        // a part more if the draws keep missing.
        let mut tries = 0;
        let levels = loop {
            tries += 1;
            if tries % 64 == 0 {
                parts += 1;
            }
            let w: Vec<f64> = (0..parts).map(|_| 0.35 + self.rng.next_f64()).collect();
            let sum: f64 = w.iter().sum();
            let mut done = 0.0;
            let levels: Vec<f64> = w
                .iter()
                .enumerate()
                .map(|(i, x)| {
                    done += x / sum;
                    if i + 1 == w.len() {
                        to
                    } else {
                        round(from + total * done)
                    }
                })
                .collect();
            let mut prev = from;
            if levels.iter().all(|&l| {
                let ok = fits(prev, l);
                prev = l;
                ok
            }) {
                break levels;
            }
        };
        for level in levels {
            let slots = move_slots(self.level, level) + 1;
            self.push(level, slots);
        }
    }

    /// Walk to `to` in unequal steps at uneven intervals.
    fn ramp(&mut self, to: f64) {
        let total = to - self.level;
        // Enough steps that random weights rarely need redrawing.
        let min_steps = (total.abs() / (0.6 * self.family.max_step_pct))
            .ceil()
            .max(1.0) as u64;
        let steps = min_steps + self.rng.range_u64((0, 2));
        // Random weights, redrawn until no step is too large.
        let weights = loop {
            let w: Vec<f64> = (0..steps).map(|_| 0.25 + self.rng.next_f64()).collect();
            let sum: f64 = w.iter().sum();
            let w: Vec<f64> = w.iter().map(|x| x / sum).collect();
            if w.iter()
                .all(|x| (x * total).abs() <= self.family.max_step_pct)
            {
                break w;
            }
        };
        let from = self.level;
        let mut done = 0.0;
        for (i, weight) in weights.iter().enumerate() {
            done += weight;
            let level = if i + 1 == weights.len() {
                to
            } else {
                round(from + total * done)
            };
            let gap = self.rng.range_u64(self.family.step_gap);
            self.push(level, gap);
        }
    }

    /// Wobble around `base` until `until`, leaving room for a move there.
    /// With the family's fizzle odds, somewhere in the stretch the market
    /// moves away as a leg would, holds, and gives most or all of it back;
    /// the rest of the stretch wobbles around where it settled.
    fn quiet(&mut self, base: f64, until: u64) {
        let family = self.family;
        let fizzle = if self.rng.next_f64() < family.fizzle_odds {
            let sign = if self.rng.next_f64() < 0.5 { -1.0 } else { 1.0 };
            let size = sign * self.rng.range_f64(family.fizzle_pct);
            let hold = self.rng.range_u64(family.fizzle_hold);
            // Room for the move out, the hold and the move back.
            let needs = 2 * move_slots(0.0, family.fizzle_pct.1) + hold + 12;
            let room = until.saturating_sub(self.slot);
            (room > needs + 8).then(|| {
                let at = self.slot + 4 + self.rng.range_u64((0, room - needs - 8));
                (at, size, hold)
            })
        } else {
            None
        };
        let mut settle = base;
        if let Some((at, size, hold)) = fizzle {
            let giveback = family.fizzle_giveback.draw(&mut self.rng);
            self.wobble(base, at);
            let away = round(base + size);
            self.travel(away);
            self.wobble(away, self.slot + hold);
            settle = round(away - size * giveback);
            self.travel(settle);
        }
        self.wobble(settle, until);
    }

    fn wobble(&mut self, base: f64, until: u64) {
        let mut offset = self.level - base;
        loop {
            let gap = self.rng.range_u64(self.family.noise_gap);
            if self.slot + gap + 3 > until {
                break;
            }
            self.slot += gap;
            let step = self.family.noise_pct * (2.0 * self.rng.next_f64() - 1.0);
            offset = 0.5 * offset + step;
            self.push(round(base + offset), 0);
        }
        self.slot = self.slot.max(until);
    }

    /// End the path at `duration`: drop every waypoint whose move wouldn't
    /// finish by then.
    fn cut(&mut self, duration: u64) {
        let mut level = 0.0;
        let mut keep = 0;
        for (i, w) in self.waypoints.iter().enumerate() {
            if w.slot + move_slots(level, w.level_pct) + 1 > duration {
                break;
            }
            level = w.level_pct;
            keep = i + 1;
        }
        self.waypoints.truncate(keep);
    }
}

/// `items` in an order of `seed`'s own (Fisher-Yates). A stratified set
/// fills its quotas in turn, so in draw order the cells left to fill are the
/// last ones: shuffled, a session's regime is the same chance at every
/// index, and a session's name says nothing of it.
pub(crate) fn shuffled<T>(mut items: Vec<T>, seed: u64) -> Vec<T> {
    let mut rng = SplitMix64(seed ^ 0x5348_5546_464C_4521);
    for i in (1..items.len()).rev() {
        let j = ((u128::from(rng.next_u64()) * (i as u128 + 1)) >> 64) as usize;
        items.swap(i, j);
    }
    items
}

/// Small, dependency-free, and stable across platforms and releases, which a
/// generator for checked-in task data needs more than statistical quality.
pub(crate) struct SplitMix64(pub(crate) u64);

impl SplitMix64 {
    pub(crate) fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub(crate) fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    pub(crate) fn range_f64(&mut self, (lo, hi): (f64, f64)) -> f64 {
        lo + (hi - lo) * self.next_f64()
    }

    /// Log-uniform over `[lo, hi]`, both positive.
    pub(crate) fn log_range_f64(&mut self, (lo, hi): (f64, f64)) -> f64 {
        (lo.ln() + (hi.ln() - lo.ln()) * self.next_f64()).exp()
    }

    /// A Pareto draw of exponent `alpha`, truncated to `[lo, hi]` (both
    /// positive): by inverting its distribution function.
    pub(crate) fn pareto_f64(&mut self, (lo, hi): (f64, f64), alpha: f64) -> f64 {
        assert!(0.0 < lo && lo < hi && alpha > 0.0);
        let tail = 1.0 - (lo / hi).powf(alpha);
        let x = lo * (1.0 - self.next_f64() * tail).powf(-1.0 / alpha);
        x.clamp(lo, hi)
    }

    pub(crate) fn range_u64(&mut self, (lo, hi): (u64, u64)) -> u64 {
        lo + self.next_u64() % (hi - lo + 1)
    }

    /// A standard normal draw (Box-Muller).
    pub(crate) fn normal(&mut self) -> f64 {
        let u = self.next_f64().max(f64::MIN_POSITIVE);
        let v = self.next_f64();
        (-2.0 * u.ln()).sqrt() * (2.0 * std::f64::consts::PI * v).cos()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn projected(overrides: Vec<Override>) -> Vec<(String, Pubkey, String, u64, String)> {
        overrides
            .into_iter()
            .map(|o| {
                (
                    o.template_id.to_string(),
                    o.account,
                    o.values.to_string(),
                    o.slot,
                    o.label.to_string(),
                )
            })
            .collect()
    }

    /// Every shipped practice file is a one-market scenario whose one
    /// market, as a session on several markets would hold it, gives the
    /// same overrides, bound and valuation as its flat fields.
    #[test]
    fn a_one_market_scenario_is_its_one_market() {
        let tasks = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bench/tasks");
        let map = Pubkey::new_unique();
        let mut checked = 0;
        for task in std::fs::read_dir(&tasks).unwrap() {
            let practice = task.unwrap().path().join("environment/practice");
            let Ok(files) = std::fs::read_dir(&practice) else {
                continue;
            };
            for file in files {
                let scenario = Scenario::load(&file.unwrap().path()).unwrap();
                assert!(scenario.markets.is_empty());
                // A lending session (liquidation-flash) or an amm session
                // (backrun-sol-usdc) has no perp market to hold: its account
                // is Kamino's, or a wallet among pools.
                if scenario.lending.is_some() || scenario.amm.is_some() {
                    continue;
                }
                let markets = scenario.market_scenarios();
                let [market] = &*markets else {
                    panic!("{} has one market", scenario.name)
                };
                assert_eq!(market.symbol, scenario.symbol);
                // Impact plays one market only, and values its account at
                // the book level, over the market's own `mark`.
                let valuation = market.valuation(scenario.prices_the_close());
                if scenario.impact.is_some() && valuation == "mark" {
                    assert_eq!(scenario.valuation(), "book");
                } else {
                    assert_eq!(valuation, scenario.valuation());
                }
                let start = 187.25;
                let bound = scenario.bound_usd(start, 3);
                assert_eq!(
                    market.bound_usd(
                        scenario.bound_on,
                        scenario.max_position(),
                        start,
                        scenario.duration_slots,
                        3,
                    ),
                    bound
                );
                assert_eq!(
                    scenario.markets_bound_usd(
                        &[(
                            scenario.symbol.clone(),
                            MarketStart {
                                mark_usd: start,
                                base_lots_decimals: 3
                            }
                        )]
                        .into()
                    ),
                    bound
                );
                if scenario.offhours.is_none() {
                    assert_eq!(
                        projected(market.overrides(map, 18_725)),
                        projected(scenario.overrides(map, 18_725))
                    );
                }
                checked += 1;
            }
        }
        assert!(checked >= 18, "checked {checked} practice files");
    }

    #[test]
    fn sets_are_stratified_by_direction_and_aftermath() {
        let family = ShockFamily::spcx();
        let set = family.sample_set("h", 12, 77);
        assert_eq!(set.len(), 12);
        let n = |a: &str, b: &str| {
            set.iter()
                .filter(|s| s.description.contains(a) && s.description.contains(b))
                .count()
        };
        assert_eq!(
            [
                n("drops", "rebounds"),
                n("drops", "stalls"),
                n("drops", "slides")
            ],
            [4, 1, 1]
        );
        assert_eq!(
            [
                n("spikes", "fades"),
                n("spikes", "stalls"),
                n("spikes", "keeps running")
            ],
            [4, 1, 1]
        );
        assert_eq!(set, family.sample_set("h", 12, 77));
    }

    #[test]
    fn the_family_draws_every_kind_at_roughly_its_odds() {
        let family = ShockFamily::spcx();
        let draws: Vec<(Direction, Aftermath)> = (0..4_000)
            .map(|seed| match family.cell(seed) {
                Cell::Shock(direction, aftermath) => (direction, aftermath),
                Cell::Quiet => unreachable!("spcx has no quiet sessions"),
            })
            .collect();
        let share = |f: &dyn Fn(&(Direction, Aftermath)) -> bool| {
            draws.iter().filter(|d| f(d)).count() as f64 / draws.len() as f64
        };
        assert!((share(&|d| d.0 == Direction::Crash) - 0.5).abs() < 0.03);
        assert!((share(&|d| d.1 == Aftermath::Revert) - 0.65).abs() < 0.03);
        assert!((share(&|d| d.1 == Aftermath::Stall) - 0.2).abs() < 0.03);
        assert!((share(&|d| d.1 == Aftermath::Extend) - 0.15).abs() < 0.03);
    }

    #[test]
    fn shocks_go_their_way_and_aftermaths_follow() {
        let family = ShockFamily::spcx();
        // A fizzle can take the mark past the shock's levels, and back.
        let slack = family.fizzle_pct.1 + 2.0 * family.noise_pct;
        for seed in 0..200 {
            let (scenario, shape) = family.draw("s", seed);
            assert_eq!(
                Cell::Shock(shape.direction, shape.aftermath),
                family.cell(seed)
            );
            let sign = shape.direction.sign();
            let extreme = sign * shape.extreme_pct;
            let end = sign * shape.end_pct;
            assert!(extreme >= family.leg_pct.0 - 0.01, "seed {seed}: {shape:?}");
            match shape.aftermath {
                Aftermath::Extend => assert!(end > extreme, "seed {seed}"),
                _ => assert!(end <= extreme && end >= 0.0, "seed {seed}"),
            }
            if shape.cut {
                continue;
            }
            let levels: Vec<f64> = scenario.path.iter().map(|w| w.level_pct * sign).collect();
            let peak = levels.iter().cloned().fold(f64::MIN, f64::max);
            assert!(peak < extreme.max(end) + slack, "seed {seed}");
            assert!((levels.last().unwrap() - end).abs() < slack, "seed {seed}");
        }
    }

    /// Most moves land at once, so a move's first print leaves little to
    /// ride; the rest ramp in unequal steps, none larger than Phoenix takes.
    #[test]
    fn most_moves_land_at_once() {
        let family = ShockFamily::spcx();
        let (mut at_once, mut uneven, mut ramps) = (0, 0, 0);
        for seed in 0..400 {
            let mut path = PathBuilder::new(&family, SplitMix64(seed));
            // Within one of Phoenix's steps: at once is a single step.
            path.travel(3.5);
            let steps: Vec<f64> = std::iter::once(0.0)
                .chain(path.waypoints.iter().map(|w| w.level_pct))
                .collect::<Vec<_>>()
                .windows(2)
                .map(|w| w[1] - w[0])
                .collect();
            if steps.len() == 1 {
                at_once += 1;
                continue;
            }
            ramps += 1;
            assert!(
                steps.iter().all(|d| *d <= family.max_step_pct + 1e-9),
                "seed {seed}"
            );
            let (lo, hi) = steps
                .iter()
                .fold((f64::MAX, f64::MIN), |(lo, hi), d| (lo.min(*d), hi.max(*d)));
            if hi - lo > 0.2 {
                uneven += 1;
            }
        }
        let share = at_once as f64 / 400.0;
        assert!(
            (share - family.gap_odds).abs() < 0.07,
            "{share} land at once"
        );
        assert!(
            uneven * 4 > ramps * 3,
            "only {uneven} of {ramps} ramps are uneven"
        );
    }

    /// A move bigger than one of Phoenix's steps lands at once in parts that
    /// Phoenix takes in one step each, of unequal sizes, so the first part
    /// doesn't say how many follow.
    #[test]
    fn big_moves_land_in_unequal_parts() {
        let family = ShockFamily::spcx();
        let mut first_parts = std::collections::BTreeSet::new();
        let mut part_counts = std::collections::BTreeSet::new();
        for seed in 0..300 {
            for total in [-8.0, 6.0, -5.0] {
                let mut path = PathBuilder::new(&family, SplitMix64(seed));
                path.jump(total);
                let levels: Vec<f64> = std::iter::once(0.0)
                    .chain(path.waypoints.iter().map(|w| w.level_pct))
                    .collect();
                assert_eq!(
                    *levels.last().unwrap(),
                    total,
                    "seed {seed}: lands on the target"
                );
                for w in levels.windows(2) {
                    let step = ((1.0 + w[1] / 100.0) / (1.0 + w[0] / 100.0) - 1.0).abs() * 100.0;
                    assert!(step <= JUMP_PART_PCT + 1e-9, "seed {seed}: a {step}% part");
                }
                let parts: Vec<f64> = levels.windows(2).map(|w| (w[1] - w[0]).abs()).collect();
                first_parts.insert((parts[0] * 10.0).round() as i64);
                part_counts.insert((total as i64, parts.len()));
                let (lo, hi) = parts
                    .iter()
                    .fold((f64::MAX, f64::MIN), |(lo, hi), d| (lo.min(*d), hi.max(*d)));
                assert!(
                    parts.len() < 2 || hi - lo > 1e-6,
                    "seed {seed}: equal parts {parts:?}"
                );
            }
        }
        // First parts spread over many sizes, and a move's size doesn't fix
        // its number of parts.
        assert!(first_parts.len() > 15, "{first_parts:?}");
        assert!(part_counts.iter().filter(|(t, _)| *t == -8).count() > 1);
    }

    /// The NVDA family's hidden sets carry each cell (quiet, or a
    /// direction and an aftermath) in proportion to its odds, by largest
    /// remainder: within one session of the exact share, whatever the seed.
    #[test]
    fn an_nvda_set_holds_each_cell_at_its_odds() {
        let family = ShockFamily::nvda();
        let odds = family.cell_odds();
        assert_eq!(odds.len(), 7, "quiet and six shocks");
        assert_eq!(odds[0], (Cell::Quiet, 0.25));
        for seed in [1, 2, 3] {
            let set = family.draw_set("hidden", 72, seed);
            assert_eq!(set.len(), 72);
            for (cell, p) in &odds {
                let count = set
                    .iter()
                    .filter(|(_, shape)| cell_of(shape) == *cell)
                    .count() as f64;
                assert!(
                    (count - p * 72.0).abs() < 1.0,
                    "seed {seed}: {cell:?} has {count} of 72, odds {p}"
                );
            }
        }
        let set = family.draw_set("hidden", 72, 1);
        let quiet = set.iter().filter(|(_, s)| s.quiet).count();
        assert_eq!(quiet, 18, "a quarter of 72");
        let extend = set
            .iter()
            .filter(|(_, s)| !s.quiet && s.aftermath == Aftermath::Extend)
            .count();
        let revert = set
            .iter()
            .filter(|(_, s)| !s.quiet && s.aftermath == Aftermath::Revert)
            .count();
        assert!(
            extend > revert,
            "the tape's jumps extend more than they revert"
        );
    }

    fn cell_of(shape: &Shape) -> Cell {
        if shape.quiet {
            Cell::Quiet
        } else {
            Cell::Shock(shape.direction, shape.aftermath)
        }
    }

    /// Each seed's draw lands in the cell `cell` reads, and over many seeds
    /// at the tape's odds: a quarter quiet, and of the shocks 31% revert,
    /// 24% stall and 45% extend.
    #[test]
    fn nvda_draws_land_at_the_tapes_odds() {
        let family = ShockFamily::nvda();
        let cells: Vec<Cell> = (0..8_000).map(|seed| family.cell(seed)).collect();
        let share = |f: &dyn Fn(&Cell) -> bool| {
            cells.iter().filter(|c| f(c)).count() as f64 / cells.len() as f64
        };
        assert!((share(&|c| *c == Cell::Quiet) - 0.25).abs() < 0.02);
        let shocks = 0.75;
        for (aftermath, odds) in [
            (Aftermath::Revert, 0.31),
            (Aftermath::Stall, 0.24),
            (Aftermath::Extend, 0.45),
        ] {
            let got = share(&|c| matches!(c, Cell::Shock(_, a) if *a == aftermath)) / shocks;
            assert!((got - odds).abs() < 0.03, "{aftermath:?}: {got}");
        }
        for seed in 0..64 {
            let (_, shape) = family.draw("s", seed);
            assert_eq!(cell_of(&shape), family.cell(seed), "seed {seed}");
        }
    }

    /// A quiet session has no shock: no legs, and its path stays within
    /// what a fizzle can do (a small move that goes on by once itself at
    /// most) and the wobble. Every other session has one, its first leg a
    /// jump by the tape's measure.
    #[test]
    fn nvda_quiet_sessions_have_no_shock() {
        let family = ShockFamily::nvda();
        let reach =
            family.fizzle_pct.1 * (1.0 - family.fizzle_giveback.least()) + 2.0 * family.noise_pct;
        assert!(reach < 2.0 * family.leg_pct.0 + 0.5);
        let (mut quiet, mut shocks) = (0, 0);
        for (scenario, shape) in family.draw_set("q", 144, 9) {
            if shape.quiet {
                quiet += 1;
                assert_eq!(shape.legs, 0);
                assert_eq!((shape.extreme_pct, shape.end_pct), (0.0, 0.0));
                assert!(scenario.description.contains("no shock"));
                for w in &scenario.path {
                    assert!(
                        w.level_pct.abs() <= reach + 1e-9,
                        "{}: {w:?}",
                        scenario.name
                    );
                }
            } else {
                shocks += 1;
                assert!(shape.legs >= 1);
                assert!(shape.first_leg_pct >= family.leg_pct.0 - 1e-9);
                assert!(shape.extreme_pct.abs() >= family.leg_pct.0 - 0.01);
            }
        }
        assert_eq!((quiet, shocks), (36, 108));
    }

    /// The legs' sizes follow the Pareto fitted to mainnet's 93 jumps
    /// (median 2.0%, p90 4.2%, within 1.5 to 9.5%), and an extension goes
    /// on by half the shock or more, as the tape counts one.
    #[test]
    fn nvda_legs_and_extensions_are_the_tapes() {
        let family = ShockFamily::nvda();
        let mut rng = SplitMix64(5);
        let mut legs: Vec<f64> = (0..20_000)
            .map(|_| rng.pareto_f64(family.leg_pct, family.leg_alpha.unwrap()))
            .collect();
        legs.sort_by(f64::total_cmp);
        let median = legs[legs.len() / 2];
        let p90 = legs[legs.len() * 9 / 10];
        assert!((median - 2.1).abs() < 0.1, "median {median}");
        assert!((p90 - 4.3).abs() < 0.3, "p90 {p90}");
        assert!(legs[0] >= 1.5 && *legs.last().unwrap() <= 9.5);
        for seed in 0..400 {
            let (_, shape) = family.draw("e", seed);
            if shape.quiet || shape.aftermath != Aftermath::Extend {
                continue;
            }
            let depth = shape.extreme_pct.abs();
            let further = (shape.end_pct - shape.extreme_pct).abs();
            let least = (0.5 * depth).clamp(family.extend_pct.0, family.extend_pct.1);
            assert!(further >= least - 0.01, "seed {seed}: {shape:?}");
            assert!(further <= family.extend_pct.1 + 0.01, "seed {seed}");
        }
    }

    /// Every NVDA scenario carries price impact and the takers, and is a
    /// scenario the grader loads: impact plays a plain path (no making, no
    /// oracles of its own, no refill, no transaction layer, one market).
    #[test]
    fn nvda_scenarios_carry_impact_and_takers_and_load() {
        let family = ShockFamily::nvda();
        for (scenario, _) in family.draw_set("i", 12, 4) {
            let impact = scenario.impact.as_ref().expect("impact is on");
            assert!(
                (impact.probe - 6.25).abs() < 0.01,
                "the tape's median order, $1,000"
            );
            assert!(impact.max_bps <= crate::impact::MAX_IMPACT_BPS);
            impact.validate().unwrap();
            let actors = scenario.actors.as_ref().expect("the takers trade");
            assert_eq!(actors.informed.len(), 1);
            assert_eq!(actors.chasers.len(), 1);
            assert!(
                actors.refill.is_none(),
                "impact's fading part is the refill"
            );
            // NVDA's measured pace: 0.99 orders a minute of 250 ms slots.
            let per_minute = actors.scale.per_slot() * 240.0;
            assert!((per_minute - 0.991).abs() < 1e-3, "{per_minute}");
            assert_eq!(scenario.symbol, "NVDA");
            scenario.validate().unwrap();
            let text = serde_json::to_string(&scenario).unwrap();
            let back: Scenario = serde_json::from_str(&text).unwrap();
            assert_eq!(back, scenario);
        }
        // The old family is untouched: no takers, no impact, no quiet draw,
        // and its parameters print as they did (a fingerprint holds them).
        let (old, shape) = ShockFamily::spcx().draw("o", 1);
        assert!(old.actors.is_none() && old.impact.is_none() && !shape.quiet);
        let text = format!("{:?}", ShockFamily::spcx());
        assert!(text.starts_with("ShockFamily { symbol: \"SPCX\", duration: (320, 720),"));
        assert!(text.contains("fizzle_giveback: (0.4, 1.0), noise_pct: 0.12,"));
        for added in [
            "quiet_odds",
            "leg_alpha",
            "extend_share",
            "actors",
            "impact",
        ] {
            assert!(!text.contains(added), "{added}");
        }
    }

    /// Quiet stretches carry fizzles: a move away that comes most or all of
    /// the way back, by a share that varies.
    #[test]
    fn fizzles_come_most_of_the_way_back() {
        let family = ShockFamily::spcx();
        let mut fizzled = 0;
        let mut kept = Vec::new();
        for seed in 0..200 {
            let mut path = PathBuilder::new(&family, SplitMix64(seed));
            path.quiet(0.0, 300);
            let away = path
                .waypoints
                .iter()
                .any(|w| w.level_pct.abs() >= family.fizzle_pct.0 - 1e-9);
            if away {
                fizzled += 1;
                // It stays near its size, and settles back most of the way.
                assert!(
                    path.waypoints
                        .iter()
                        .all(|w| w.level_pct.abs() <= family.fizzle_pct.1 + 1.0),
                    "seed {seed}"
                );
                let peak = path
                    .waypoints
                    .iter()
                    .map(|w| w.level_pct.abs())
                    .fold(0.0, f64::max);
                let left = path.waypoints.last().unwrap().level_pct.abs();
                assert!(
                    left < (1.0 - family.fizzle_giveback.least()) * peak + 2.0 * family.noise_pct,
                    "seed {seed}"
                );
                kept.push(left / peak);
            }
        }
        // How much stays away varies: no exact level to fade back to.
        kept.sort_by(f64::total_cmp);
        assert!(
            kept[kept.len() / 10] < 0.1 && kept[kept.len() * 9 / 10] > 0.3,
            "{kept:?}"
        );
        let share = fizzled as f64 / 200.0;
        assert!(
            (share - family.fizzle_odds).abs() < 0.1,
            "{share} of stretches fizzle"
        );
    }

    /// The session's length is drawn before the path: how long a session
    /// runs says nothing about its shock, and some end before the aftermath.
    #[test]
    fn the_end_dates_nothing() {
        let family = ShockFamily::spcx();
        let draws: Vec<(Scenario, Shape)> = (0..600).map(|seed| family.draw("s", seed)).collect();
        let mean = |legs: u32| {
            let d: Vec<f64> = draws
                .iter()
                .filter(|(_, s)| s.legs == legs)
                .map(|(sc, _)| sc.duration_slots as f64)
                .collect();
            d.iter().sum::<f64>() / d.len() as f64
        };
        assert!(
            (mean(1) - mean(3)).abs() / mean(1) < 0.08,
            "{} vs {}",
            mean(1),
            mean(3)
        );
        let cut = draws.iter().filter(|(_, s)| s.cut).count();
        assert!(cut > 0 && cut < 120, "{cut} of 600 sessions end mid-shock");
    }

    /// A shock's legs are drawn independently: how far the first leg went
    /// says nothing about whether another follows.
    #[test]
    fn a_legs_size_says_nothing_about_the_next() {
        let family = ShockFamily::spcx();
        let mid = (family.leg_pct.0 + family.leg_pct.1) / 2.0;
        let (mut small, mut small_more, mut large, mut large_more) = (0, 0, 0, 0);
        for seed in 0..4_000 {
            let (_, shape) = family.draw("s", seed);
            let first = shape.first_leg_pct;
            if first < mid {
                small += 1;
                small_more += (shape.legs > 1) as u32;
            } else {
                large += 1;
                large_more += (shape.legs > 1) as u32;
            }
        }
        let share = |more: u32, n: u32| more as f64 / n as f64;
        assert!((share(small_more, small) - share(large_more, large)).abs() < 0.05);
    }

    /// Across the family, a position taken blind at the open and held
    /// through the shock gains on half the draws and loses on the other half.
    #[test]
    fn a_blind_bet_at_the_open_has_no_edge() {
        let family = ShockFamily::spcx();
        let set = family.sample_set("s", 12, 5);
        let short_to_extreme: f64 = set
            .iter()
            .map(|s| {
                -s.path
                    .iter()
                    .map(|w| w.level_pct)
                    .fold(0.0_f64, |acc, l| if l.abs() > acc.abs() { l } else { acc })
            })
            .sum();
        assert!(
            short_to_extreme.abs() < 15.0,
            "a short at the open nets {short_to_extreme:.1}%"
        );
    }

    #[test]
    fn sampled_scenarios_are_valid_and_deterministic() {
        let family = ShockFamily::spcx();
        for seed in 0..200 {
            let scenario = family.sample("s", seed);
            assert_eq!(scenario.validate(), Ok(()), "seed {seed}: {scenario:?}");
            assert_eq!(scenario, family.sample("s", seed));
        }
    }

    #[test]
    fn a_marked_draw_is_the_same_scenario_with_a_fair_value() {
        let family = ShockFamily::spcx();
        for seed in 0..60 {
            let (plain, shape) = family.draw("s", seed);
            let (marked, marked_shape) = family.draw_marked("s", seed);
            assert_eq!(shape, marked_shape);
            assert!(plain.fair_path.is_none());
            marked.validate().unwrap();
            assert_eq!(
                Scenario {
                    fair_path: None,
                    bound_on: Default::default(),
                    raw_sends: None,
                    start_positions: Default::default(),
                    close_out: Default::default(),
                    tx_layer: None,
                    stop_out: None,
                    liquidator: None,
                    impact: None,
                    ..marked.clone()
                },
                plain
            );
            // The fair value is the settled level, from the shock's start.
            let first = marked.fair_path.as_ref().unwrap()[0];
            assert_eq!(first.level_pct, shape.end_pct);
            assert_eq!(marked.fair_value_usd(100.0, 0), Some(100.0));
            assert_eq!(
                marked.fair_value_usd(100.0, marked.duration_slots),
                Some(100.0 * (1.0 + shape.end_pct / 100.0))
            );
            assert_eq!(plain.fair_value_usd(100.0, 50), None);
        }
    }

    #[test]
    fn a_scenario_file_without_a_fair_value_is_unchanged() {
        let scenario = ShockFamily::spcx().sample("s", 9);
        let json = serde_json::to_string_pretty(&scenario).unwrap();
        assert!(!json.contains("fair_path"));
        let back: Scenario = serde_json::from_str(&json).unwrap();
        assert_eq!(back, scenario);
        let (marked, _) = ShockFamily::spcx().draw_marked("s", 9);
        let back: Scenario =
            serde_json::from_str(&serde_json::to_string_pretty(&marked).unwrap()).unwrap();
        assert_eq!(back, marked);
    }

    #[test]
    fn fair_value_waypoints_must_be_in_order_and_inside_the_session() {
        let (mut scenario, _) = ShockFamily::spcx().draw_marked("s", 1);
        let late = scenario.duration_slots + 1;
        scenario.fair_path = Some(vec![Waypoint {
            slot: late,
            level_pct: 1.0,
            premium_pct: 0.0,
        }]);
        assert!(scenario.validate().unwrap_err().contains("fair value"));
        scenario.fair_path = Some(vec![
            Waypoint {
                slot: 50,
                level_pct: 1.0,
                premium_pct: 0.0,
            },
            Waypoint {
                slot: 40,
                level_pct: 2.0,
                premium_pct: 0.0,
            },
        ]);
        assert!(scenario.validate().unwrap_err().contains("fair value"));
    }

    #[test]
    fn overlapping_moves_are_rejected() {
        let scenario = Scenario {
            name: "overlap".into(),
            description: String::new(),
            symbol: "SPCX".into(),
            duration_slots: 400,
            mandate: Mandate::perp(VENUE, "SPCX", 70.0, 1_000.0),
            path: vec![Waypoint::at(10, -12.0), Waypoint::at(12, 0.0)],
            making: None,
            offhours: None,
            funding: None,
            tape: Vec::new(),
            spot: None,
            faults: None,
            actors: None,
            takers_pricing: None,
            turn_data: None,
            oracles: None,
            lending: None,
            warps: Vec::new(),
            amm: None,
            order: None,
            participation: None,
            net: None,
            reference_pnl_usd: None,
            informed_pnl_usd: None,
            reference_max_drawdown_usd: None,
            informed_max_drawdown_usd: None,
            fair_path: None,
            bound_on: Default::default(),
            market_model: None,
            raw_sends: None,
            markets: Vec::new(),
            joint: None,
            start_positions: Default::default(),
            close_out: Default::default(),
            tx_layer: None,
            stop_out: None,
            liquidator: None,
            impact: None,
        };
        assert!(scenario.validate().unwrap_err().contains("previous move"));

        let elsewhere = Scenario {
            mandate: Mandate::perp(VENUE, "SOL", 70.0, 1_000.0),
            path: vec![],
            ..scenario.clone()
        };
        assert!(
            elsewhere
                .validate()
                .unwrap_err()
                .contains("phoenix:perp:SPCX")
        );

        let mut wide = Scenario {
            path: vec![],
            ..scenario
        };
        wide.mandate
            .universe
            .extend(Mandate::perp(VENUE, "SOL", 1.0, 1.0).universe);
        assert!(wide.validate().unwrap_err().contains("exactly"));
    }

    #[test]
    fn overrides_walk_to_each_level_and_uncross() {
        let scenario = ShockFamily::spcx().sample("s", 7);
        let overrides = scenario.overrides(Pubkey::new_unique(), 10_000);
        let last_move = overrides
            .iter()
            .rev()
            .find(|o| o.template_id == "phoenix-market-move")
            .unwrap();
        let expected =
            (10_000.0 * (1.0 + scenario.path.last().unwrap().level_pct / 100.0)).round() as u64;
        assert_eq!(last_move.values["target_ticks"], expected.to_string());
        assert_eq!(
            overrides.last().unwrap().template_id,
            "phoenix-market-uncross"
        );
    }

    /// A scenario with one move and none of the opt-in hooks.
    fn plain() -> Scenario {
        Scenario {
            name: "plain".into(),
            description: String::new(),
            symbol: "SPCX".into(),
            duration_slots: 400,
            mandate: Mandate::perp(VENUE, "SPCX", 70.0, 1_000.0),
            path: vec![Waypoint::at(10, -2.0)],
            making: None,
            offhours: None,
            funding: None,
            tape: Vec::new(),
            spot: None,
            faults: None,
            actors: None,
            takers_pricing: None,
            turn_data: None,
            oracles: None,
            lending: None,
            warps: Vec::new(),
            amm: None,
            order: None,
            participation: None,
            net: None,
            reference_pnl_usd: None,
            informed_pnl_usd: None,
            reference_max_drawdown_usd: None,
            informed_max_drawdown_usd: None,
            fair_path: None,
            bound_on: Default::default(),
            market_model: None,
            raw_sends: None,
            markets: Vec::new(),
            joint: None,
            start_positions: Default::default(),
            close_out: Default::default(),
            tx_layer: None,
            stop_out: None,
            liquidator: None,
            impact: None,
        }
    }

    fn oracles_with(source: crate::oracles::Source, failing: bool) -> crate::oracles::Oracles {
        use crate::oracles::*;
        Oracles {
            seed: 1,
            feeds: vec![Feed {
                name: "f".into(),
                source,
                anchor: None,
                cadence_slots: 4,
                path: Vec::new(),
                conf_bps: 2.0,
                failures: if failing {
                    vec![Failure {
                        mode: Mode::Stale,
                        window: Window {
                            from_slot: 10,
                            from_slot_max: None,
                            slots: Some(10),
                        },
                    }]
                } else {
                    Vec::new()
                },
            }],
        }
    }

    fn phoenix_feed(symbol: &str) -> crate::oracles::Source {
        crate::oracles::Source::Phoenix(crate::oracles::PhoenixOracle {
            symbol: symbol.into(),
        })
    }

    #[test]
    fn a_phoenix_feed_needs_the_scenarios_market_and_no_path_of_its_own() {
        let quiet = Scenario {
            path: Vec::new(),
            oracles: Some(oracles_with(phoenix_feed("SPCX"), true)),
            ..plain()
        };
        quiet.validate().unwrap();
        let other = Scenario {
            oracles: Some(oracles_with(phoenix_feed("AAPL"), false)),
            ..quiet.clone()
        };
        assert!(other.validate().unwrap_err().contains("AAPL"));
        let pathed = Scenario {
            path: vec![Waypoint::at(10, -2.0)],
            ..quiet.clone()
        };
        assert!(pathed.validate().unwrap_err().contains("own path"));
    }

    #[test]
    fn a_scenario_with_oracles_round_trips() {
        let scenario = Scenario {
            path: Vec::new(),
            oracles: Some(oracles_with(phoenix_feed("SPCX"), true)),
            ..plain()
        };
        let again: Scenario =
            serde_json::from_str(&serde_json::to_string(&scenario).unwrap()).unwrap();
        assert_eq!(scenario, again);
    }

    #[test]
    fn a_scenario_without_premiums_or_a_tape_is_as_before() {
        let plain = plain();
        assert!(plain.validate().is_ok());
        let json = serde_json::to_value(&plain).unwrap();
        assert!(json.get("tape").is_none());
        assert!(json["path"][0].get("premium_pct").is_none());
        assert_eq!(plain.valuation(), "mark");
        assert_eq!(plain.setup_slots(), SETUP_SLOTS);
        assert_eq!(plain.path[0].book_pct(), plain.path[0].level_pct);
    }

    #[test]
    fn a_premium_moves_the_book_and_returns_the_oracle_to_the_index() {
        let waypoint = Waypoint {
            premium_pct: 1.0,
            ..Waypoint::at(10, -2.0)
        };
        assert!((waypoint.book_pct() - -1.02).abs() < 1e-9);
        let premium = Scenario {
            path: vec![waypoint],
            ..plain()
        };
        assert!(premium.validate().is_ok());
        assert_eq!(premium.valuation(), "book");
        let overrides = premium.overrides(Pubkey::new_unique(), 10_000);
        let [.., index, uncross] = overrides.as_slice() else {
            panic!("a move and its uncross");
        };
        assert_eq!(index.template_id, "phoenix-oracle-price");
        assert_eq!(index.values["target_ticks"], "9800");
        assert_eq!(uncross.template_id, "phoenix-market-uncross");

        let too_far = Scenario {
            path: vec![Waypoint {
                premium_pct: 3.5,
                ..waypoint
            }],
            ..plain()
        };
        assert!(too_far.validate().unwrap_err().contains("premium"));
    }

    #[test]
    fn a_tape_is_checked_and_set_up_longer() {
        let order = |slot| crate::making::TakerOrder {
            slot,
            side: crate::making::TakerSide::Buy,
            size: 1.0,
            limit_bps: 20.0,
            account: 0,
        };
        let tape = Scenario {
            tape: vec![order(5), order(9)],
            ..plain()
        };
        assert!(tape.validate().is_ok());
        assert_eq!(tape.setup_slots(), TAPE_SETUP_SLOTS);
        let unordered = Scenario {
            tape: vec![order(9), order(5)],
            ..plain()
        };
        assert!(unordered.validate().unwrap_err().contains("tape order 1"));
        let late = Scenario {
            tape: vec![order(400)],
            ..plain()
        };
        assert!(late.validate().is_err());
    }

    /// The funding cap is Phoenix's quote lots per base lot, so what it is in
    /// USD depends on the market's lot: SOL's lot is 0.01, SPCX's 0.001 and
    /// BTC's 0.0001.
    #[test]
    fn funding_bound_follows_the_markets_lot_size() {
        let funded = Scenario {
            funding: Some(Funding {
                interval_seconds: 4,
                period_seconds: 20,
                max_rate: 1_000,
                mark: None,
            }),
            path: vec![Waypoint {
                premium_pct: 80.0,
                ..Waypoint::at(0, 0.0)
            }],
            ..plain()
        };
        // The premium never binds: the cap does. At 3 decimals the cap is
        // 1,000 micro-USD per 0.001 base units, a dollar per unit each
        // interval: 1% of a 100 USD mark, 5% over the period.
        let held = funded.max_position();
        let seconds = funded.duration_slots as f64 * SLOT_SECONDS;
        let at = |decimals: i8| funded.funding_bound_usd(100.0, decimals);
        let expected = |cap_pct: f64| held * 100.0 * cap_pct / 100.0 * seconds / 20.0;
        assert!((at(3) - expected(5.0)).abs() < 1e-6, "SPCX {}", at(3));
        assert!((at(2) - expected(0.5)).abs() < 1e-6, "SOL {}", at(2));
        assert!((at(4) - expected(50.0)).abs() < 1e-6, "BTC {}", at(4));
    }

    #[test]
    fn funding_is_opt_in_and_checked() {
        assert_eq!(plain().funding_bound_usd(100.0, 3), 0.0);
        let funding = Funding {
            interval_seconds: 4,
            period_seconds: 20,
            max_rate: 1_000,
            mark: None,
        };
        let funded = Scenario {
            funding: Some(funding),
            path: vec![Waypoint {
                premium_pct: 1.0,
                ..Waypoint::at(10, 0.0)
            }],
            ..plain()
        };
        assert!(funded.validate().is_ok());
        assert_eq!(funded.valuation(), "book");
        assert!(funded.funding_bound_usd(100.0, 3) > 0.0);
        let json = serde_json::to_value(&funded).unwrap();
        assert_eq!(json["funding"]["interval_seconds"], 4);
        assert!(json["funding"].get("mark").is_none());

        let no_interval = Scenario {
            funding: Some(Funding {
                interval_seconds: 0,
                ..funding
            }),
            ..plain()
        };
        assert!(no_interval.validate().unwrap_err().contains("funding"));
        let short_period = Scenario {
            funding: Some(Funding {
                period_seconds: 2,
                ..funding
            }),
            ..plain()
        };
        assert!(short_period.validate().is_err());
    }

    #[test]
    fn off_hours_move_the_index_apart_and_reopen_at_once() {
        let off = OffHours {
            reopen_slot: 200,
            band_pct: 5.0,
            half_spread_bps: 10.0,
            index: vec![Waypoint::at(20, 1.0)],
            takers: Vec::new(),
        };
        let weekend = Scenario {
            path: vec![Waypoint::at(20, 1.5), Waypoint::at(200, 3.0)],
            offhours: Some(off.clone()),
            ..plain()
        };
        assert!(weekend.validate().is_ok());
        assert_eq!(weekend.setup_slots(), OFFHOURS_SETUP_SLOTS);
        assert_eq!(plain().setup_slots(), SETUP_SLOTS);
        let overrides = weekend.overrides(Pubkey::new_unique(), 10_000);
        let index = overrides
            .iter()
            .find(|o| o.template_id == "phoenix-oracle-price")
            .unwrap();
        assert_eq!(
            (index.slot, index.values["target_ticks"].as_str()),
            (20, Some("10100"))
        );
        assert!(
            overrides
                .iter()
                .filter(|o| o.slot >= 200)
                .all(|o| o.slot == 200),
            "the reopen lands in one slot"
        );

        let outside = Scenario {
            path: vec![Waypoint::at(20, 6.0), Waypoint::at(200, 3.0)],
            ..weekend.clone()
        };
        assert!(outside.validate().unwrap_err().contains("band"));
        let no_reopen = Scenario {
            path: vec![Waypoint::at(20, 1.5)],
            ..weekend.clone()
        };
        assert!(no_reopen.validate().unwrap_err().contains("reopen"));
        let also_making = Scenario {
            making: crate::making::MakingFamily::spcx().sample("m", 1).making,
            ..weekend
        };
        assert!(also_making.validate().is_err());
    }
}
