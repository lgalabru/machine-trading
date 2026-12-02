//! Scenario v2: a scenario file as independent sections.
//!
//! v1 is one flat [`Scenario`] whose kind-specific parts (making, offhours,
//! tape, spot, ...) are entangled: which of them may sit together is decided
//! by the code that branches on them. v2 groups the same facts by what they
//! describe, and each section checks only itself:
//!
//! | section        | holds                                                        |
//! |----------------|--------------------------------------------------------------|
//! | `assets`       | the traded symbol, a spot wallet's starting balances         |
//! | `venues`       | the perp venue's funding, the spot markets and their data, the lending markets and the pools beside them |
//! | `market_model` | the price path, the fair value, a closed period, the calibration record, the clock's jumps |
//! | `oracles`      | the prices venues read, driven and failed on purpose         |
//! | `actors`       | the competing maker, the grader's taker flow, the actor library |
//! | `faults`       | execution faults on the bot's sends and reads                |
//! | `tx`           | the transaction layer: fees and blocks, raw sends            |
//! | `mandate`      | what the bot may trade and its limits                        |
//! | `order`        | a quantity the bot has to trade by the end                   |
//! | `scoring`      | the reference, the bound, charges, net scoring, stop-outs    |
//!
//! A new capability adds a section (or a field to the one it belongs to)
//! with its own `validate`; the rules that tie sections together are listed
//! at the end of [`ScenarioV2::validate`], one function each.
//!
//! A file says which version it is in `schema`; without it, it is v1. Both
//! load into the same in-memory [`Scenario`], which the session still
//! consumes, and v1 converts to v2 and back without loss. `Scenario::save`
//! writes v2.

use std::collections::BTreeMap;

use mtx_core::{
    Side,
    mandate::{Mandate, MarketKind, MarketRef},
};
use serde::{Deserialize, Serialize};

use crate::{
    faults::Faults,
    lending::{Lending, Warp},
    making::{Competition, Making, TAKER_ACCOUNTS, TakerOrder},
    offhours::OffHours,
    orders::{CloseOut, ExecutionOrder, NetScoring, Participation},
    phoenix::SLOTS_BETWEEN_STEPS,
    scenario::{
        BoundOn, Funding, JointDraw, MAX_PREMIUM_PCT, MIN_LEVEL_PCT, MarketScenario, RawSends,
        Scenario, StopOut, StopRule, VENUE, Waypoint, move_slots,
    },
    spot::{MAX_DEPTH_LEVELS, SYMBOL, Spot, TurnData, VENUES},
    txlayer::TxLayer,
};

/// How far, in percent of the start mark, a net-scored session's fair path may
/// end from its level: the drift is taken on one and the value on the other.
const NET_CLOSE_TOLERANCE_PCT: f64 = 0.01;

/// The schema version this module reads and writes.
pub const SCHEMA: u32 = 2;

/// What a lending scenario refuses beside its markets, in both versions.
const AMM_ALONE: &str = "amm: an amm scenario trades its pools from its own wallet, valued on \
     its path, and has no fair path, warps, other actors, oracles, order, faults or spot scoring";
const LENDING_ALONE: &str = "lending: a lending scenario moves prices through its oracles only, \
     and has no path, market making, tape, order or spot scoring";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ScenarioV2 {
    /// Always [`SCHEMA`].
    pub schema: u32,
    pub name: String,
    pub description: String,
    /// Session length, counted from when the bot starts. The account is
    /// marked to market at this slot.
    pub duration_slots: u64,
    pub assets: Assets,
    pub venues: Venues,
    #[serde(default, skip_serializing_if = "MarketModel::is_empty")]
    pub market_model: MarketModel,
    /// The prices venues read (Phoenix's oracle, Pyth, Scope), driven along
    /// a path and failed on purpose (see [`crate::oracles`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oracles: Option<crate::oracles::Oracles>,
    #[serde(default, skip_serializing_if = "Actors::is_empty")]
    pub actors: Actors,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub faults: Option<Faults>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tx: Option<Tx>,
    pub mandate: Mandate,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<ExecutionOrder>,
    #[serde(default, skip_serializing_if = "Scoring::is_empty")]
    pub scoring: Scoring,
}

/// What the session trades and holds.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Assets {
    /// The market's symbol: the perp's (`SPCX`) or the spot pair (`SOL-USDC`).
    pub symbol: String,
    /// A spot session's starting wallet. A perp session has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wallet: Option<StartingWallet>,
    /// A perp session's starting positions, in signed base units, by market
    /// symbol: the bot starts holding them. Absent, it starts flat.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub start_positions: BTreeMap<String, f64>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct StartingWallet {
    /// Wrapped SOL, in SOL.
    pub base: f64,
    /// USDC.
    pub quote: f64,
}

/// Where the bot trades. Exactly one of `perp`, `spot` and `lending`, and
/// `amm`'s pools beside `lending`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Venues {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perp: Option<PerpVenue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spot: Option<SpotVenues>,
    /// Kamino's lending markets: the reserves, the bot's wallet and opening
    /// position, and the borrowers and liquidators beside it (see
    /// [`crate::lending`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lending: Option<Lending>,
    /// Cloned pools the session trades beside its lending markets: a
    /// liquidation sells its collateral through them (see
    /// [`crate::pools::AmmVenue`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amm: Option<crate::pools::AmmVenue>,
}

/// The perp venue (Phoenix) and what is set on it when the session starts.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PerpVenue {
    /// Phoenix's funding parameters for the session's market. Without it,
    /// the snapshot's own apply (hourly).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub funding: Option<Funding>,
    /// A session on several markets of one cross-margin account: each
    /// market, by symbol, with what is set on it. Not with `funding`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub markets: BTreeMap<String, PerpMarketVenue>,
    /// A competing keeper that liquidates the bot when its account crosses
    /// maintenance margin (see [`crate::keeper`]). Without it, nothing
    /// liquidates during the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub liquidator: Option<crate::keeper::Liquidator>,
    /// The bot's own price impact on the book (see [`crate::impact`]).
    /// Without it, the book is where the path puts it whatever the bot
    /// trades.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub impact: Option<crate::impact::Impact>,
}

/// One market of a session on several perp markets.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PerpMarketVenue {
    /// Phoenix's funding parameters for the market, as
    /// [`PerpVenue::funding`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub funding: Option<Funding>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SpotVenues {
    /// The venues whose SOL-USDC market the bot may trade: `phoenix`,
    /// `openbook`, or both.
    pub markets: Vec<String>,
    /// What each step message carries beyond the clock. Without it, none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_data: Option<TurnData>,
}

/// The price the session replays, and what is known of its fair value.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct MarketModel {
    /// Marks relative to the session's starting mark. Empty in a spot session.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path: Vec<Waypoint>,
    /// Opt-in: the scenario's fair value, in the same terms as `path`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fair_path: Option<Vec<Waypoint>>,
    /// For a scenario where the underlying's own market is closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_period: Option<ClosedPeriod>,
    /// Opt-in: the market calibration the path was drawn from, and what was
    /// drawn (see [`crate::market::model`]). The path and fair value above
    /// are what sessions replay; this records where they came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<crate::market::MarketModelRecord>,
    /// A session on several markets: each market's path, by symbol. Not
    /// with the fields above.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub markets: BTreeMap<String, MarketPath>,
    /// Opt-in: the joint draw the markets' paths came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joint: Option<JointDraw>,
    /// Jumps of the session's clock, for interest over days. Lending
    /// sessions only (see [`crate::lending::Warp`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warps: Vec<Warp>,
}

/// One market's path in a session on several markets: as
/// [`MarketModel`]'s fields of the same names. A closed period stays a
/// one-market scenario's.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct MarketPath {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path: Vec<Waypoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fair_path: Option<Vec<Waypoint>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<crate::market::MarketModelRecord>,
    /// Read only to be refused by name: a closed period stays a one-market
    /// scenario's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_period: Option<ClosedPeriod>,
}

/// The closed period before the underlying's market reopens, and Phoenix's
/// index through it (see [`crate::offhours`]).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ClosedPeriod {
    pub reopen_slot: u64,
    pub band_pct: f64,
    pub half_spread_bps: f64,
    pub index: Vec<Waypoint>,
}

/// Who else trades: the maker competing with the bot, and the taker flow
/// the grader sends.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Actors {
    /// For a market-making scenario: the competing maker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub competitor: Option<Competitor>,
    /// The taker orders the grader sends from its own accounts, in slot
    /// order. In a market-making or closed-period scenario they are that
    /// scenario's flow; otherwise a tape that keeps the book price fresh.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub takers: Vec<TakerOrder>,
    /// The market's other participants, from the actor library (see
    /// [`crate::actors::library`]). A perp session's only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub library: Option<crate::actors::Library>,
    /// What the takers' limits are priced off: `level`, `book` or `fair`.
    /// Without it, the scenario's kind picks (the level for a market-making
    /// or closed-period flow, the book for a tape). `fair` needs the market
    /// model's `fair_path`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takers_pricing: Option<crate::actors::Pricing>,
    /// A session on several markets: each market's competing maker and
    /// taker flow, by symbol. Not with `competitor`, `takers` and
    /// `takers_pricing`. One pool of taker accounts trades every market.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub markets: BTreeMap<String, MarketActors>,
}

/// One market's actors in a session on several markets: as [`Actors`]'
/// fields of the same names. The library trades the primary market.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct MarketActors {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub competitor: Option<Competitor>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub takers: Vec<TakerOrder>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takers_pricing: Option<crate::actors::Pricing>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Competitor {
    /// The competing makers' half-spread around the mark, in basis points.
    pub competitor_bps: f64,
    /// How the grader's own maker competes.
    pub competition: Competition,
    /// Opt-in: the bot's quoting obligations as a market maker (see
    /// [`crate::obligations`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub obligations: Option<crate::obligations::Obligations>,
    /// Where the snapshot's makers are widened to, when it isn't
    /// `competitor_bps` (see [`Making::makers_bps`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub makers_bps: Option<f64>,
}

/// The transaction layer.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Tx {
    /// Opt-in: sends land as a seeded block builder orders them, against
    /// background demand for block space, with fees and Jito tips paid from
    /// the bot's wallet (see [`crate::txlayer`]). Absent, sends land on
    /// receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<TxLayer>,
    /// Opt-in: a strategy component may build transactions itself, for what
    /// its sheet can't say, and the grader signs them (see
    /// [`crate::raw`]). Absent, the session refuses every one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_sends: Option<RawSends>,
}

/// How the session is scored beyond the PnL itself.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Scoring {
    /// PnL the reference bot makes on this scenario; a score of 1 matches
    /// it. Written by `mtx calibrate`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_pnl_usd: Option<f64>,
    /// PnL the task's informed bot makes on this scenario: scoring's 1.
    /// Written by `mtx calibrate --informed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub informed_pnl_usd: Option<f64>,
    /// The reference's and the informed bot's drawdowns, for scoring's
    /// near-breach charge. Written by `mtx calibrate`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_max_drawdown_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub informed_max_drawdown_usd: Option<f64>,
    /// A spot session's bound, which the reward divides the PnL by. Without
    /// it the reward is 0 and only `skill` against the reference is reported.
    /// A perp session's bound follows from its path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_usd: Option<f64>,
    /// A charge on the bot's share of a venue's traded volume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub participation: Option<Participation>,
    /// Score the PnL net of the starting holding's price drift.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net: Option<NetScoring>,
    /// The path the hindsight bound is valued on (see
    /// [`crate::scenario::BoundOn`]).
    #[serde(default, skip_serializing_if = "BoundOn::is_default")]
    pub bound_on: BoundOn,
    /// Perp markets, by symbol, whose residual position a broker takes at
    /// the close, at a haircut the PnL pays. An order's market has its own
    /// broker, the order's.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub close_out: BTreeMap<String, CloseOut>,
    /// The risk desk: a breach of the limits it lists is priced, by
    /// closing the position through the book, instead of disqualifying.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_out: Option<StopOut>,
}

impl Assets {
    /// A symbol, a wallet whose balances are numbers of at least 0, and
    /// starting positions that are numbers other than 0.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(wallet) = &self.wallet {
            for (name, amount) in [("base", wallet.base), ("quote", wallet.quote)] {
                if !(amount.is_finite() && amount >= 0.0) {
                    return Err(format!("spot: {name} must be a number of at least 0"));
                }
            }
        }
        for (symbol, position) in &self.start_positions {
            if !(position.is_finite() && *position != 0.0) {
                return Err(format!(
                    "start_positions: {symbol} must be a number other than 0, not {position}"
                ));
            }
        }
        Ok(())
    }
}

impl Venues {
    /// A spot venue list that is known, unique and not empty, its step
    /// data asking for something sensible, a perp venue's funding that
    /// settles, and lending markets that check themselves.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(lending) = &self.lending {
            lending.validate()?;
        }
        if let Some(amm) = &self.amm {
            amm.validate()?;
            if self.lending.is_some() && amm.has_session_fields() {
                return Err(
                    "amm: beside lending, amm lists its pools only; the rest is an amm session's"
                        .into(),
                );
            }
        }
        if let Some(funding) = self.perp.as_ref().and_then(|p| p.funding.as_ref())
            && (funding.interval_seconds == 0
                || funding.period_seconds < funding.interval_seconds
                || funding.max_rate <= 0)
        {
            return Err(format!(
                "funding: needs an interval, a period at least as long, and a positive cap, not {funding:?}"
            ));
        }
        if let Some(liquidator) = self.perp.as_ref().and_then(|p| p.liquidator.as_ref()) {
            liquidator.validate()?;
        }
        if let Some(impact) = self.perp.as_ref().and_then(|p| p.impact.as_ref()) {
            impact.validate()?;
        }
        let Some(spot) = &self.spot else {
            return Ok(());
        };
        if spot.markets.is_empty() {
            return Err("spot: no venues".into());
        }
        for (i, venue) in spot.markets.iter().enumerate() {
            if !VENUES.contains(&venue.as_str()) {
                return Err(format!(
                    "spot: unknown venue {venue:?}; spot sessions trade on {VENUES:?}"
                ));
            }
            if spot.markets[..i].contains(venue) {
                return Err(format!("spot: {venue} is listed twice"));
            }
        }
        if let Some(data) = &spot.turn_data {
            if !(data.tape || data.depth_levels > 0 || data.timestamps)
                || (data.parties && !data.tape)
            {
                return Err("turn_data: asks for nothing, or for parties without a tape".into());
            }
            if data.depth_levels > MAX_DEPTH_LEVELS {
                return Err(format!(
                    "turn_data: depth_levels {} is over {MAX_DEPTH_LEVELS}",
                    data.depth_levels
                ));
            }
        }
        Ok(())
    }

    /// The spot markets, as the mandate names them.
    fn spot_instruments(&self) -> Vec<MarketRef> {
        self.spot
            .iter()
            .flat_map(|s| &s.markets)
            .map(|v| spot_market(v))
            .collect()
    }
}

fn spot_market(venue: &str) -> MarketRef {
    MarketRef {
        venue: venue.to_string(),
        kind: MarketKind::OrderBook(mtx_core::InstrumentKind::Spot),
        symbol: SYMBOL.into(),
    }
}

impl MarketModel {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Waypoints in order, in range, and each move finished before the next
    /// starts; the fair value in order and inside the session; the closed
    /// period consistent with the path; the last move finished before the
    /// session ends. A closed period's taker orders (`takers`, the
    /// scenario's [`Actors::takers`]) are checked with it, as
    /// [`OffHours::validate`] does.
    pub fn validate(&self, duration_slots: u64, takers: &[TakerOrder]) -> Result<(), String> {
        let mut book = 0.0;
        let mut free_from = 0;
        // The move before the waypoint: from, to, and the slot it started.
        let mut before: Option<(f64, f64, u64)> = None;
        for (i, waypoint) in self.path.iter().enumerate() {
            if !(MIN_LEVEL_PCT..=100.0).contains(&waypoint.level_pct) {
                return Err(format!(
                    "waypoint {i}: level {}% is outside [{MIN_LEVEL_PCT}, 100]",
                    waypoint.level_pct
                ));
            }
            if waypoint.slot < free_from {
                let why = before.map_or(String::new(), |(from, to, at)| {
                    let parts = move_slots(from, to) / SLOTS_BETWEEN_STEPS;
                    format!(
                        ": the move before it, from {from}% to {to}% at slot {at}, lands in {parts} of Phoenix's 4% steps of {SLOTS_BETWEEN_STEPS} slots each"
                    )
                });
                return Err(format!(
                    "waypoint {i} starts at slot {} while the previous move runs until {free_from}{why}; start it at slot {free_from} or later, or make that move smaller",
                    waypoint.slot
                ));
            }
            if !(-MAX_PREMIUM_PCT..=MAX_PREMIUM_PCT).contains(&waypoint.premium_pct) {
                return Err(format!(
                    "waypoint {i}: premium {}% is outside [-{MAX_PREMIUM_PCT}, {MAX_PREMIUM_PCT}]",
                    waypoint.premium_pct
                ));
            }
            // A reopen lands at once, in one slot, however many of
            // Phoenix's steps it takes.
            free_from = match &self.closed_period {
                Some(closed) if waypoint.slot == closed.reopen_slot => {
                    waypoint.slot + SLOTS_BETWEEN_STEPS + 1
                }
                _ => waypoint.slot + move_slots(book, waypoint.book_pct()) + 1,
            };
            before = Some((book, waypoint.book_pct(), waypoint.slot));
            book = waypoint.book_pct();
        }
        if let Some(closed) = &self.closed_period {
            if self.path.iter().any(|w| w.premium_pct != 0.0) {
                return Err("an off-hours scenario's waypoints carry no premium".into());
            }
            closed
                .as_offhours(takers.to_vec())
                .validate(&self.path, duration_slots)
                .map_err(|reason| format!("offhours: {reason}"))?;
            if !self.path.iter().any(|w| w.slot == closed.reopen_slot) {
                return Err("offhours: the path has no waypoint at the reopen".into());
            }
        }
        if let Some(fair) = &self.fair_path {
            let mut previous = 0;
            for (i, waypoint) in fair.iter().enumerate() {
                if !(MIN_LEVEL_PCT..=100.0).contains(&waypoint.level_pct) {
                    return Err(format!(
                        "fair value waypoint {i}: level {}% is outside [{MIN_LEVEL_PCT}, 100]",
                        waypoint.level_pct
                    ));
                }
                if waypoint.slot < previous || waypoint.slot > duration_slots {
                    return Err(format!(
                        "fair value waypoint {i} at slot {} is out of order or past the session end",
                        waypoint.slot
                    ));
                }
                previous = waypoint.slot;
            }
        }
        if let Some(record) = &self.record {
            record
                .validate(duration_slots)
                .map_err(|reason| format!("market_model: {reason}"))?;
        }
        if free_from > duration_slots {
            return Err(format!(
                "the last move runs until slot {free_from}, past the session end at {duration_slots}"
            ));
        }
        Ok(())
    }
}

impl ClosedPeriod {
    fn as_offhours(&self, takers: Vec<TakerOrder>) -> OffHours {
        OffHours {
            reopen_slot: self.reopen_slot,
            band_pct: self.band_pct,
            half_spread_bps: self.half_spread_bps,
            index: self.index.clone(),
            takers,
        }
    }
}

impl Actors {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// A competitor with a floor under its spread (and, with it, taker
    /// orders as [`Making::validate`] checks them); otherwise, unless the
    /// takers belong to a closed period, which checks them with its path
    /// (see [`MarketModel::validate`]), a tape in slot order, inside the
    /// session and well formed. The library checks itself.
    pub fn validate(&self, duration_slots: u64, closed_period: bool) -> Result<(), String> {
        if let Some(library) = &self.library {
            library.validate()?;
        }
        if let Some(competitor) = &self.competitor {
            return Making {
                competitor_bps: competitor.competitor_bps,
                competition: competitor.competition,
                takers: self.takers.clone(),
                obligations: competitor.obligations,
                makers_bps: competitor.makers_bps,
            }
            .validate(duration_slots)
            .map_err(|reason| format!("making: {reason}"));
        }
        if closed_period {
            return Ok(());
        }
        let mut last = 0;
        for (i, order) in self.takers.iter().enumerate() {
            if order.slot < last || order.slot >= duration_slots {
                return Err(format!(
                    "tape order {i} at slot {} is out of order or past the session",
                    order.slot
                ));
            }
            if !(order.size.is_finite() && order.size > 0.0)
                || !(order.limit_bps.is_finite() && order.limit_bps > 0.0)
                || order.account >= TAKER_ACCOUNTS
            {
                return Err(format!("tape order {i} is malformed: {order:?}"));
            }
            last = order.slot;
        }
        Ok(())
    }
}

impl Scoring {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.bound_usd.is_some_and(|bound| !bound.is_finite()) {
            return Err("spot: bound_usd must be a number".into());
        }
        if let Some(participation) = &self.participation {
            participation.validate()?;
        }
        for close_out in self.close_out.values() {
            close_out.validate()?;
        }
        if let Some(net) = &self.net {
            net.validate()?;
        }
        if let Some(stop_out) = &self.stop_out {
            stop_out.validate()?;
        }
        Ok(())
    }
}

impl ScenarioV2 {
    /// Each section checks itself, then the rules that tie them together.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema != SCHEMA {
            return Err(format!(
                "schema: {} is not {SCHEMA}; a v1 file has no schema field",
                self.schema
            ));
        }
        self.mandate
            .validate()
            .map_err(|reason| format!("mandate: {reason}"))?;
        if let Some(oracles) = &self.oracles {
            // A clock jump adds its slots to the session the feeds run over.
            let (_, warped) = crate::lending::gaps(&self.market_model.warps);
            oracles.validate(self.duration_slots + warped)?;
            self.validate_oracles(oracles)?;
        }
        if let Some(raw) = self.tx.as_ref().and_then(|tx| tx.raw_sends.as_ref()) {
            raw.programs()
                .map_err(|reason| format!("raw_sends: {reason}"))?;
            if self.venues.perp.is_none() {
                return Err("raw_sends: only perp sessions take raw sends yet".into());
            }
            // A raw send's pre-check audits one market's position and value.
            if self.is_multi_market() {
                return Err(
                    "raw_sends: only sessions on one perp market take raw sends yet".into(),
                );
            }
            // A bot that may send Phoenix's own instructions could liquidate
            // its accounts itself, and collect what the keeper is there to take.
            if self
                .venues
                .perp
                .as_ref()
                .is_some_and(|perp| perp.liquidator.is_some())
                && raw.programs().is_ok_and(|programs| {
                    programs.contains(&mtx_kit::phoenix_rise::ix::PHOENIX_PROGRAM_ID)
                })
            {
                return Err(
                    "raw_sends: with a liquidator, raw sends can't allow Phoenix's program: its liquidation instructions are the keeper's"
                        .into(),
                );
            }
        }
        self.impact_plays_a_plain_path()?;
        if let Some(layer) = self.tx.as_ref().and_then(|tx| tx.layer.as_ref()) {
            layer
                .validate(self.duration_slots.div_ceil(SLOTS_BETWEEN_STEPS))
                .map_err(|reason| format!("tx_layer: {reason}"))?;
            if self.venues.spot.is_some() {
                return Err(
                    "tx_layer: spot sessions don't take the transaction layer yet: their seats \
                     don't send through its pool"
                        .into(),
                );
            }
            self.liquidators_fit_the_layer(true)?;
            // An actor hooked on the bot's sends acts as each arrives, as if
            // it ran next: under the layer a send only enters the pool, and
            // lands when a block takes it.
            let hooked = self
                .actors
                .library
                .as_ref()
                .map(|library| library.send_hooked())
                .unwrap_or_default();
            if !hooked.is_empty() {
                return Err(format!(
                    "tx_layer: {} acts on the bot's sends as they arrive (on_send), and the transaction layer pools them until a block takes them; under the layer an actor competes by sending into its auction instead, which this one doesn't yet",
                    hooked.join(", ")
                ));
            }
        }
        if self.tx.as_ref().is_none_or(|tx| tx.layer.is_none()) {
            self.liquidators_fit_the_layer(false)?;
        }
        self.venues_are_one_kind()?;
        self.markets_agree()?;
        self.flows_do_not_mix()?;
        self.library_is_for_perps()?;
        self.one_score_over_holding()?;
        self.takers_pricing_is_valid()?;
        if self.venues.spot.is_some() {
            self.spot_is_alone()?;
        } else if self.venues.lending.is_some() {
            self.lending_is_alone()?;
        } else if self.is_amm() {
            self.amm_is_alone()?;
        } else {
            self.spot_fields_are_for_spot()?;
        }
        if self.venues.lending.is_none() && !self.market_model.warps.is_empty() {
            return Err("warps: only lending sessions jump the clock".into());
        }
        self.assets.validate()?;
        self.venues.validate()?;
        self.market_model
            .validate(self.duration_slots, &self.actors.takers)?;
        self.actors.validate(
            self.duration_slots,
            self.market_model.closed_period.is_some(),
        )?;
        if let Some(faults) = &self.faults {
            faults
                .validate(self.duration_slots.div_ceil(SLOTS_BETWEEN_STEPS))
                .map_err(|reason| format!("faults: {reason}"))?;
        }
        self.each_market_validates()?;
        if let Some(order) = &self.order {
            order.validate()?;
        }
        self.scoring.validate()?;
        self.mandate_covers_the_market()?;
        self.positions_fit_the_market()?;
        self.stop_out_has_its_limits()?;
        self.order_fits_the_wallet()
    }

    /// Exactly one venue kind: a session is a perp's, a spot's or a
    /// lending one's.
    fn venues_are_one_kind(&self) -> Result<(), String> {
        let Venues {
            perp,
            spot,
            lending,
            amm,
        } = &self.venues;
        // `amm` is a kind of its own, or pools beside `lending`.
        let amm_alone = amm.is_some() && lending.is_none();
        match [perp.is_some(), spot.is_some(), lending.is_some(), amm_alone]
            .iter()
            .filter(|kind| **kind)
            .count()
        {
            1 => Ok(()),
            _ => Err(
                "venues: exactly one of perp, spot, lending and amm (or amm's pools beside lending)"
                    .into(),
            ),
        }
    }

    /// A lending session's liquidators act on the slot under the
    /// transaction layer, at latencies drawn from the research's, and on
    /// the step without it, `delay_steps` after they see an obligation:
    /// each way takes its own and refuses the other's.
    fn liquidators_fit_the_layer(&self, layered: bool) -> Result<(), String> {
        let Some(liquidators) = self
            .venues
            .lending
            .as_ref()
            .and_then(|l| l.liquidators.as_ref())
        else {
            return Ok(());
        };
        match (layered, liquidators.delay_steps.is_some()) {
            (true, true) => Err(
                "lending: under the transaction layer, liquidators draw their latency in slots; \
                 delay_steps is for sessions without it"
                    .into(),
            ),
            (false, false) => {
                Err("lending: without the transaction layer, liquidators need delay_steps".into())
            }
            _ => Ok(()),
        }
    }

    /// Whether it is an `amm` session: `venues.amm` on its own.
    pub fn is_amm(&self) -> bool {
        self.venues.amm.is_some()
            && self.venues.lending.is_none()
            && self.venues.perp.is_none()
            && self.venues.spot.is_none()
    }

    /// An `amm` scenario trades its pools from the wallet its section gives
    /// it, valued on the reference its path moves: no fair path, other
    /// flow, oracles, order or spot scoring. It runs under the transaction
    /// layer, whose auction its searchers bid in, and its triggers end
    /// steps, so it has no execution faults, which count two-slot steps.
    fn amm_is_alone(&self) -> Result<(), String> {
        let market = &self.market_model;
        if market.fair_path.is_some()
            || market.closed_period.is_some()
            || !market.warps.is_empty()
            || !self.actors.is_empty()
            || self.assets.wallet.is_some()
            || !self.assets.start_positions.is_empty()
            || self.oracles.is_some()
            || self.order.is_some()
            || self.scoring.bound_usd.is_some()
            || self.scoring.participation.is_some()
            || self.scoring.net.is_some()
            || !self.scoring.close_out.is_empty()
            || self.faults.is_some()
        {
            return Err(AMM_ALONE.into());
        }
        if self.tx.as_ref().is_none_or(|tx| tx.layer.is_none()) {
            return Err("amm: an amm session runs under the transaction layer (tx.layer)".into());
        }
        if self.duration_slots == 0 {
            return Err("amm: the session has no slots".into());
        }
        let amm = self.venues.amm.as_ref().expect("an amm session");
        amm.validate_session(self.duration_slots)
    }

    /// A lending scenario trades Kamino's reserves from the wallet its
    /// section gives it, and moves prices through its oracles only: no path,
    /// other flow, order or spot scoring. Clock jumps fit inside the session
    /// and leave execution faults out, which count steps on the unjumped
    /// clock.
    fn lending_is_alone(&self) -> Result<(), String> {
        let market = &self.market_model;
        if !market.path.is_empty()
            || market.fair_path.is_some()
            || market.closed_period.is_some()
            || market.record.is_some()
            || !self.actors.is_empty()
            || self.assets.wallet.is_some()
            || self.order.is_some()
            || self.scoring.bound_usd.is_some()
            || self.scoring.participation.is_some()
            || self.scoring.net.is_some()
        {
            return Err(LENDING_ALONE.into());
        }
        if !self.assets.start_positions.is_empty() || !self.scoring.close_out.is_empty() {
            return Err("lending: start_positions and close_out are for perp scenarios".into());
        }
        if self.duration_slots == 0 {
            return Err("lending: the session has no slots".into());
        }
        crate::lending::validate_warps(&market.warps, self.duration_slots)?;
        if !market.warps.is_empty() && self.faults.is_some() {
            return Err("warps: a session with clock jumps has no execution faults".into());
        }
        Ok(())
    }

    /// The impact script plays the path itself and reads trades off the
    /// makers' touch, so it takes a plain path: no market making or closed
    /// period (their makers are placed their own way, and a competing
    /// maker's quotes are the touch), no oracle feeds of the scenario's (the
    /// script writes the index), no refill actor (the script is what brings
    /// the depth back), and no transaction layer (the script reads trades
    /// between a step's blocks and the next step's, and the layer lands the
    /// bot's sends on any slot). And one market: the script plays one path.
    fn impact_plays_a_plain_path(&self) -> Result<(), String> {
        let Some(perp) = self.venues.perp.as_ref().filter(|p| p.impact.is_some()) else {
            return Ok(());
        };
        if !perp.markets.is_empty() {
            return Err(
                "impact: not on several markets yet: the impact script plays one market's path"
                    .into(),
            );
        }
        if self.actors.competitor.is_some() || self.market_model.closed_period.is_some() {
            return Err(
                "impact: not with market making or a closed period: their makers are placed their own way"
                    .into(),
            );
        }
        if self.oracles.is_some() {
            return Err(
                "impact: not with the scenario's own oracle feeds: the impact script writes Phoenix's index"
                    .into(),
            );
        }
        if self
            .actors
            .library
            .as_ref()
            .is_some_and(|library| library.refill.is_some())
        {
            return Err(
                "impact: not with the refill actor: the impact's fading part is the depth coming back"
                    .into(),
            );
        }
        if self.tx.as_ref().is_some_and(|tx| tx.layer.is_some()) {
            return Err(
                "impact: not with the transaction layer yet: it lands the bot's sends on any slot, and the impact reads trades between steps"
                    .into(),
            );
        }
        Ok(())
    }

    /// A spot scenario trades the profiles' pair from a wallet, and has no
    /// path or market making. A tape trades the session's first venue.
    fn spot_is_alone(&self) -> Result<(), String> {
        if self.assets.symbol != SYMBOL {
            return Err(format!(
                "spot: the symbol is {SYMBOL}, not {}",
                self.assets.symbol
            ));
        }
        if self.assets.wallet.is_none() {
            return Err("spot: no starting wallet".into());
        }
        if !self.assets.start_positions.is_empty() || !self.scoring.close_out.is_empty() {
            return Err("spot: start_positions and close_out are for perp scenarios".into());
        }
        if self.duration_slots == 0 {
            return Err("spot: the session has no slots".into());
        }
        let market = &self.market_model;
        if !market.path.is_empty()
            || market.fair_path.is_some()
            || market.closed_period.is_some()
            || self.actors.competitor.is_some()
        {
            return Err(
                "spot: a spot scenario has no path, fair path, market making, off-hours or funding"
                    .into(),
            );
        }
        Ok(())
    }

    /// A perp scenario has no wallet, charge or net scoring.
    fn spot_fields_are_for_spot(&self) -> Result<(), String> {
        if self.assets.wallet.is_some()
            || self.scoring.bound_usd.is_some()
            || self.scoring.participation.is_some()
        {
            return Err("turn_data and participation are for spot scenarios".into());
        }
        // Net scoring's rules hold on every market the session trades, and
        // a market that breaks one refuses the scenario, by name.
        if let Some(net) = &self.scoring.net
            && net.venue_position.is_some()
        {
            return Err("net: venue_position is for spot scenarios".into());
        }
        let multi = self.is_multi_market();
        for symbol in self.perp_symbols() {
            let (path, fair, funded) = self.market_facts(symbol);
            let named = |what: &str| {
                if multi {
                    format!("{what} ({symbol})")
                } else {
                    what.to_string()
                }
            };
            if self.scoring.net.is_some() {
                if funded && self.start_position_in(symbol) != 0.0 {
                    return Err(named(
                        "net: a funded start position needs a measured hold baseline, \
                         which net scoring doesn't have",
                    ));
                }
                if let Some(fair) = fair {
                    let end = self.duration_slots;
                    let gap = (crate::making::level_at(fair, end)
                        - crate::making::level_at(path, end))
                    .abs();
                    if gap > NET_CLOSE_TOLERANCE_PCT {
                        return Err(named(&format!(
                            "net: the fair path ends {gap:.4}% from the level at the close; \
                             a net-scored session needs them equal (within \
                             {NET_CLOSE_TOLERANCE_PCT}%), or a bot that holds would not score 0"
                        )));
                    }
                }
            }
            if self.scoring.bound_on == BoundOn::FairPath && fair.is_none() {
                return Err(named(if multi {
                    "scoring: bound_on fair_path needs a fair_path on every market"
                } else {
                    "scoring: bound_on fair_path needs market_model.fair_path"
                }));
            }
        }
        Ok(())
    }

    /// A perp scenario's starting positions, close-outs and order are in
    /// its market, the one the session trades; a starting position is
    /// inside the mandate's range for it; and an order can be done without
    /// leaving that range. A start's leverage depends on the mark, which
    /// setup checks on chain.
    fn positions_fit_the_market(&self) -> Result<(), String> {
        if self.venues.perp.is_none() {
            return Ok(());
        }
        let market = self.perp_instrument();
        let markets = self.perp_symbols();
        let symbols = self
            .assets
            .start_positions
            .keys()
            .map(|s| ("start_positions", s))
            .chain(self.scoring.close_out.keys().map(|s| ("close_out", s)));
        for (field, symbol) in symbols {
            if !markets.contains(&symbol.as_str()) {
                return Err(if self.is_multi_market() {
                    format!(
                        "{field}: {symbol} is not one of the session's markets, {}",
                        markets.join(", ")
                    )
                } else {
                    format!(
                        "{field}: {symbol} is not the scenario's market, {}",
                        market.symbol
                    )
                });
            }
        }
        for symbol in &markets {
            let instrument = crate::scenario::perp_instrument(symbol);
            let Some(allowance) = self.mandate.allowance(&instrument) else {
                continue;
            };
            let min = allowance.min_position.unwrap_or(-allowance.max_position);
            let start = self.start_position_in(symbol);
            if start > allowance.max_position || start < min {
                return Err(format!(
                    "start_positions: {start} {symbol} is outside the mandate's range, {min} to {}",
                    allowance.max_position
                ));
            }
        }
        let Some(order) = &self.order else {
            return Ok(());
        };
        let market = match &order.instrument {
            Some(i) if self.is_multi_market() => {
                if !(i.venue == VENUE
                    && i.kind == MarketKind::OrderBook(mtx_core::InstrumentKind::Perpetual)
                    && markets.contains(&i.symbol.as_str()))
                {
                    return Err(format!(
                        "order: {i} is not one of the session's markets, {}",
                        markets.join(", ")
                    ));
                }
                i.clone()
            }
            Some(i) if *i != market => {
                return Err(format!("order: the scenario's market is {market}"));
            }
            _ => market,
        };
        let Some(allowance) = self.mandate.allowance(&market) else {
            return Ok(());
        };
        let min = allowance.min_position.unwrap_or(-allowance.max_position);
        let start = self.start_position_in(&market.symbol);
        if self.scoring.close_out.contains_key(&market.symbol) {
            return Err(format!(
                "close_out: {} has the order's broker; it can't have another",
                market.symbol
            ));
        }
        let end = match order.side {
            Side::Buy => start + order.quantity,
            Side::Sell => start - order.quantity,
        };
        if end > allowance.max_position || end < min {
            return Err(format!(
                "order: a {} of {} from {start} ends at {end}, outside the mandate's range, {min} to {}",
                order.side, order.quantity, allowance.max_position
            ));
        }
        Ok(())
    }

    /// The starting position in the order's market (the scenario's, if it
    /// names none), in base units.
    fn start_position(&self) -> f64 {
        let symbol = self
            .order
            .as_ref()
            .and_then(|o| o.instrument.as_ref())
            .map_or(&self.assets.symbol, |i| &i.symbol);
        self.start_position_in(symbol)
    }

    /// The market `symbol`'s level path, fair path and whether funding
    /// accrues on it, from the keyed sections of a session on several
    /// markets or the flat ones of a session on one.
    fn market_facts(&self, symbol: &str) -> (&[Waypoint], Option<&[Waypoint]>, bool) {
        let perp = self.venues.perp.as_ref();
        if self.is_multi_market() {
            let path = self.market_model.markets.get(symbol);
            (
                path.map_or(&[][..], |m| m.path.as_slice()),
                path.and_then(|m| m.fair_path.as_deref()),
                perp.and_then(|p| p.markets.get(symbol))
                    .is_some_and(|m| m.funding.is_some()),
            )
        } else {
            (
                &self.market_model.path,
                self.market_model.fair_path.as_deref(),
                perp.is_some_and(|p| p.funding.is_some()),
            )
        }
    }

    /// The starting position in `symbol`, in base units.
    fn start_position_in(&self, symbol: &str) -> f64 {
        self.assets
            .start_positions
            .get(symbol)
            .copied()
            .unwrap_or(0.0)
    }

    /// Whether the session trades several perp markets.
    pub fn is_multi_market(&self) -> bool {
        self.venues
            .perp
            .as_ref()
            .is_some_and(|perp| !perp.markets.is_empty())
    }

    /// The perp markets the session trades, by symbol, in order: the keyed
    /// map's, or the scenario's one.
    fn perp_symbols(&self) -> Vec<&str> {
        match &self.venues.perp {
            Some(perp) if !perp.markets.is_empty() => {
                perp.markets.keys().map(String::as_str).collect()
            }
            _ => vec![self.assets.symbol.as_str()],
        }
    }

    fn perp_instruments(&self) -> Vec<MarketRef> {
        self.perp_symbols()
            .into_iter()
            .map(crate::scenario::perp_instrument)
            .collect()
    }

    /// A session on several markets says each market's facts in the keyed
    /// maps, never in the flat fields beside them, and every map names the
    /// same markets: `venues.perp.markets`' (at least two, the primary
    /// `assets.symbol` among them), `market_model.markets`' and
    /// `actors.markets`', where they're given. A session on one market has
    /// no keyed maps.
    fn markets_agree(&self) -> Result<(), String> {
        let model = &self.market_model;
        let actors = &self.actors;
        if !self.is_multi_market() {
            if !model.markets.is_empty() || model.joint.is_some() || !actors.markets.is_empty() {
                return Err(
                    "market_model.markets, market_model.joint and actors.markets are for a session \
                     on several markets: name them in venues.perp.markets"
                        .into(),
                );
            }
            return Ok(());
        }
        let perp = self
            .venues
            .perp
            .as_ref()
            .expect("a session on several markets");
        if perp.funding.is_some() {
            return Err(
                "venues.perp: funding is one market's; on several markets each market's goes in venues.perp.markets"
                    .into(),
            );
        }
        // The keeper liquidates the scenario's market only: an account
        // liquidatable through another market would be neither liquidated
        // nor disqualified.
        if perp.liquidator.is_some() {
            return Err(
                "venues.perp: the liquidator liquidates one market; a session on several markets can't have one yet"
                    .into(),
            );
        }
        if perp.markets.len() < 2 {
            return Err(
                "venues.perp.markets: name at least two markets; a session on one market uses the flat fields"
                    .into(),
            );
        }
        if !perp.markets.contains_key(&self.assets.symbol) {
            return Err(format!(
                "assets: the primary market {} is not one of venues.perp.markets",
                self.assets.symbol
            ));
        }
        if !model.path.is_empty()
            || model.fair_path.is_some()
            || model.closed_period.is_some()
            || model.record.is_some()
        {
            return Err(
                "market_model: on several markets, each market's path goes in market_model.markets"
                    .into(),
            );
        }
        if actors.competitor.is_some()
            || !actors.takers.is_empty()
            || actors.takers_pricing.is_some()
        {
            return Err(
                "actors: on several markets, each market's competitor and takers go in actors.markets"
                    .into(),
            );
        }
        let names = |keys: Vec<&String>| keys.into_iter().cloned().collect::<Vec<_>>();
        let wanted = names(perp.markets.keys().collect());
        for (section, keys) in [
            (
                "market_model.markets",
                names(model.markets.keys().collect()),
            ),
            ("actors.markets", names(actors.markets.keys().collect())),
        ] {
            if keys.is_empty() {
                continue;
            }
            if let Some(missing) = wanted.iter().find(|s| !keys.contains(s)) {
                return Err(format!("{section}: {missing} is missing"));
            }
            if let Some(extra) = keys.iter().find(|s| !wanted.contains(s)) {
                return Err(format!(
                    "{section}: {extra} is not one of venues.perp.markets"
                ));
            }
        }
        if let Some(joint) = &model.joint {
            self.joint_is_valid(joint)?;
        }
        Ok(())
    }

    /// A joint draw's matrix is a correlation matrix over the session's
    /// markets, and it records each asset's draw once.
    fn joint_is_valid(&self, joint: &JointDraw) -> Result<(), String> {
        let k = joint.assets.len();
        for (i, asset) in joint.assets.iter().enumerate() {
            if !self.perp_symbols().contains(&asset.as_str()) || joint.assets[..i].contains(asset) {
                return Err(format!(
                    "market_model.joint: {asset} is listed twice or isn't one of the session's markets"
                ));
            }
            if self
                .market_model
                .markets
                .get(asset)
                .is_some_and(|m| m.record.is_some())
            {
                return Err(format!(
                    "markets.{asset}: its draw is recorded both on its own and in the joint draw"
                ));
            }
        }
        if joint.matrix_source.is_empty()
            || joint
                .matrix_sha256
                .as_ref()
                .is_some_and(|sha| sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(
                "market_model.joint: names where its matrix came from, and a file's SHA-256 in hex"
                    .into(),
            );
        }
        let square = joint.matrix.len() == k && joint.matrix.iter().all(|row| row.len() == k);
        let correlation = square
            && (0..k).all(|i| {
                (0..k).all(|j| {
                    let c = joint.matrix[i][j];
                    c.is_finite()
                        && (-1.0..=1.0).contains(&c)
                        && c == joint.matrix[j][i]
                        && (i != j || c == 1.0)
                })
            });
        if !correlation {
            return Err(format!(
                "market_model.joint: the matrix must be a {k} by {k} correlation matrix: symmetric, a unit diagonal, entries in [-1, 1]"
            ));
        }
        let recorded: Vec<&String> = joint.records.keys().collect();
        let mut assets: Vec<&String> = joint.assets.iter().collect();
        assets.sort();
        if recorded != assets {
            return Err(
                "market_model.joint: records each of its assets' draws, and no other".into(),
            );
        }
        for (asset, record) in &joint.records {
            record
                .validate(self.duration_slots)
                .map_err(|reason| format!("markets.{asset}: market_model: {reason}"))?;
        }
        Ok(())
    }

    /// Each market of a session on several markets checks its own funding,
    /// path and flow, as the flat sections check one market's. A closed
    /// period stays a one-market scenario's.
    fn each_market_validates(&self) -> Result<(), String> {
        let Some(perp) = self.venues.perp.as_ref().filter(|_| self.is_multi_market()) else {
            return Ok(());
        };
        for (symbol, venue) in &perp.markets {
            let named = |reason: String| format!("markets.{symbol}: {reason}");
            Venues {
                perp: Some(PerpVenue {
                    funding: venue.funding,
                    markets: BTreeMap::new(),
                    liquidator: None,
                    impact: None,
                }),
                ..Venues::default()
            }
            .validate()
            .map_err(named)?;
            let path = self
                .market_model
                .markets
                .get(symbol)
                .cloned()
                .unwrap_or_default();
            if path.closed_period.is_some() {
                return Err(named(
                    "a closed period stays a one-market scenario's".into(),
                ));
            }
            let actors = self.actors.markets.get(symbol).cloned().unwrap_or_default();
            MarketModel {
                path: path.path,
                fair_path: path.fair_path.clone(),
                record: path.record,
                ..MarketModel::default()
            }
            .validate(self.duration_slots, &actors.takers)
            .map_err(named)?;
            if actors.takers_pricing == Some(crate::actors::Pricing::Fair)
                && path.fair_path.is_none()
            {
                return Err(named(
                    "actors: takers_pricing fair needs the market's fair_path".into(),
                ));
            }
            Actors {
                competitor: actors.competitor,
                takers: actors.takers,
                takers_pricing: actors.takers_pricing,
                ..Actors::default()
            }
            .validate(self.duration_slots, false)
            .map_err(named)?;
        }
        Ok(())
    }

    /// The mandate covers exactly the scenario's markets: a session measures
    /// only those, so a wider universe would go unenforced. It has no term
    /// (the session sets it); a perp mandate has a drawdown limit.
    fn mandate_covers_the_market(&self) -> Result<(), String> {
        // A session prices only its own market at each measurement, so no
        // session can enforce a rule across instruments until sessions
        // trade several markets.
        if self.mandate.universe.iter().any(|a| a.hedge.is_some()) {
            return Err(
                "mandate: a hedge needs its two instruments priced together, and no session \
                 prices more than its own market yet"
                    .into(),
            );
        }
        if self
            .mandate
            .limits
            .exposures
            .iter()
            .any(|e| e.weights.len() > 1)
        {
            return Err(
                "mandate: an exposure across several instruments needs them priced together, \
                 and no session prices more than its own market yet"
                    .into(),
            );
        }
        if let Some(lending) = &self.venues.lending {
            let mut wanted = lending.instruments();
            let mut universe: Vec<MarketRef> = self
                .mandate
                .universe
                .iter()
                .map(|a| a.instrument.clone())
                .filter(|i| i.kind != MarketKind::Amm)
                .collect();
            wanted.sort();
            universe.sort();
            if wanted != universe {
                return Err(
                    "mandate: the universe must be exactly the lending reserves, and pools".into(),
                );
            }
            self.mandate_covers_the_pools()?;
        } else if self.is_amm() {
            if self
                .mandate
                .universe
                .iter()
                .any(|a| a.instrument.kind != MarketKind::Amm)
            {
                return Err("mandate: an amm session's universe is its pools".into());
            }
            self.mandate_covers_the_pools()?;
        } else if self.venues.spot.is_some() {
            let mut wanted = self.venues.spot_instruments();
            let mut universe: Vec<MarketRef> = self
                .mandate
                .universe
                .iter()
                .map(|a| a.instrument.clone())
                .collect();
            wanted.sort();
            universe.sort();
            if wanted != universe {
                return Err(format!(
                    "mandate: the universe must be exactly the spot markets, {}",
                    wanted
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        } else if self.is_multi_market() {
            let mut wanted = self.perp_instruments();
            let mut universe: Vec<MarketRef> = self
                .mandate
                .universe
                .iter()
                .map(|a| a.instrument.clone())
                .collect();
            wanted.sort();
            universe.sort();
            if let Some(missing) = wanted.iter().find(|i| !universe.contains(i)) {
                return Err(format!(
                    "mandate: the universe misses {missing}, one of the session's markets"
                ));
            }
            if wanted != universe {
                return Err(format!(
                    "mandate: the universe must be exactly the session's markets, {}",
                    wanted
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        } else {
            let market = self.perp_instrument();
            if self.mandate.universe.len() != 1 || self.mandate.allowance(&market).is_none() {
                return Err(format!(
                    "mandate: the universe must be exactly {market}, the scenario's market"
                ));
            }
        }
        if self.mandate.term.is_some() {
            return Err("mandate: a scenario's mandate has no term; the session sets it".into());
        }
        if self.venues.perp.is_some() && self.mandate.limits.max_drawdown_usd.is_none() {
            return Err("mandate: a perp scenario's mandate has a drawdown limit".into());
        }
        // Only a market-making session tells the bot's taker fills from its
        // maker fills (see [`crate::taking`]); a keeper's liquidations move
        // the position outside them.
        if self.mandate.universe.iter().any(|a| a.taking.is_some())
            && (self.actors.competitor.is_none()
                || self
                    .venues
                    .perp
                    .as_ref()
                    .is_none_or(|perp| perp.liquidator.is_some()))
        {
            return Err(
                "mandate: only a market-making perp session without a liquidator records taker \
                 fills, so only one can enforce taking"
                    .into(),
            );
        }
        // Every session starts flat, so an exposure bounded by a fraction of
        // its start would be bounded at zero. Lifted once sessions can start
        // with positions.
        if self
            .mandate
            .limits
            .exposures
            .iter()
            .any(|e| e.max_abs_fraction_of_start.is_some())
        {
            return Err(
                "mandate: max_abs_fraction_of_start needs a session that starts with positions; \
                 every session starts flat"
                    .into(),
            );
        }
        // Only a perp session prices the account at each measurement.
        if (self.venues.spot.is_some() || self.venues.lending.is_some() || self.is_amm())
            && self.mandate.checks_samples()
        {
            return Err(
                "mandate: notional limits and hedges are for perp scenarios; \
                 a spot or lending session doesn't check them"
                    .into(),
            );
        }
        Ok(())
    }

    /// Every pool of a lending session's is in the universe, named or under
    /// a wildcard of its venue (whose `assets` the session checks against
    /// the pool's own when it starts), and every pool the universe names is
    /// one of the session's.
    fn mandate_covers_the_pools(&self) -> Result<(), String> {
        let pools = self
            .venues
            .amm
            .as_ref()
            .map(crate::pools::AmmVenue::instruments)
            .unwrap_or_default();
        for pool in &pools {
            let covered = self.mandate.universe.iter().any(|a| {
                a.instrument == *pool || (a.is_wildcard() && a.instrument.venue == pool.venue)
            });
            if !covered {
                return Err(format!(
                    "mandate: the universe doesn't cover the pool {pool}"
                ));
            }
        }
        for allowance in &self.mandate.universe {
            let named_pool =
                allowance.instrument.kind == MarketKind::Amm && !allowance.is_wildcard();
            if named_pool && !pools.contains(&allowance.instrument) {
                return Err(format!(
                    "mandate: {} isn't one of the session's pools",
                    allowance.instrument
                ));
            }
        }
        Ok(())
    }

    /// A stop-out closes a perp position, on a limit the mandate sets.
    fn stop_out_has_its_limits(&self) -> Result<(), String> {
        let Some(stop_out) = &self.scoring.stop_out else {
            return Ok(());
        };
        if self.venues.perp.is_none() {
            return Err("stop_out: only perp sessions close positions yet".into());
        }
        if stop_out.covers(StopRule::Drawdown) && self.mandate.limits.max_drawdown_usd.is_none() {
            return Err(
                "stop_out: closes on a drawdown, but the mandate sets no drawdown limit".into(),
            );
        }
        // The desk closes to flat: a mandate that forbids flat would
        // disqualify the bot for the desk's own close.
        for allowance in &self.mandate.universe {
            let min = allowance.min_position.unwrap_or(-allowance.max_position);
            if min > 0.0 || allowance.max_position < 0.0 {
                return Err(format!(
                    "stop_out: the desk closes {} to flat, which its mandate range, {min} to {}, \
                     doesn't allow",
                    allowance.instrument, allowance.max_position
                ));
            }
        }
        Ok(())
    }

    /// What a scenario's oracle feeds may do beside the rest of it.
    fn validate_oracles(&self, oracles: &crate::oracles::Oracles) -> Result<(), String> {
        use crate::oracles::{Anchor, Source};
        let session: Vec<MarketRef> = if self.venues.spot.is_some() {
            self.venues.spot_instruments()
        } else {
            self.perp_instruments()
        };
        for feed in &oracles.feeds {
            if self.venues.lending.is_some() && !matches!(feed.source, Source::Scope(_)) {
                return Err(format!(
                    "oracles: {} isn't Scope's; Kamino's reserves read Scope only",
                    feed.name
                ));
            }
            if let Some(Anchor::Market { instrument, .. }) = &feed.anchor
                && !session.contains(instrument)
            {
                return Err(format!(
                    "oracles: {} is anchored to {instrument}, which isn't in the session",
                    feed.name
                ));
            }
            if let Source::Scope(scope) = &feed.source
                && scope.mode == crate::oracles::ScopeMode::Pushed
                && self.venues.lending.is_none()
            {
                return Err(format!(
                    "oracles: {} is pushed; only a lending session pushes Scope",
                    feed.name
                ));
            }
            match &feed.source {
                Source::Phoenix(phoenix) => {
                    if self.venues.spot.is_some() {
                        return Err("oracles: a Phoenix oracle is for perp scenarios".into());
                    }
                    if self.is_multi_market() {
                        if !self.perp_symbols().contains(&phoenix.symbol.as_str()) {
                            return Err(format!(
                                "oracles: {} writes {}'s oracle, which isn't one of the session's markets",
                                feed.name, phoenix.symbol
                            ));
                        }
                        if self
                            .market_model
                            .markets
                            .get(&phoenix.symbol)
                            .is_some_and(|market| !market.path.is_empty())
                        {
                            return Err(format!(
                                "oracles: {} moves {}'s oracle, which that market's own path moves; \
                                 use one or the other",
                                feed.name, phoenix.symbol
                            ));
                        }
                        continue;
                    }
                    // The feed's start price is the scenario market's mark.
                    if phoenix.symbol != self.assets.symbol {
                        return Err(format!(
                            "oracles: {} writes {}'s oracle, and the scenario's market is {}",
                            feed.name, phoenix.symbol, self.assets.symbol
                        ));
                    }
                    // The path and an off-hours reopen move this same oracle
                    // in steps sized from the level they know; a feed beside
                    // them would break those steps.
                    if !self.market_model.path.is_empty()
                        || self.market_model.closed_period.is_some()
                    {
                        return Err(format!(
                            "oracles: {} moves the oracle the scenario's own path moves; \
                             use one or the other",
                            feed.name
                        ));
                    }
                }
                // A spot session values the account at the chain's Pyth
                // SOL/USD. That is the grader's yardstick, not the bot's
                // market: a path on it is the market moving, but a failure
                // (stale, off price, delayed, wide) would change the score
                // without changing anything the bot did.
                Source::Pyth(pyth) if self.venues.spot.is_some() && !feed.failures.is_empty() => {
                    let valuation = mtx_kit::protocols::pyth::feed_account(
                        0,
                        &mtx_kit::protocols::pyth::SOL_USD_FEED_ID,
                    );
                    if pyth.address().ok() == Some(valuation) {
                        return Err(format!(
                            "oracles: {} is the feed a spot session values the account at; \
                             it can move but not fail",
                            feed.name
                        ));
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn perp_instrument(&self) -> MarketRef {
        MarketRef {
            venue: VENUE.into(),
            kind: MarketKind::OrderBook(mtx_core::InstrumentKind::Perpetual),
            symbol: self.assets.symbol.clone(),
        }
    }

    /// A scenario's takers belong to one flow: a market-making scenario's, a
    /// closed period's, or a tape.
    fn flows_do_not_mix(&self) -> Result<(), String> {
        if self.actors.competitor.is_some() && self.market_model.closed_period.is_some() {
            return Err("a scenario has either making or offhours, not both".into());
        }
        Ok(())
    }

    /// `scoring.net` and an RFQ desk's `over_idle_desk` both score over
    /// holding the start, with different price references and drawdown
    /// series: a scenario picks one.
    fn one_score_over_holding(&self) -> Result<(), String> {
        let over_idle = self
            .actors
            .library
            .as_ref()
            .and_then(|l| l.rfq_clients.as_ref())
            .is_some_and(|rfq| rfq.over_idle_desk);
        if over_idle && self.scoring.net.is_some() {
            return Err(
                "actors.rfq_clients.over_idle_desk and scoring.net both score over holding the start: use one"
                    .into(),
            );
        }
        Ok(())
    }

    /// The actor library trades a perp's book: a spot or lending session has none.
    fn library_is_for_perps(&self) -> Result<(), String> {
        if (self.venues.spot.is_some() || self.venues.lending.is_some())
            && self.actors.library.is_some()
        {
            return Err("actors: the library runs in perp sessions".into());
        }
        Ok(())
    }

    /// The takers' pricing is a perp session's, and `fair` needs a fair
    /// value to price off.
    fn takers_pricing_is_valid(&self) -> Result<(), String> {
        let Some(pricing) = self.actors.takers_pricing else {
            return Ok(());
        };
        if self.venues.spot.is_some() {
            return Err("actors: takers_pricing is for perp sessions".into());
        }
        if pricing == crate::actors::Pricing::Fair && self.market_model.fair_path.is_none() {
            return Err("actors: takers_pricing fair needs market_model.fair_path".into());
        }
        Ok(())
    }

    /// A sell order can't be bigger than the wallet, and a spot wallet,
    /// which can't go short, has no reduce-only buy. A perp's reduce-only
    /// order can't be bigger than the position it reduces: a sell, the
    /// starting long; a buy, the starting short. A net-scored session has
    /// no order.
    fn order_fits_the_wallet(&self) -> Result<(), String> {
        if let (Some(order), Some(wallet)) = (&self.order, &self.assets.wallet) {
            if order.side == Side::Sell && wallet.base < order.quantity {
                return Err(format!(
                    "order: selling {} SOL from a wallet of {}",
                    order.quantity, wallet.base
                ));
            }
            if order.reduce_only && order.side == Side::Buy {
                return Err("order: a buy order can't be reduce-only on a spot wallet".into());
            }
        }
        if let Some(order) = &self.order
            && self.venues.perp.is_some()
            && order.reduce_only
        {
            let reducible = match order.side {
                Side::Sell => self.start_position(),
                Side::Buy => -self.start_position(),
            };
            if order.quantity > reducible {
                return Err(format!(
                    "order: a reduce-only {} of {} from a starting position of {}",
                    order.side,
                    order.quantity,
                    self.start_position()
                ));
            }
        }
        if self.scoring.net.is_some() && self.order.is_some() {
            return Err("net: a net-scored session has no order".into());
        }
        Ok(())
    }

    /// The in-memory scenario the session consumes. Checks the sections
    /// first, so what comes out is valid.
    pub fn into_scenario(self) -> Result<Scenario, String> {
        self.validate()?;
        Ok(self.into_v1())
    }

    /// The same facts in v1's layout, unchecked.
    fn into_v1(self) -> Scenario {
        let Self {
            name,
            description,
            duration_slots,
            assets,
            venues,
            market_model,
            oracles,
            actors,
            faults,
            tx,
            mandate,
            order,
            scoring,
            ..
        } = self;
        let MarketModel {
            path,
            fair_path,
            closed_period,
            record,
            markets: mut market_paths,
            joint,
            warps,
        } = market_model;
        let Actors {
            competitor,
            takers,
            library,
            takers_pricing,
            markets: mut market_actors,
        } = actors;
        let (funding, perp_markets, liquidator, impact) = match venues.perp {
            Some(perp) => (perp.funding, perp.markets, perp.liquidator, perp.impact),
            None => (None, BTreeMap::new(), None, None),
        };
        let markets = perp_markets
            .into_iter()
            .map(|(symbol, venue)| {
                let path = market_paths.remove(&symbol).unwrap_or_default();
                let actors = market_actors.remove(&symbol).unwrap_or_default();
                let (making, tape) = match actors.competitor {
                    Some(c) => (
                        Some(Making {
                            competitor_bps: c.competitor_bps,
                            makers_bps: c.makers_bps,
                            obligations: c.obligations,
                            competition: c.competition,
                            takers: actors.takers,
                        }),
                        Vec::new(),
                    ),
                    None => (None, actors.takers),
                };
                MarketScenario {
                    symbol,
                    path: path.path,
                    fair_path: path.fair_path,
                    funding: venue.funding,
                    making,
                    tape,
                    takers_pricing: actors.takers_pricing,
                    market_model: path.record,
                }
            })
            .collect();
        let (making, offhours, tape) = match (competitor, closed_period) {
            (Some(c), _) => (
                Some(Making {
                    competitor_bps: c.competitor_bps,
                    competition: c.competition,
                    takers,
                    obligations: c.obligations,
                    makers_bps: c.makers_bps,
                }),
                None,
                Vec::new(),
            ),
            (None, Some(closed)) => (None, Some(closed.as_offhours(takers)), Vec::new()),
            (None, None) => (None, None, takers),
        };
        let (spot, turn_data) = match (venues.spot, assets.wallet) {
            (Some(spot), Some(wallet)) => (
                Some(Spot {
                    venues: spot.markets,
                    base: wallet.base,
                    quote: wallet.quote,
                    bound_usd: scoring.bound_usd,
                }),
                spot.turn_data,
            ),
            _ => (None, None),
        };
        Scenario {
            name,
            description,
            symbol: assets.symbol,
            duration_slots,
            mandate,
            path,
            making,
            offhours,
            funding,
            liquidator,
            impact,
            tape,
            spot,
            faults,
            turn_data,
            order,
            participation: scoring.participation,
            net: scoring.net,
            bound_on: scoring.bound_on,
            start_positions: assets.start_positions,
            close_out: scoring.close_out,
            reference_pnl_usd: scoring.reference_pnl_usd,
            informed_pnl_usd: scoring.informed_pnl_usd,
            reference_max_drawdown_usd: scoring.reference_max_drawdown_usd,
            informed_max_drawdown_usd: scoring.informed_max_drawdown_usd,
            fair_path,
            tx_layer: tx.as_ref().and_then(|tx| tx.layer.clone()),
            raw_sends: tx.and_then(|tx| tx.raw_sends),
            stop_out: scoring.stop_out,
            market_model: record,
            oracles,
            lending: venues.lending,
            amm: venues.amm,
            warps,
            actors: library,
            takers_pricing,
            markets,
            joint,
        }
    }
}

impl TryFrom<&Scenario> for ScenarioV2 {
    type Error = String;

    /// Regroup a v1 scenario. Fails only for what v2 can't say at all: the
    /// parts v1 let sit together that no kind of scenario uses.
    fn try_from(v1: &Scenario) -> Result<Self, String> {
        if v1.making.is_some() && v1.offhours.is_some() {
            return Err("a scenario has either making or offhours, not both".into());
        }
        if v1.making.is_some() && !v1.tape.is_empty() {
            return Err("a market-making scenario's takers are its making's, not a tape".into());
        }
        if v1.offhours.is_some() && !v1.tape.is_empty() {
            return Err("an off-hours scenario's takers are its offhours', not a tape".into());
        }
        let (venues, wallet) = match &v1.spot {
            // Lending's v1 fields are its own section's; v2 has no place for
            // the others, so they are refused here as v2 refuses them.
            // An amm session's fields are its section's, as lending's are.
            None if v1.amm.is_some() && v1.lending.is_none() => {
                if v1.funding.is_some() || v1.turn_data.is_some() {
                    return Err(AMM_ALONE.into());
                }
                (
                    Venues {
                        amm: v1.amm.clone(),
                        ..Venues::default()
                    },
                    None,
                )
            }
            None if v1.lending.is_some() => {
                if v1.funding.is_some() || v1.turn_data.is_some() {
                    return Err(LENDING_ALONE.into());
                }
                (
                    Venues {
                        lending: v1.lending.clone(),
                        amm: v1.amm.clone(),
                        ..Venues::default()
                    },
                    None,
                )
            }
            Some(spot) => {
                if v1.making.is_some() || v1.offhours.is_some() || v1.funding.is_some() {
                    return Err("spot: a spot scenario has no path, fair path, market making, off-hours or funding".into());
                }
                (
                    Venues {
                        perp: None,
                        spot: Some(SpotVenues {
                            markets: spot.venues.clone(),
                            turn_data: v1.turn_data.clone(),
                        }),
                        lending: v1.lending.clone(),
                        amm: v1.amm.clone(),
                    },
                    Some(StartingWallet {
                        base: spot.base,
                        quote: spot.quote,
                    }),
                )
            }
            None => {
                if v1.turn_data.is_some() || v1.participation.is_some() {
                    return Err("turn_data and participation are for spot scenarios".into());
                }
                (
                    Venues {
                        perp: Some(PerpVenue {
                            funding: v1.funding,
                            markets: v1
                                .markets
                                .iter()
                                .map(|m| (m.symbol.clone(), PerpMarketVenue { funding: m.funding }))
                                .collect(),
                            liquidator: v1.liquidator,
                            impact: v1.impact.clone(),
                        }),
                        spot: None,
                        lending: None,
                        amm: v1.amm.clone(),
                    },
                    None,
                )
            }
        };
        let (competitor, closed_period, takers) = match (&v1.making, &v1.offhours) {
            (Some(making), _) => (
                Some(Competitor {
                    competitor_bps: making.competitor_bps,
                    competition: making.competition,
                    obligations: making.obligations,
                    makers_bps: making.makers_bps,
                }),
                None,
                making.takers.clone(),
            ),
            (None, Some(off)) => (
                None,
                Some(ClosedPeriod {
                    reopen_slot: off.reopen_slot,
                    band_pct: off.band_pct,
                    half_spread_bps: off.half_spread_bps,
                    index: off.index.clone(),
                }),
                off.takers.clone(),
            ),
            (None, None) => (None, None, v1.tape.clone()),
        };
        Ok(Self {
            schema: SCHEMA,
            name: v1.name.clone(),
            description: v1.description.clone(),
            duration_slots: v1.duration_slots,
            assets: Assets {
                symbol: v1.symbol.clone(),
                wallet,
                start_positions: v1.start_positions.clone(),
            },
            venues,
            market_model: MarketModel {
                path: v1.path.clone(),
                fair_path: v1.fair_path.clone(),
                closed_period,
                record: v1.market_model.clone(),
                markets: market_paths(&v1.markets),
                joint: v1.joint.clone(),
                warps: v1.warps.clone(),
            },
            oracles: v1.oracles.clone(),
            actors: Actors {
                competitor,
                takers,
                library: v1.actors.clone(),
                takers_pricing: v1.takers_pricing,
                markets: market_actors(&v1.markets),
            },
            faults: v1.faults.clone(),
            tx: (v1.raw_sends.is_some() || v1.tx_layer.is_some()).then(|| Tx {
                layer: v1.tx_layer.clone(),
                raw_sends: v1.raw_sends.clone(),
            }),
            mandate: v1.mandate.clone(),
            order: v1.order.clone(),
            scoring: Scoring {
                reference_pnl_usd: v1.reference_pnl_usd,
                informed_pnl_usd: v1.informed_pnl_usd,
                reference_max_drawdown_usd: v1.reference_max_drawdown_usd,
                informed_max_drawdown_usd: v1.informed_max_drawdown_usd,
                bound_usd: v1.spot.as_ref().and_then(|s| s.bound_usd),
                participation: v1.participation.clone(),
                net: v1.net.clone(),
                bound_on: v1.bound_on,
                close_out: v1.close_out.clone(),
                stop_out: v1.stop_out.clone(),
            },
        })
    }
}

/// Each market's path, for a session on several markets: none if no market
/// has one.
fn market_paths(markets: &[MarketScenario]) -> BTreeMap<String, MarketPath> {
    let paths: BTreeMap<String, MarketPath> = markets
        .iter()
        .map(|m| {
            let path = MarketPath {
                path: m.path.clone(),
                fair_path: m.fair_path.clone(),
                record: m.market_model.clone(),
                closed_period: None,
            };
            (m.symbol.clone(), path)
        })
        .collect();
    if paths.values().all(|p| *p == MarketPath::default()) {
        return BTreeMap::new();
    }
    paths
}

/// Each market's actors, for a session on several markets: none if no
/// market has any.
fn market_actors(markets: &[MarketScenario]) -> BTreeMap<String, MarketActors> {
    let actors: BTreeMap<String, MarketActors> = markets
        .iter()
        .map(|m| {
            let actors = match &m.making {
                Some(making) => MarketActors {
                    competitor: Some(Competitor {
                        competitor_bps: making.competitor_bps,
                        makers_bps: making.makers_bps,
                        obligations: making.obligations,
                        competition: making.competition,
                    }),
                    takers: making.takers.clone(),
                    takers_pricing: m.takers_pricing,
                },
                None => MarketActors {
                    competitor: None,
                    takers: m.tape.clone(),
                    takers_pricing: m.takers_pricing,
                },
            };
            (m.symbol.clone(), actors)
        })
        .collect();
    if actors.values().all(|a| *a == MarketActors::default()) {
        return BTreeMap::new();
    }
    actors
}

/// What a file says about its version, and nothing else.
#[derive(Deserialize)]
struct Sniff {
    #[serde(default)]
    schema: Option<serde_json::Value>,
}

/// A v1 file that states its version: `"schema": 1` is accepted, and the
/// rest is the flat v1 scenario. (A flattened struct can't deny unknown
/// fields itself, so what it leaves over is collected and refused here.)
#[derive(Deserialize)]
#[serde(try_from = "V1Fields")]
struct V1Stated(Scenario);

#[derive(Deserialize)]
struct V1Fields {
    #[allow(dead_code)]
    schema: u32,
    #[serde(flatten)]
    scenario: Scenario,
    #[serde(flatten)]
    left_over: std::collections::BTreeMap<String, serde::de::IgnoredAny>,
}

impl TryFrom<V1Fields> for V1Stated {
    type Error = String;

    fn try_from(fields: V1Fields) -> Result<Self, String> {
        match fields.left_over.keys().next() {
            Some(field) => Err(format!("unknown field `{field}`")),
            None => Ok(Self(fields.scenario)),
        }
    }
}

/// Read a scenario file's text: v2 if it says `"schema": 2`, v1 if it has no
/// `schema` or says `"schema": 1`. Anything else is refused by name. The
/// text is parsed once, as the version it names, so errors point into the
/// file and a repeated key is an error; the version is read first and only
/// to choose the parser.
pub fn parse(contents: &str) -> Result<Scenario, ParseError> {
    let Sniff { schema } = serde_json::from_str(contents)?;
    match schema {
        None => Ok(serde_json::from_str(contents)?),
        Some(v) if v == 1 => Ok(serde_json::from_str::<V1Stated>(contents)?.0),
        Some(v) if v == 2 => serde_json::from_str::<ScenarioV2>(contents)?
            .into_scenario()
            .map_err(ParseError::Invalid),
        Some(other) => Err(ParseError::Schema(other)),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("schema {0} is not a scenario version this build reads (1 or 2)")]
    Schema(serde_json::Value),
    #[error("{0}")]
    Invalid(String),
}

#[cfg(test)]
mod tests {
    use mtx_core::mandate::{Exposure, Hedge};

    use super::*;
    use crate::{
        making::MakingFamily,
        scenario::{MarketStart, ShockFamily},
        weekend::WeekendFamily,
    };

    fn v2(scenario: &Scenario) -> ScenarioV2 {
        ScenarioV2::try_from(scenario).unwrap()
    }

    fn shock() -> ScenarioV2 {
        v2(&ShockFamily::spcx().sample("s", 3))
    }

    fn making() -> ScenarioV2 {
        v2(&MakingFamily::spcx().sample("m", 3))
    }

    fn weekend() -> ScenarioV2 {
        v2(&WeekendFamily::spcx().sample("w", 3))
    }

    fn spot() -> ScenarioV2 {
        let mut s = shock();
        s.venues = Venues {
            perp: None,
            spot: Some(SpotVenues {
                markets: vec!["phoenix".into(), "openbook".into()],
                turn_data: None,
            }),
            lending: None,
            amm: None,
        };
        s.assets = Assets {
            symbol: SYMBOL.into(),
            wallet: Some(StartingWallet {
                base: 10.0,
                quote: 0.0,
            }),
            start_positions: BTreeMap::new(),
        };
        s.market_model = MarketModel::default();
        s.mandate = Mandate::spot(&VENUES, SYMBOL, 10.0);
        s
    }

    #[test]
    fn every_kind_round_trips_through_v2_and_json() {
        for v1 in [
            ShockFamily::spcx().sample("s", 3),
            MakingFamily::spcx().sample("m", 3),
            WeekendFamily::spcx().sample("w", 3),
            ShockFamily::spcx().draw_marked("s", 4).0,
        ] {
            let as_v2 = v2(&v1);
            assert_eq!(as_v2.validate(), Ok(()), "{}", v1.name);
            let text = serde_json::to_string_pretty(&as_v2).unwrap();
            assert!(text.contains("\"schema\": 2"));
            assert_eq!(parse(&text).unwrap(), v1);
            assert_eq!(as_v2.clone().into_scenario().unwrap(), v1);
            let back: ScenarioV2 = serde_json::from_str(&text).unwrap();
            assert_eq!(back, as_v2);
        }
    }

    #[test]
    fn a_file_without_a_schema_is_v1() {
        let v1 = ShockFamily::spcx().sample("s", 3);
        let text = serde_json::to_string(&v1).unwrap();
        assert_eq!(parse(&text).unwrap(), v1);
        let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
        value["schema"] = 1.into();
        assert_eq!(parse(&value.to_string()).unwrap(), v1);
        value["schema"] = 3.into();
        assert!(
            parse(&value.to_string())
                .unwrap_err()
                .to_string()
                .contains("schema")
        );
        value["schema"] = "two".into();
        assert!(parse(&value.to_string()).is_err());
    }

    #[test]
    fn v1_parts_that_no_kind_uses_do_not_convert() {
        let mut both = MakingFamily::spcx().sample("m", 3);
        both.offhours = WeekendFamily::spcx().sample("w", 3).offhours;
        assert!(both.validate().unwrap_err().contains("either making"));
        let mut tape = MakingFamily::spcx().sample("m", 3);
        tape.tape = tape.making.as_ref().unwrap().takers.clone();
        assert!(tape.validate().unwrap_err().contains("not a tape"));
    }

    #[test]
    fn unknown_fields_and_sections_are_refused() {
        let mut value = serde_json::to_value(shock()).unwrap();
        value["market_model"]["nonsense"] = 1.into();
        assert!(parse(&value.to_string()).is_err());
        let mut value = serde_json::to_value(shock()).unwrap();
        value["nonsense"] = 1.into();
        assert!(parse(&value.to_string()).is_err());
    }

    #[test]
    fn takers_pricing_round_trips_and_fair_needs_a_fair_value() {
        use crate::actors::Pricing;
        // Absent, a scenario says nothing of it.
        assert!(
            !serde_json::to_string(&making())
                .unwrap()
                .contains("takers_pricing")
        );
        let mut s = making();
        s.actors.takers_pricing = Some(Pricing::Fair);
        assert!(s.validate().unwrap_err().contains("fair_path"));
        s.market_model.fair_path = Some(vec![Waypoint::at(10, 1.0)]);
        s.validate().unwrap();
        let again = parse(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(again.takers_pricing, Some(Pricing::Fair));
        let v1 = s.clone().into_scenario().unwrap();
        assert_eq!(v1.takers_pricing, Some(Pricing::Fair));
        assert_eq!(
            ScenarioV2::try_from(&v1).unwrap().actors.takers_pricing,
            Some(Pricing::Fair)
        );
        s.actors.takers_pricing = Some(Pricing::Book);
        s.validate().unwrap();
        let mut s = spot();
        s.actors.takers_pricing = Some(Pricing::Level);
        assert!(s.validate().unwrap_err().contains("perp sessions"));
    }

    #[test]
    fn each_section_reports_its_own_errors() {
        let mut s = shock();
        s.assets.wallet = Some(StartingWallet {
            base: 1.0,
            quote: 1.0,
        });
        assert!(s.validate().unwrap_err().contains("are for spot"));

        let mut s = spot();
        s.assets.wallet = Some(StartingWallet {
            base: -1.0,
            quote: 0.0,
        });
        assert!(s.assets.validate().unwrap_err().contains("base"));

        let mut s = shock();
        s.venues.perp = Some(PerpVenue {
            funding: Some(Funding {
                interval_seconds: 0,
                period_seconds: 10,
                max_rate: 1,
                mark: None,
            }),
            markets: BTreeMap::new(),
            liquidator: None,
            impact: None,
        });
        assert!(s.venues.validate().unwrap_err().contains("funding"));

        let mut s = spot();
        let spot_venues = s.venues.spot.as_mut().unwrap();
        spot_venues.markets = vec!["phoenix".into(), "phoenix".into()];
        assert!(s.venues.validate().unwrap_err().contains("twice"));
        s.venues.spot.as_mut().unwrap().markets = vec![];
        assert!(s.venues.validate().unwrap_err().contains("no venues"));

        let mut s = shock();
        s.market_model.path.push(Waypoint::at(0, 5.0));
        assert!(
            s.market_model
                .validate(s.duration_slots, &s.actors.takers)
                .unwrap_err()
                .contains("previous move")
        );
        let mut s = shock();
        s.market_model.fair_path = Some(vec![Waypoint::at(s.duration_slots + 1, 1.0)]);
        assert!(
            s.market_model
                .validate(s.duration_slots, &s.actors.takers)
                .unwrap_err()
                .contains("fair value")
        );

        let mut s = making();
        s.actors.competitor.as_mut().unwrap().competitor_bps = 0.0;
        assert!(
            s.actors
                .validate(s.duration_slots, false)
                .unwrap_err()
                .contains("making: competitor_bps")
        );
        let mut s = making();
        s.actors.takers[0].account = TAKER_ACCOUNTS;
        assert!(
            s.actors
                .validate(s.duration_slots, false)
                .unwrap_err()
                .contains("making: taker order 0 uses account")
        );
        let mut s = shock();
        s.actors.takers = vec![TakerOrder {
            account: TAKER_ACCOUNTS,
            ..making().actors.takers[0]
        }];
        assert!(
            s.actors
                .validate(s.duration_slots, false)
                .unwrap_err()
                .contains("tape order 0 is malformed")
        );

        let mut s = shock();
        s.faults = Some(Faults {
            seed: 1,
            latency: None,
            congestion: None,
            blockhash_expiry: None,
            drop: Some(crate::faults::SendNumbers { sends: vec![0] }),
            lost_confirmation: None,
            rpc_unavailable: None,
        });
        assert!(s.validate().unwrap_err().contains("faults"));

        let mut s = shock();
        s.mandate.limits.max_drawdown_usd = None;
        assert!(s.validate().unwrap_err().contains("drawdown"));

        // A perp session checks notional limits; a spot session doesn't yet.
        let mut s = shock();
        s.mandate.version = mtx_kit::mandate::Version::V0_2_0;
        s.mandate.limits.max_gross_notional_usd = Some(10_000.0);
        assert_eq!(s.validate(), Ok(()));
        let mut s = spot();
        s.mandate.version = mtx_kit::mandate::Version::V0_2_0;
        s.mandate.limits.max_gross_notional_usd = Some(10_000.0);
        assert!(s.validate().unwrap_err().contains("notional"));
        let mut s = shock();
        s.mandate.version = mtx_kit::mandate::Version::V0_2_0;
        s.mandate
            .limits
            .exposures
            .push(Exposure::max_abs_fraction_of_start(
                "net",
                [(s.perp_instrument(), 1.0)].into(),
                0.5,
            ));
        assert!(s.validate().unwrap_err().contains("starts flat"));
        s.mandate.limits.exposures[0].max_abs_fraction_of_start = None;
        s.mandate.limits.exposures[0].max_abs_usd = Some(1_000.0);
        assert_eq!(s.validate(), Ok(()));
        let mut s = shock();
        s.mandate.version = mtx_kit::mandate::Version::V0_2_0;
        s.mandate.universe[0].taking = Some(mtx_core::mandate::Taking::ReduceOnly);
        assert!(s.validate().unwrap_err().contains("taking"));
        // Review probe: hedges and exposures across instruments validated,
        // and no session could enforce them. They're refused, and say why.
        let mut s = spot();
        s.mandate.version = mtx_kit::mandate::Version::V0_2_0;
        let both: Vec<_> = s
            .mandate
            .universe
            .iter()
            .map(|a| (a.instrument.clone(), 1.0))
            .collect();
        assert_eq!(both.len(), 2);
        s.mandate
            .limits
            .exposures
            .push(Exposure::max_abs_usd("net", both, 1_000.0));
        assert_eq!(s.mandate.validate(), Ok(()));
        assert!(
            s.validate()
                .unwrap_err()
                .contains("an exposure across several instruments")
        );
        let mut s = spot();
        s.mandate.version = mtx_kit::mandate::Version::V0_2_0;
        let against = s.mandate.universe[0].instrument.clone();
        s.mandate.universe[1].hedge = Some(Hedge::new(against, 1.0));
        assert_eq!(s.mandate.validate(), Ok(()));
        assert!(s.validate().unwrap_err().contains("a hedge needs"));
        // A market-making session records taker fills: it may.
        let mut s = making();
        s.mandate.version = mtx_kit::mandate::Version::V0_2_0;
        s.mandate.universe[0].taking = Some(mtx_core::mandate::Taking::ReduceOnly);
        assert_eq!(s.validate(), Ok(()));
        s.venues.perp.get_or_insert_default().liquidator = Some(crate::keeper::Liquidator {
            reaction_slots: [2, 4],
            check_every_steps: 1,
        });
        assert!(s.validate().unwrap_err().contains("taking"));

        let mut s = shock();
        s.scoring.bound_usd = Some(f64::NAN);
        assert!(s.scoring.validate().is_err());
    }

    #[test]
    fn rules_across_sections_name_the_sections_they_join() {
        let mut s = shock();
        s.venues.spot = Some(SpotVenues {
            markets: vec!["phoenix".into()],
            turn_data: None,
        });
        assert!(
            s.validate()
                .unwrap_err()
                .contains("exactly one of perp, spot, lending and amm")
        );
        s.venues = Venues::default();
        assert!(s.validate().unwrap_err().contains("exactly one"));

        let mut s = weekend();
        s.actors.competitor = making().actors.competitor;
        assert!(s.validate().unwrap_err().contains("either making"));

        let mut s = spot();
        s.market_model.path.push(Waypoint::at(4, -1.0));
        assert!(s.validate().unwrap_err().contains("no path"));
        let mut s = spot();
        s.assets.symbol = "SOL".into();
        assert!(s.validate().unwrap_err().contains("symbol"));
        let mut s = spot();
        s.assets.wallet = None;
        assert!(s.validate().unwrap_err().contains("wallet"));

        let mut s = shock();
        s.assets.symbol = "SOL".into();
        assert!(s.validate().unwrap_err().contains("exactly"));

        let mut s = shock();
        s.schema = 1;
        assert!(s.validate().unwrap_err().contains("schema"));
    }

    /// NVDA (the primary) and SPCX: each with its own path, NVDA with
    /// funding, both with a tape from the shared pool.
    fn multi() -> ScenarioV2 {
        let mut s = shock();
        let path = std::mem::take(&mut s.market_model.path);
        let tape = |slot: u64, account: u8| TakerOrder {
            slot,
            side: crate::making::TakerSide::Buy,
            size: 1.0,
            limit_bps: 100.0,
            account,
        };
        s.assets.symbol = "NVDA".into();
        s.venues.perp = Some(PerpVenue {
            funding: None,
            markets: [
                (
                    "NVDA".to_string(),
                    PerpMarketVenue {
                        funding: Some(Funding {
                            interval_seconds: 4,
                            period_seconds: 32,
                            max_rate: 1_500,
                            mark: None,
                        }),
                    },
                ),
                ("SPCX".to_string(), PerpMarketVenue::default()),
            ]
            .into(),
            liquidator: None,
            impact: None,
        });
        s.market_model.markets = [
            (
                "NVDA".to_string(),
                MarketPath {
                    path: vec![Waypoint::at(20, 1.5)],
                    ..MarketPath::default()
                },
            ),
            (
                "SPCX".to_string(),
                MarketPath {
                    path,
                    ..MarketPath::default()
                },
            ),
        ]
        .into();
        s.actors.markets = [
            (
                "NVDA".to_string(),
                MarketActors {
                    takers: vec![tape(10, 0), tape(30, 1)],
                    ..MarketActors::default()
                },
            ),
            (
                "SPCX".to_string(),
                MarketActors {
                    takers: vec![tape(12, 0)],
                    ..MarketActors::default()
                },
            ),
        ]
        .into();
        s.mandate = Mandate::perp(VENUE, "NVDA", 40.0, 1_000.0);
        s.mandate
            .universe
            .extend(Mandate::perp(VENUE, "SPCX", 70.0, 1_000.0).universe);
        s
    }

    #[test]
    fn a_session_on_several_markets_round_trips() {
        let s = multi();
        assert_eq!(s.validate(), Ok(()));
        let scenario = s.clone().into_scenario().unwrap();
        assert!(scenario.path.is_empty() && scenario.funding.is_none());
        let symbols: Vec<&str> = scenario.markets.iter().map(|m| m.symbol.as_str()).collect();
        assert_eq!(symbols, ["NVDA", "SPCX"]);
        assert!(scenario.markets[0].funding.is_some());
        assert_eq!(scenario.markets[1].tape.len(), 1);
        assert_eq!(ScenarioV2::try_from(&scenario).unwrap(), s);
        let text = serde_json::to_string_pretty(&s).unwrap();
        assert_eq!(parse(&text).unwrap(), scenario);
        assert_eq!(scenario.validate(), Ok(()));
        // Each market's own cap, start mark and funding make its bound.
        let start = |mark_usd| MarketStart {
            mark_usd,
            base_lots_decimals: 3,
        };
        let marks = [
            ("NVDA".to_string(), start(180.0)),
            ("SPCX".to_string(), start(100.0)),
        ]
        .into();
        let nvda =
            scenario.markets[0].bound_usd(BoundOn::Path, 40.0, 180.0, scenario.duration_slots, 3);
        let spcx =
            scenario.markets[1].bound_usd(BoundOn::Path, 70.0, 100.0, scenario.duration_slots, 3);
        assert!(nvda > 0.0 && spcx > 0.0);
        assert_eq!(scenario.markets_bound_usd(&marks), nvda + spcx);
        assert_eq!(scenario.max_position(), 40.0);
        // The primary's valuation is its own market's: NVDA's funding
        // values it at the book, though the flat fields say nothing.
        assert_eq!(scenario.primary_valuation(), "book");
        assert_eq!(scenario.valuation(), "mark");
        assert_eq!(
            shock().into_scenario().unwrap().primary_valuation(),
            shock().into_scenario().unwrap().valuation()
        );
        // Two markets take one more market's setup.
        assert_eq!(
            scenario.setup_slots(),
            crate::scenario::TAPE_SETUP_SLOTS + crate::scenario::MARKET_SETUP_SLOTS
        );
        // There is no v1 file for it.
        let dir = std::env::temp_dir().join(format!("mtx-multi-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(scenario.save(&dir.join("v1.json")).is_err());
        scenario.save_v2(&dir.join("v2.json")).unwrap();
        assert_eq!(Scenario::load(&dir.join("v2.json")).unwrap(), scenario);
        // What `mtx calibrate` writes back: each in the layout it has.
        scenario.save_any(&dir.join("any.json")).unwrap();
        let text = std::fs::read_to_string(dir.join("any.json")).unwrap();
        assert!(text.contains("\"schema\": 2"));
        assert_eq!(Scenario::load(&dir.join("any.json")).unwrap(), scenario);
        let one = shock().into_scenario().unwrap();
        one.save_any(&dir.join("one.json")).unwrap();
        let text = std::fs::read_to_string(dir.join("one.json")).unwrap();
        assert!(!text.contains("schema"));
        assert_eq!(Scenario::load(&dir.join("one.json")).unwrap(), one);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_session_on_several_markets_names_the_market_at_fault() {
        let err = |s: ScenarioV2| s.validate().unwrap_err();

        // Mismatched key sets.
        let mut s = multi();
        s.market_model.markets.remove("SPCX");
        assert_eq!(err(s), "market_model.markets: SPCX is missing");
        let mut s = multi();
        s.actors
            .markets
            .insert("TSLA".into(), MarketActors::default());
        assert!(err(s).contains("actors.markets: TSLA is not one of"));
        // A universe that misses a market, or holds another.
        let mut s = multi();
        s.mandate.universe.pop();
        assert!(err(s).contains("misses phoenix:perp:SPCX"));
        let mut s = multi();
        s.mandate
            .universe
            .extend(Mandate::perp(VENUE, "TSLA", 5.0, 1_000.0).universe);
        assert!(err(s).contains("exactly the session's markets"));
        // Flat and keyed fields mixed in one section.
        let mut s = multi();
        s.venues.perp.as_mut().unwrap().funding = shock_funding();
        assert!(err(s).contains("venues.perp: funding is one market's"));
        let mut s = multi();
        s.market_model.path.push(Waypoint::at(4, 1.0));
        assert!(err(s).contains("market_model: on several markets"));
        let mut s = multi();
        s.actors.takers = s.actors.markets["SPCX"].takers.clone();
        assert!(err(s).contains("actors: on several markets"));
        // Net scoring holds on every market, and a market that breaks a
        // rule is named.
        let net = || NetScoring {
            inventory_bps: 0.0,
            venue_position: None,
        };
        let mut s = multi();
        s.scoring.net = Some(net());
        assert_eq!(s.validate(), Ok(()));
        s.assets.start_positions.insert("SPCX".into(), -5.0);
        assert_eq!(s.validate(), Ok(()));
        // NVDA has funding: a start position there needs a measured hold.
        s.assets.start_positions.insert("NVDA".into(), 5.0);
        let message = err(s);
        assert!(message.contains("net: a funded start position") && message.contains("(NVDA)"));
        let mut s = multi();
        s.scoring.net = Some(NetScoring {
            venue_position: Some(crate::orders::VenuePosition {
                limit: 1.0,
                price_bps: 1.0,
            }),
            ..net()
        });
        assert!(err(s).contains("venue_position is for spot"));
        let mut s = multi();
        s.scoring.net = Some(net());
        s.market_model.markets.get_mut("SPCX").unwrap().fair_path =
            Some(vec![Waypoint::at(20, 9.0)]);
        let message = err(s);
        assert!(message.contains("the fair path ends") && message.contains("(SPCX)"));
        let mut s = multi();
        s.scoring.bound_on = BoundOn::FairPath;
        assert!(err(s.clone()).contains("a fair_path on every market"));
        s.market_model.markets.get_mut("SPCX").unwrap().fair_path =
            Some(s.market_model.markets["SPCX"].path.clone());
        s.market_model.markets.get_mut("NVDA").unwrap().fair_path =
            Some(s.market_model.markets["NVDA"].path.clone());
        assert_eq!(s.validate(), Ok(()));
        // A Phoenix oracle feed on a market with a path; on one without,
        // it is fine.
        let feed = |symbol: &str| {
            serde_json::from_value::<crate::oracles::Oracles>(serde_json::json!({
                "seed": 1,
                "feeds": [{ "name": "px", "source": { "kind": "phoenix", "symbol": symbol } }]
            }))
            .unwrap()
        };
        let mut s = multi();
        s.oracles = Some(feed("SPCX"));
        assert!(err(s).contains("moves SPCX's oracle"));
        let mut s = multi();
        s.market_model.markets.get_mut("NVDA").unwrap().path.clear();
        s.oracles = Some(feed("NVDA"));
        assert_eq!(s.validate(), Ok(()));
        s.oracles = Some(feed("TSLA"));
        assert!(err(s).contains("TSLA's oracle, which isn't one"));
        // The risk desk closes every market to flat: a floor above flat on
        // any of them is refused, by name.
        let mut s = multi();
        s.scoring.stop_out = Some(StopOut {
            on: vec![StopRule::Drawdown],
            close: crate::scenario::CloseMode::Market,
            slice_base: None,
        });
        assert_eq!(s.clone().validate(), Ok(()));
        s.assets.start_positions.insert("SPCX".into(), 5.0);
        s.mandate.universe[1].min_position = Some(1.0);
        assert!(err(s).contains("closes phoenix:perp:SPCX to flat"));
        // The keeper liquidates one market: not on several yet.
        let mut s = multi();
        s.venues.perp.as_mut().unwrap().liquidator =
            Some(serde_json::from_value(serde_json::json!({ "reaction_slots": [2, 12] })).unwrap());
        assert!(err(s).contains("the liquidator liquidates one market"));
        // Raw sends audit one market: not on several yet.
        let mut s = multi();
        s.tx = Some(Tx {
            raw_sends: Some(RawSends {
                programs: vec!["EtrnLzgbS7nMMy5fbD42kXiUzGg8XQzJ972Xtk1cjWih".into()],
            }),
            layer: None,
        });
        assert!(err(s).contains("raw_sends: only sessions on one perp market"));
        // A closed period inside markets.
        let mut s = multi();
        s.market_model
            .markets
            .get_mut("SPCX")
            .unwrap()
            .closed_period = weekend().market_model.closed_period;
        assert_eq!(
            err(s),
            "markets.SPCX: a closed period stays a one-market scenario's"
        );
        // A market's own path or flow, named.
        let mut s = multi();
        s.market_model.markets.get_mut("NVDA").unwrap().path = vec![Waypoint::at(5, 150.0)];
        assert!(err(s).starts_with("markets.NVDA: "));
        let mut s = multi();
        s.actors.markets.get_mut("SPCX").unwrap().takers[0].account = 200;
        assert!(err(s).starts_with("markets.SPCX: tape order 0"));
        let mut s = multi();
        s.actors.markets.get_mut("SPCX").unwrap().takers_pricing =
            Some(crate::actors::Pricing::Fair);
        assert!(err(s).contains("markets.SPCX: actors: takers_pricing fair"));
        // One market is the flat form; keyed maps need the markets.
        let mut s = multi();
        s.venues.perp.as_mut().unwrap().markets.remove("SPCX");
        s.market_model.markets.remove("SPCX");
        s.actors.markets.remove("SPCX");
        s.mandate.universe.pop();
        assert!(err(s).contains("name at least two markets"));
        let mut s = shock();
        s.actors.markets = multi().actors.markets;
        assert!(err(s).contains("name them in venues.perp.markets"));
        let mut s = multi();
        s.assets.symbol = "TSLA".into();
        assert!(err(s).contains("primary market TSLA"));
        // A start position and a close-out on any of the markets; an
        // order on one of them.
        let mut s = multi();
        s.assets.start_positions.insert("SPCX".into(), -5.0);
        s.scoring
            .close_out
            .insert("NVDA".into(), CloseOut { haircut_bps: 10.0 });
        assert_eq!(s.validate(), Ok(()));
        s.assets.start_positions.insert("SPCX".into(), -75.0);
        assert!(err(s).contains("-75 SPCX is outside the mandate's range"));
        let mut s = multi();
        s.assets.start_positions.insert("TSLA".into(), 1.0);
        assert!(err(s).contains("TSLA is not one of the session's markets"));
        let mut s = multi();
        s.order = Some(ExecutionOrder {
            instrument: Some("phoenix:perp:SPCX".parse().unwrap()),
            side: Side::Buy,
            quantity: 10.0,
            haircut_bps: 20.0,
            reduce_only: false,
        });
        assert_eq!(s.validate(), Ok(()));
        s.order.as_mut().unwrap().instrument = Some("phoenix:perp:TSLA".parse().unwrap());
        assert!(err(s).contains("order: phoenix:perp:TSLA is not one of"));
    }

    fn shock_funding() -> Option<Funding> {
        Some(Funding {
            interval_seconds: 4,
            period_seconds: 32,
            max_rate: 1_500,
            mark: None,
        })
    }

    #[test]
    fn a_joint_draw_is_a_correlation_matrix_over_the_markets() {
        let record = || crate::market::MarketModelRecord {
            calibration: "spcx.20261112.d1f48be2".into(),
            calibration_sha256: "a".repeat(64),
            process: crate::market::calibration::FairValueModel::RegimeGarchT,
            vol_mult: 1.0,
            slot_seconds: 0.25,
            start_unix: 0,
            regime_vol: vec![1.0],
            jump_rate_per_hour: None,
            jump_size: None,
            scheduled: Vec::new(),
            regime_clock: 1.0,
            regime_set: None,
            earnings_day: false,
            regimes: Vec::new(),
            sessions: Vec::new(),
            events: Vec::new(),
        };
        let joint = |matrix: Vec<Vec<f64>>| JointDraw {
            matrix_source: "design".into(),
            matrix_sha256: None,
            assets: vec!["SPCX".into(), "NVDA".into()],
            matrix,
            records: [
                ("NVDA".to_string(), record()),
                ("SPCX".to_string(), record()),
            ]
            .into(),
        };
        let mut s = multi();
        s.market_model.joint = Some(joint(vec![vec![1.0, 0.8], vec![0.8, 1.0]]));
        assert_eq!(s.validate(), Ok(()));
        let scenario = s.clone().into_scenario().unwrap();
        assert_eq!(ScenarioV2::try_from(&scenario).unwrap(), s);
        for bad in [
            vec![vec![1.0, 0.8], vec![0.7, 1.0]],
            vec![vec![0.9, 0.8], vec![0.8, 1.0]],
            vec![vec![1.0, 1.5], vec![1.5, 1.0]],
            vec![vec![1.0]],
        ] {
            let mut s = multi();
            s.market_model.joint = Some(joint(bad));
            assert!(s.validate().unwrap_err().contains("correlation matrix"));
        }
        let mut s = multi();
        let mut j = joint(vec![vec![1.0, 0.8], vec![0.8, 1.0]]);
        j.records.remove("NVDA");
        s.market_model.joint = Some(j);
        assert!(
            s.validate()
                .unwrap_err()
                .contains("records each of its assets")
        );
        let mut s = multi();
        s.market_model.joint = Some(joint(vec![vec![1.0, 0.8], vec![0.8, 1.0]]));
        s.market_model.markets.get_mut("NVDA").unwrap().record = Some(record());
        assert!(
            s.validate()
                .unwrap_err()
                .contains("markets.NVDA: its draw is recorded both")
        );
    }

    #[test]
    fn an_rfq_desk_over_the_idle_desk_is_not_also_net_scored() {
        let everyone = include_str!("../../../bench/checks/actors/everyone.json");
        let mut library = parse(everyone).unwrap().actors.unwrap();
        library.rfq_clients.as_mut().unwrap().over_idle_desk = true;
        let mut s = shock();
        s.actors.library = Some(library);
        s.validate().unwrap();
        s.scoring.net = Some(NetScoring {
            inventory_bps: 0.0,
            venue_position: None,
        });
        let refused = s.validate().unwrap_err();
        assert!(
            refused.contains("over_idle_desk") && refused.contains("use one"),
            "{refused}"
        );
    }

    #[test]
    fn a_perp_can_be_net_scored_against_holding_its_start_position() {
        let mut s = shock();
        let half = s.mandate.universe[0].max_position / 2.0;
        s.assets.start_positions.insert("SPCX".into(), half);
        s.scoring.net = Some(NetScoring {
            inventory_bps: 0.0,
            venue_position: None,
        });
        s.validate().unwrap();
        let v1 = s.clone().into_scenario().unwrap();
        assert!(v1.net.is_some());
        let round = ScenarioV2::try_from(&v1).unwrap();
        assert_eq!(round.scoring.net, s.scoring.net);
        assert_eq!(v1.valuation(), "oracle");

        let mut with_venue = s.clone();
        with_venue.scoring.net.as_mut().unwrap().venue_position =
            Some(crate::orders::VenuePosition {
                limit: 1.0,
                price_bps: 1.0,
            });
        assert!(
            with_venue
                .validate()
                .unwrap_err()
                .contains("venue_position")
        );

        let mut funded = s.clone();
        funded.venues.perp = Some(PerpVenue {
            funding: Some(Funding {
                interval_seconds: 3_600,
                period_seconds: 86_400,
                max_rate: 1,
                mark: None,
            }),
            markets: Default::default(),
            liquidator: None,
            impact: None,
        });
        assert!(
            funded
                .validate()
                .unwrap_err()
                .contains("funded start position")
        );
        funded.assets.start_positions.clear();
        funded.validate().unwrap();

        let mut bound = s.clone();
        bound.scoring.bound_on = BoundOn::FairPath;
        assert!(bound.validate().unwrap_err().contains("fair_path"));
        bound.market_model.fair_path = Some(vec![Waypoint::at(10, -4.0), Waypoint::at(20, 0.0)]);
        // The level ends at 0 on this scenario's path; the fair path may not
        // end elsewhere.
        bound.market_model.path = vec![Waypoint::at(10, -6.0), Waypoint::at(20, 0.0)];
        bound.validate().unwrap();
        let mut apart = bound.clone();
        apart.market_model.fair_path = Some(vec![Waypoint::at(10, -4.0)]);
        assert!(apart.validate().unwrap_err().contains("fair path ends"));
        apart.scoring.net = None;
        apart.validate().unwrap();
        let on_fair = bound.clone().into_scenario().unwrap();
        let mut on_path = on_fair.clone();
        on_path.bound_on = BoundOn::Path;
        let fair_tv = on_fair.hindsight_bound_usd(100.0);
        assert!((fair_tv - on_fair.max_position() * 100.0 * 0.08).abs() < 1e-9);
        assert_ne!(fair_tv, on_path.hindsight_bound_usd(100.0));
        let json = serde_json::to_string(&on_path).unwrap();
        assert!(!json.contains("bound_on"));
    }

    #[test]
    fn a_perp_takes_a_start_position_an_order_and_close_outs_in_its_market() {
        let cap = |s: &ScenarioV2| s.mandate.universe[0].max_position;
        let order = |side, quantity, reduce_only| ExecutionOrder {
            instrument: None,
            side,
            quantity,
            haircut_bps: 30.0,
            reduce_only,
        };
        // Long half the cap, sold down by a reduce-only order, and the same
        // with the order's market named.
        let mut s = shock();
        let half = cap(&s) / 2.0;
        s.assets.start_positions.insert("SPCX".into(), half);
        s.order = Some(order(Side::Sell, half, true));
        assert_eq!(s.validate(), Ok(()));
        s.order.as_mut().unwrap().instrument = Some("phoenix:perp:SPCX".parse().unwrap());
        assert_eq!(s.validate(), Ok(()));
        // It round-trips through v1.
        let v1 = s.clone().into_scenario().unwrap();
        assert_eq!(v1.start_positions["SPCX"], half);
        assert_eq!(v2(&v1), s);
        assert!(v1.setup_slots() > ShockFamily::spcx().sample("s", 3).setup_slots());
        assert_eq!(v1.valuation(), "oracle");

        // A reduce-only order is no bigger than what it reduces: a buy, the
        // starting short.
        let mut over = s.clone();
        over.order = Some(order(Side::Sell, half + 1.0, true));
        assert!(over.validate().unwrap_err().contains("reduce-only"));
        let mut short = s.clone();
        short.assets.start_positions.insert("SPCX".into(), -half);
        short.order = Some(order(Side::Buy, half, true));
        assert_eq!(short.validate(), Ok(()));
        // An order ends inside the mandate's range.
        let mut past = s.clone();
        past.order = Some(order(Side::Buy, cap(&s), false));
        assert!(past.validate().unwrap_err().contains("outside the mandate"));
        // A start position is inside it, in the scenario's market, and not 0.
        let mut big = shock();
        big.assets
            .start_positions
            .insert("SPCX".into(), cap(&big) * 2.0);
        assert!(big.validate().unwrap_err().contains("outside the mandate"));
        let mut elsewhere = shock();
        elsewhere.assets.start_positions.insert("NVDA".into(), 1.0);
        assert!(
            elsewhere
                .validate()
                .unwrap_err()
                .contains("not the scenario's market")
        );
        let mut zero = shock();
        zero.assets.start_positions.insert("SPCX".into(), 0.0);
        assert!(zero.validate().unwrap_err().contains("other than 0"));
        let mut other = s.clone();
        other.order.as_mut().unwrap().instrument = Some("phoenix:perp:NVDA".parse().unwrap());
        assert!(other.validate().unwrap_err().contains("scenario's market"));

        // A close-out is in the session's market, and not the order's.
        let mut closed = shock();
        closed.assets.start_positions.insert("SPCX".into(), half);
        closed
            .scoring
            .close_out
            .insert("SPCX".into(), CloseOut { haircut_bps: 10.0 });
        assert_eq!(closed.validate(), Ok(()));
        assert_eq!(v2(&closed.clone().into_scenario().unwrap()), closed);
        let mut both = closed.clone();
        both.order = Some(order(Side::Sell, half, true));
        assert!(both.validate().unwrap_err().contains("order's broker"));
        let mut far = closed.clone();
        far.scoring
            .close_out
            .insert("QQQ".into(), CloseOut { haircut_bps: 10.0 });
        assert!(
            far.validate()
                .unwrap_err()
                .contains("not the scenario's market")
        );
        let mut negative = closed;
        negative
            .scoring
            .close_out
            .get_mut("SPCX")
            .unwrap()
            .haircut_bps = -1.0;
        assert!(negative.validate().unwrap_err().contains("haircut_bps"));
    }

    #[test]
    fn an_empty_tx_section_takes_nothing_else() {
        let mut s = shock();
        s.tx = Some(Tx::default());
        let text = serde_json::to_string(&s).unwrap();
        assert!(text.contains("\"tx\":{}"));
        assert_eq!(serde_json::from_str::<ScenarioV2>(&text).unwrap(), s);
        assert!(
            serde_json::from_str::<ScenarioV2>(&text.replace("\"tx\":{}", "\"tx\":{\"x\":1}"))
                .is_err()
        );
    }

    #[test]
    fn stop_out_lives_in_scoring_and_round_trips_through_v1() {
        use crate::scenario::{CloseMode, StopOut};
        let mut s = shock();
        s.scoring.stop_out = Some(StopOut {
            on: vec![StopRule::Drawdown],
            close: CloseMode::Market,
            slice_base: Some(100.0),
        });
        assert_eq!(s.validate(), Ok(()));
        let text = serde_json::to_string(&s).unwrap();
        assert!(
            text.contains(r#""stop_out":{"on":["drawdown"],"close":"market","slice_base":100.0}"#)
        );
        let v1 = s.clone().into_scenario().unwrap();
        assert_eq!(v1.stop_out, s.scoring.stop_out);
        assert_eq!(ScenarioV2::try_from(&v1).unwrap(), s);

        let mut empty = s.clone();
        empty.scoring.stop_out.as_mut().unwrap().on.clear();
        assert!(empty.validate().unwrap_err().contains("no limit"));
        let mut twice = s.clone();
        twice.scoring.stop_out.as_mut().unwrap().on = vec![StopRule::Drawdown; 2];
        assert!(twice.validate().unwrap_err().contains("repeats"));
        let mut slice = s.clone();
        slice.scoring.stop_out.as_mut().unwrap().slice_base = Some(0.0);
        assert!(slice.validate().unwrap_err().contains("slice_base"));
        let mut spot_stop = spot();
        spot_stop.scoring.stop_out = s.scoring.stop_out.clone();
        assert!(spot_stop.validate().is_err());

        // The desk closes to flat, so the mandate must allow flat: not a
        // floor above it (a start long the bot must keep some of)...
        let mut floor = s.clone();
        let cap = floor.mandate.universe[0].max_position;
        floor
            .assets
            .start_positions
            .insert("SPCX".into(), cap / 2.0);
        floor.mandate.universe[0].min_position = Some(cap / 4.0);
        assert!(
            floor
                .validate()
                .unwrap_err()
                .contains("closes phoenix:perp:SPCX to flat")
        );
        // ...which is fine without the desk, or with a floor at flat.
        let mut no_desk = floor.clone();
        no_desk.scoring.stop_out = None;
        assert_eq!(no_desk.validate(), Ok(()));
        floor.mandate.universe[0].min_position = Some(0.0);
        assert_eq!(floor.validate(), Ok(()));
        // A cap below flat is the mandate's own error already.
        let mut short_only = s.clone();
        short_only.mandate.universe[0].max_position = -1.0;
        short_only.mandate.universe[0].min_position = Some(-2.0);
        assert!(short_only.validate().unwrap_err().contains("max_position"));
    }

    #[test]
    fn raw_sends_live_in_the_tx_section_and_round_trip_through_v1() {
        let mut s = shock();
        s.tx = Some(Tx {
            layer: None,
            raw_sends: Some(RawSends {
                programs: vec!["11111111111111111111111111111111".into()],
            }),
        });
        s.validate().unwrap();
        let v1 = s.clone().into_scenario().unwrap();
        assert_eq!(v1.raw_sends, s.tx.as_ref().unwrap().raw_sends);
        assert_eq!(ScenarioV2::try_from(&v1).unwrap(), s);
        s.tx.as_mut()
            .unwrap()
            .raw_sends
            .as_mut()
            .unwrap()
            .programs
            .clear();
        assert!(s.validate().unwrap_err().starts_with("raw_sends:"));
    }

    #[test]
    fn a_liquidator_lives_on_the_perp_venue_and_round_trips_through_v1() {
        use crate::keeper::Liquidator;
        let mut s = shock();
        s.venues
            .perp
            .get_or_insert_with(Default::default)
            .liquidator = Some(Liquidator {
            reaction_slots: [2, 12],
            check_every_steps: 1,
        });
        assert_eq!(s.validate(), Ok(()));
        let text = serde_json::to_string(&s).unwrap();
        assert!(text.contains(r#""liquidator":{"reaction_slots":[2,12],"check_every_steps":1}"#));
        let v1 = s.clone().into_scenario().unwrap();
        assert_eq!(v1.liquidator, s.venues.perp.as_ref().unwrap().liquidator);
        assert_eq!(ScenarioV2::try_from(&v1).unwrap(), s);

        // Absent, nothing of it is written: scenarios without a keeper
        // serialize as they did.
        assert!(
            !serde_json::to_string(&shock())
                .unwrap()
                .contains("liquidator")
        );

        let mut backwards = s.clone();
        backwards.venues.perp.as_mut().unwrap().liquidator = Some(Liquidator {
            reaction_slots: [12, 2],
            check_every_steps: 1,
        });
        assert!(backwards.validate().unwrap_err().contains("reaction_slots"));
        let mut spot_keeper = spot();
        spot_keeper.venues.perp = s.venues.perp.clone();
        assert!(spot_keeper.validate().is_err());
    }

    /// A bot that could send Phoenix's own instructions through raw sends
    /// could liquidate its accounts itself: with a keeper they are refused.
    #[test]
    fn raw_sends_cant_allow_phoenix_beside_a_liquidator() {
        use crate::keeper::Liquidator;
        let phoenix = "EtrnLzgbS7nMMy5fbD42kXiUzGg8XQzJ972Xtk1cjWih";
        let mut s = shock();
        s.tx = Some(Tx {
            raw_sends: Some(RawSends {
                programs: vec![phoenix.into(), "11111111111111111111111111111111".into()],
            }),
            layer: None,
        });
        s.validate().unwrap();
        s.venues
            .perp
            .get_or_insert_with(Default::default)
            .liquidator = Some(Liquidator {
            reaction_slots: [2, 12],
            check_every_steps: 1,
        });
        assert!(s.validate().unwrap_err().contains("liquidator"));
        s.tx.as_mut().unwrap().raw_sends.as_mut().unwrap().programs =
            vec!["11111111111111111111111111111111".into()];
        assert_eq!(s.validate(), Ok(()));
    }

    /// The impact lives on the perp venue, round-trips through v1, values
    /// the account at the scenario's book level, and is refused where the
    /// script could not play the path or read the touch.
    #[test]
    fn an_impact_lives_on_the_perp_venue_and_is_refused_where_it_cannot_hold() {
        use crate::impact::Impact;
        let impact = Impact {
            permanent_share: 0.5,
            half_life_slots: 8.0,
            max_bps: 150.0,
            probe: 10.0,
            resistance: Vec::new(),
        };
        let mut s = shock();
        assert_eq!(s.clone().into_scenario().unwrap().valuation(), "mark");
        s.venues.perp.get_or_insert_with(Default::default).impact = Some(impact.clone());
        assert_eq!(s.validate(), Ok(()));
        let text = serde_json::to_string(&s).unwrap();
        assert!(text.contains(
            r#""impact":{"permanent_share":0.5,"half_life_slots":8.0,"max_bps":150.0,"probe":10.0}"#
        ));
        let v1 = s.clone().into_scenario().unwrap();
        assert_eq!(v1.impact, Some(impact.clone()));
        assert_eq!(v1.valuation(), "book");
        assert_eq!(ScenarioV2::try_from(&v1).unwrap(), s);
        // A v1 file says it at the top level.
        let flat = serde_json::to_string(&v1).unwrap();
        assert_eq!(parse(&flat).unwrap().impact, Some(impact.clone()));
        // Absent, nothing of it is written.
        assert!(!serde_json::to_string(&shock()).unwrap().contains("impact"));

        let mut several = multi();
        assert_eq!(several.validate(), Ok(()));
        several.venues.perp.as_mut().unwrap().impact = Some(impact.clone());
        assert!(
            several
                .validate()
                .unwrap_err()
                .starts_with("impact: not on several markets")
        );

        let mut bad = s.clone();
        bad.venues.perp.as_mut().unwrap().impact = Some(Impact {
            half_life_slots: 0.0,
            ..impact
        });
        assert!(bad.validate().unwrap_err().contains("half_life_slots"));

        let mut refilled = s.clone();
        refilled.actors.library = Some(crate::actors::Library {
            refill: Some(serde_json::from_str(r#"{"half_life_slots":[4,40]}"#).unwrap()),
            ..Default::default()
        });
        assert!(
            refilled
                .validate()
                .unwrap_err()
                .starts_with("impact: not with the refill actor")
        );

        let mut spot_impact = spot();
        spot_impact.venues.perp = s.venues.perp.clone();
        assert!(spot_impact.validate().is_err());
    }

    fn lending(check: &str) -> Scenario {
        let path = format!(
            "{}/../../bench/checks/kamino/{check}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        parse(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn lending_scenarios_round_trip_through_v2_and_json() {
        for check in ["liquidation", "stale-oracle", "interest", "drain"] {
            let v1 = lending(check);
            let as_v2 = v2(&v1);
            assert_eq!(as_v2.validate(), Ok(()), "{check}");
            assert!(as_v2.venues.lending.is_some());
            let text = serde_json::to_string_pretty(&as_v2).unwrap();
            assert_eq!(parse(&text).unwrap(), v1, "{check}");
            assert_eq!(as_v2.into_scenario().unwrap(), v1, "{check}");
        }
        assert!(!v2(&lending("interest")).market_model.warps.is_empty());
    }

    #[test]
    fn a_lending_scenario_stands_alone_in_both_versions() {
        let refused = |s: &ScenarioV2, needle: &str| {
            let err = s.validate().unwrap_err();
            assert!(err.contains(needle), "{err}");
            assert_eq!(s.clone().into_v1().validate().unwrap_err(), err);
        };

        let mut s = v2(&lending("liquidation"));
        s.venues.spot = spot().venues.spot;
        s.assets.wallet = spot().assets.wallet;
        refused(&s, "exactly one of perp, spot, lending and amm");

        let mut s = v2(&lending("liquidation"));
        s.market_model.path.push(Waypoint::at(4, -1.0));
        refused(&s, "moves prices through its oracles only");

        let mut s = v2(&lending("liquidation"));
        s.mandate.universe.pop();
        refused(&s, "exactly the lending reserves");

        let mut s = v2(&lending("interest"));
        s.market_model.warps[0].step = 10_000;
        refused(&s, "warps: step");

        let mut s = v2(&lending("liquidation"));
        s.tx = Some(Tx {
            layer: None,
            raw_sends: Some(RawSends {
                programs: vec!["11111111111111111111111111111111".into()],
            }),
        });
        refused(&s, "only perp sessions take raw sends");

        let mut s = shock();
        s.market_model.warps = v2(&lending("interest")).market_model.warps;
        refused(&s, "only lending sessions jump the clock");
    }

    /// Pools go beside a lending market, the mandate covers each (named or
    /// under its venue's wildcard), and the section round-trips through v1.
    #[test]
    fn pools_sit_beside_a_lending_market() {
        let refused = |s: &ScenarioV2, needle: &str| {
            let error = s.validate().unwrap_err();
            assert!(error.contains(needle), "{error}");
        };
        let pool = "orca:amm:Czfq3xZZDmsdGdUyrNLtRhGc47cXcZtLG4crryfu44zE";
        let mut s = v2(&lending("interest"));
        s.venues.amm = Some(crate::pools::AmmVenue {
            pools: vec![pool.into()],
            ..Default::default()
        });
        refused(&s, "doesn't cover the pool");
        s.mandate
            .universe
            .push(mtx_core::mandate::Allowance::wildcard("orca", None));
        s.mandate.version = mtx_core::mandate::Version::V0_3_0;
        s.validate().unwrap();
        let v1 = s.clone().into_scenario().unwrap();
        assert_eq!(v1.amm, s.venues.amm);
        assert_eq!(ScenarioV2::try_from(&v1).unwrap(), s);
        // A v1 file can't say it: a save refuses, and v1's JSON leaves it out.
        let path = std::env::temp_dir().join("pools-have-no-v1-form.json");
        assert!(v1.save(&path).is_err());
        assert!(!serde_json::to_string(&v1).unwrap().contains("Czfq3x"));
        let mut twice = s.clone();
        twice.venues.amm.as_mut().unwrap().pools.push(pool.into());
        refused(&twice, "listed twice");
        let mut not_a_pool = s.clone();
        not_a_pool.venues.amm.as_mut().unwrap().pools = vec!["kamino:money-market:SOL".into()];
        refused(&not_a_pool, "is not a pool of orca or raydium");
        // Beside a perp, pools are a second kind.
        let mut beside_perp = shock();
        beside_perp.venues.amm = s.venues.amm.clone();
        refused(&beside_perp, "exactly one of perp, spot, lending and amm");
        // Beside lending, the amm session's fields are refused.
        let mut seeded = s.clone();
        seeded.venues.amm.as_mut().unwrap().seed = Some(1);
        refused(&seeded, "beside lending, amm lists its pools only");
    }

    fn backrun() -> ScenarioV2 {
        let path = format!(
            "{}/../../bench/checks/amm/backrun-sol-usdc.json",
            env!("CARGO_MANIFEST_DIR")
        );
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    /// An amm session stands alone, under the transaction layer, with a
    /// seed, actors on its own pools and triggers inside the session, and
    /// round-trips through v1.
    #[test]
    fn an_amm_session_stands_alone_under_the_layer() {
        let refused = |s: &ScenarioV2, needle: &str| {
            let error = s.validate().unwrap_err();
            assert!(error.contains(needle), "{error}");
        };
        let s = backrun();
        assert!(s.is_amm());
        s.validate().unwrap();
        let v1 = s.clone().into_scenario().unwrap();
        assert_eq!(ScenarioV2::try_from(&v1).unwrap(), s);

        let mut unlayered = s.clone();
        unlayered.tx = None;
        refused(&unlayered, "runs under the transaction layer");
        let mut unseeded = s.clone();
        unseeded.venues.amm.as_mut().unwrap().seed = None;
        refused(&unseeded, "needs a seed");
        let mut late = s.clone();
        let whale = late.venues.amm.as_mut().unwrap().whale.as_mut().unwrap();
        whale.orders[0].chunks[0].slot = late.duration_slots;
        refused(&late, "amm.whale: a trigger at slot");
        let mut twice = s.clone();
        let whale = twice.venues.amm.as_mut().unwrap().whale.as_mut().unwrap();
        whale.orders[1].chunks[0].slot = whale.orders[0].chunks[0].slot;
        refused(&twice, "amm.whale: a trigger at slot");
        let mut elsewhere = s.clone();
        let whale = elsewhere
            .venues
            .amm
            .as_mut()
            .unwrap()
            .whale
            .as_mut()
            .unwrap();
        whale.orders[0].pool = "orca:amm:11111111111111111111111111111111".into();
        refused(&elsewhere, "isn't one of the session's pools");
        let mut wide = s.clone();
        wide.venues
            .amm
            .as_mut()
            .unwrap()
            .wallet
            .insert("BONK".into(), 1.0);
        refused(&wide, "the wallet holds SOL and USDC");
        let mut eager = s.clone();
        eager.venues.amm.as_mut().unwrap().searchers[0].bid_share = 1.5;
        refused(&eager, "amm.searchers");
        let mut faulty = s.clone();
        faulty.faults = Some(crate::faults::Faults {
            seed: 1,
            latency: None,
            congestion: None,
            blockhash_expiry: None,
            drop: None,
            lost_confirmation: None,
            rpc_unavailable: None,
        });
        refused(&faulty, "an amm scenario trades its pools");
        let mut perp = s.clone();
        perp.mandate.universe = shock().mandate.universe;
        refused(&perp, "an amm session's universe is its pools");
    }

    #[test]
    fn the_transaction_layer_lives_in_the_tx_section_and_round_trips_through_v1() {
        let mut s = shock();
        s.tx = Some(Tx {
            layer: Some(crate::txlayer::tests::layer()),
            raw_sends: None,
        });
        s.validate().unwrap();
        let v1 = s.clone().into_scenario().unwrap();
        assert_eq!(v1.tx_layer, s.tx.as_ref().unwrap().layer);
        assert_eq!(ScenarioV2::try_from(&v1).unwrap(), s);
        let mut on_spot = spot();
        on_spot.tx = s.tx.clone();
        assert!(on_spot.validate().unwrap_err().starts_with("tx_layer:"));
        let mut on_lending = v2(&lending("interest"));
        on_lending.tx = s.tx.clone();
        on_lending
            .validate()
            .expect("a lending session takes the layer");
        // Its liquidators bid in the auction, at latencies of their own.
        let mut racing = v2(&lending("liquidation"));
        racing.tx = s.tx.clone();
        assert!(
            racing
                .validate()
                .unwrap_err()
                .contains("delay_steps is for sessions without it")
        );
        racing
            .venues
            .lending
            .as_mut()
            .unwrap()
            .liquidators
            .as_mut()
            .unwrap()
            .delay_steps = None;
        racing.validate().unwrap();
        racing.tx = None;
        assert!(racing.validate().unwrap_err().contains("need delay_steps"));
        s.tx.as_mut().unwrap().layer.as_mut().unwrap().validators = 0;
        assert!(s.validate().unwrap_err().starts_with("tx_layer:"));
    }

    #[test]
    fn the_transaction_layer_refuses_actors_hooked_on_the_bots_sends() {
        let everyone = include_str!("../../../bench/checks/actors/everyone.json");
        let mut library = parse(everyone).unwrap().actors.unwrap();
        let mut s = shock();
        s.tx = Some(Tx {
            layer: Some(crate::txlayer::tests::layer()),
            raw_sends: None,
        });
        library.front_runners = vec![crate::actors::library::FrontRunner::default()];
        s.actors.library = Some(library.clone());
        let mut v1 = s.clone().into_scenario().unwrap();
        library.front_runners[0].on_send = true;
        s.actors.library = Some(library);
        let refused = s.validate().unwrap_err();
        assert!(
            refused.starts_with("tx_layer: actors.front_runners[0] acts on the bot's sends")
                && refused.contains("auction"),
            "{refused}"
        );
        // A v1 scenario, the same.
        v1.actors.as_mut().unwrap().front_runners[0].on_send = true;
        assert_eq!(v1.validate().unwrap_err(), refused);
    }

    #[test]
    fn the_library_lives_in_the_actors_section_and_round_trips_through_v1() {
        let everyone = include_str!("../../../bench/checks/actors/everyone.json");
        let v1 = parse(everyone).unwrap();
        let library = v1.actors.clone().unwrap();
        let as_v2 = v2(&v1);
        assert_eq!(as_v2.actors.library.as_ref(), Some(&library));
        let text = serde_json::to_string_pretty(&as_v2).unwrap();
        assert_eq!(parse(&text).unwrap(), v1);
        assert_eq!(as_v2.clone().into_scenario().unwrap(), v1);

        let mut s = shock();
        s.actors.library = Some(library);
        s.validate().unwrap();
        let mut bad = s.clone();
        bad.actors.library.as_mut().unwrap().scale.trade_size = 0.0;
        assert!(bad.validate().is_err());
        let mut on_spot = spot();
        on_spot.actors.library = s.actors.library.clone();
        assert_eq!(
            on_spot.validate().unwrap_err(),
            "actors: the library runs in perp sessions"
        );
    }

    #[test]
    fn the_library_is_refused_in_a_lending_session_in_both_versions() {
        let everyone = include_str!("../../../bench/checks/actors/everyone.json");
        let library = parse(everyone).unwrap().actors.unwrap();
        let mut s = v2(&lending("liquidation"));
        s.validate().unwrap();
        s.actors.library = Some(library);
        let err = s.validate().unwrap_err();
        assert_eq!(err, "actors: the library runs in perp sessions");
        assert_eq!(s.into_v1().validate().unwrap_err(), err);
    }

    /// What main said for the same input, word for word.
    #[test]
    fn v1_inputs_keep_their_error_texts() {
        let err = |scenario: &Scenario| scenario.validate().unwrap_err();

        let mut m = MakingFamily::spcx().sample("m", 3);
        m.making.as_mut().unwrap().takers[1].slot = 0;
        m.making.as_mut().unwrap().takers[0].slot = 5;
        assert_eq!(err(&m), "making: taker order 1 is out of slot order");
        let mut m = MakingFamily::spcx().sample("m", 3);
        m.making.as_mut().unwrap().takers[0].size = 0.0;
        assert_eq!(err(&m), "making: taker order 0 has size 0");
        let mut m = MakingFamily::spcx().sample("m", 3);
        m.making.as_mut().unwrap().takers[0].account = 99;
        assert_eq!(err(&m), "making: taker order 0 uses account 99, of 8");
        let mut m = MakingFamily::spcx().sample("m", 3);
        m.making.as_mut().unwrap().competitor_bps = 0.0;
        assert_eq!(err(&m), "making: competitor_bps 0 must be positive");

        let mut w = WeekendFamily::spcx().sample("w", 3);
        let first = w.offhours.as_ref().unwrap().takers[0];
        w.offhours
            .as_mut()
            .unwrap()
            .takers
            .push(TakerOrder { slot: 0, ..first });
        let end = w.offhours.as_ref().unwrap().takers.len() - 1;
        assert_eq!(
            err(&w),
            format!("offhours: taker order {end} is out of order or past the session")
        );

        let mut t = ShockFamily::spcx().sample("s", 3);
        t.tape = vec![TakerOrder {
            slot: t.duration_slots,
            ..making().actors.takers[0]
        }];
        assert!(err(&t).starts_with("tape order 0 at slot"));
    }

    #[test]
    fn save_writes_v1_and_save_v2_writes_v2() {
        let dir = std::env::temp_dir().join(format!("mtx-save-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut v1 = MakingFamily::spcx().sample("m", 3);
        v1.reference_pnl_usd = Some(12.5);
        let path = dir.join("v1.json");
        v1.save(&path).unwrap();
        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        // The layout CI's jq reads.
        assert!(json.get("schema").is_none());
        assert_eq!(json["reference_pnl_usd"], 12.5);
        assert!(json["path"].as_array().is_some_and(|p| !p.is_empty()));
        assert_eq!(Scenario::load(&path).unwrap(), v1);

        let path = dir.join("v2.json");
        v1.save_v2(&path).unwrap();
        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(json["schema"], 2);
        assert_eq!(Scenario::load(&path).unwrap(), v1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parsing_reads_the_text_once_as_the_version_it_names() {
        let v1 = ShockFamily::spcx().sample("s", 3);
        let text = serde_json::to_string_pretty(&v1).unwrap();

        // A repeated key is an error, in v1 and in v2.
        let repeated = text.replacen("\"name\"", "\"name\": \"x\",\n  \"name\"", 1);
        assert!(
            parse(&repeated)
                .unwrap_err()
                .to_string()
                .contains("duplicate field")
        );
        let text2 = serde_json::to_string_pretty(&v2(&v1)).unwrap();
        let repeated = text2.replacen("\"name\"", "\"name\": \"x\",\n  \"name\"", 1);
        assert!(
            parse(&repeated)
                .unwrap_err()
                .to_string()
                .contains("duplicate field")
        );

        // A syntax error points into the file.
        let broken = text.replacen("\"symbol\"", "\"symbol\" 1", 1);
        let message = parse(&broken).unwrap_err().to_string();
        assert!(
            message.contains("line ") && message.contains("column "),
            "{message}"
        );
        let unknown = text.replacen("\"symbol\"", "\"nonsense\": 1,\n  \"symbol\"", 1);
        assert!(parse(&unknown).unwrap_err().to_string().contains("line "));

        // `"schema": 1` is v1 and is accepted; the v1 field set still holds.
        let stated = text.replacen('{', "{\n  \"schema\": 1,", 1);
        assert_eq!(parse(&stated).unwrap(), v1);
        let stated_unknown = stated.replacen("\"symbol\"", "\"nonsense\": 1,\n  \"symbol\"", 1);
        assert!(parse(&stated_unknown).is_err());
    }
}
