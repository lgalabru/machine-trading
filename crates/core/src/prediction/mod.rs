//! Venue-independent binary contracts and recorded protocol-debug evidence.
//!
//! Issuance and resolution belong to the contract's issuer. A listing identifies
//! where its outcome tokens trade. A router is only a transport choice; it never
//! replaces either identity in a mandate. Recorded evidence is not live authority.

pub mod scenario;

use serde::{Deserialize, Serialize};

use crate::{
    InstrumentKind, Mandate, Side,
    mandate::{AuditOutcome, MarketKind, MarketRef, Observed, ObservedFill},
};

/// Bound a debug artifact independently of a venue's production limits.
pub const FRAMES_MAX: usize = 4096;
/// Bound text from external market metadata before displaying it.
pub const TEXT_BYTES_MAX: usize = 256;
/// Keep JSON integers exact in browser inspection and existing f64 mandate audits.
pub const ATOMS_MAX: u64 = 1_000_000_000_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Yes,
    No,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Phase {
    Pending,
    Open,
    Closed,
    Resolved { winner: Outcome },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Contract {
    pub id: String,
    pub question: String,
    pub issuer: String,
    pub collateral_mint: String,
    pub yes_mint: String,
    pub no_mint: String,
    pub decimals: u8,
    pub opens_at: i64,
    pub closes_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Listing {
    pub venue: String,
    pub market: String,
    pub yes: MarketRef,
    pub no: MarketRef,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Observe,
    BuyYes,
    SellYes,
    BuyNo,
    SellNo,
    Resolve,
    Redeem,
    Settle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Frame {
    pub slot: u64,
    pub action: Action,
    pub phase: Phase,
    /// Quote probabilities in millionths, not oracle prices or guaranteed fills.
    pub yes_price_ppm: Option<u32>,
    pub quote_slot: Option<u64>,
    pub cash_atoms: u64,
    pub yes_atoms: u64,
    pub no_atoms: u64,
    pub treasury_atoms: u64,
    pub venue_cash_atoms: u64,
    pub collateral_atoms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Schema {
    #[serde(rename = "mtx-prediction-replay-1")]
    V1,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Replay {
    pub schema: Schema,
    pub contract: Contract,
    pub listing: Listing,
    /// Explicitly identifies controlled liquidity; never label it a live quote.
    pub synthetic_quotes: bool,
    pub mandate: Mandate,
    pub frames: Vec<Frame>,
}

impl Replay {
    pub fn validate(&self) -> Result<(), String> {
        self.contract.validate()?;
        self.listing.validate()?;
        if self.listing.yes.symbol != self.contract.yes_mint
            || self.listing.no.symbol != self.contract.no_mint
        {
            return Err("listing references must identify the contract's outcome mints".into());
        }
        self.mandate.validate()?;
        if self.frames.is_empty() || self.frames.len() > FRAMES_MAX {
            return Err("prediction replay frame count is outside bounds".into());
        }
        if self.frames[0].action != Action::Observe {
            return Err("the first frame must observe the initial account".into());
        }
        let collateral = self.frames[0].total_collateral();
        let mut slot = 0;
        for (index, frame) in self.frames.iter().enumerate() {
            frame.validate()?;
            if frame.slot < slot {
                return Err("prediction replay slots go backwards".into());
            }
            if frame.total_collateral() != collateral {
                return Err("collateral is not conserved across recorded accounts".into());
            }
            if let Some(previous) = index.checked_sub(1).map(|i| &self.frames[i]) {
                frame.check_transition(previous)?;
            }
            slot = frame.slot;
        }
        Ok(())
    }

    /// Audit recorded position ranges and observed fills through the shared mandate.
    /// Policies needing unrecorded account valuation, costs, or deployment evidence
    /// are refused rather than silently interpreted as permission to trade.
    pub fn audit(&self) -> Result<AuditOutcome, String> {
        self.validate()?;
        if self.mandate.setup.is_some()
            || self.mandate.checks_samples()
            || self.mandate.checks_transactions()
            || self.mandate.limits.max_drawdown_usd.is_some()
            || self.mandate.universe.iter().any(|a| a.taking.is_some())
        {
            return Err("replay lacks the valuation, transaction, or deployment evidence this mandate requires".into());
        }
        let mut observed = Observed::default();
        let scale = 10_u64.pow(u32::from(self.contract.decimals)) as f64;
        for (index, frame) in self.frames.iter().enumerate() {
            if self.mandate.term.is_some_and(|term| {
                frame.slot > term.until_slot
                    || term.from_slot.is_some_and(|start| frame.slot < start)
            }) {
                return Err("recorded frame is outside the mandate term".into());
            }
            observed.record(&self.listing.yes, frame.yes_atoms as f64 / scale);
            observed.record(&self.listing.no, frame.no_atoms as f64 / scale);
            if let Some(previous) = index.checked_sub(1).map(|i| &self.frames[i]) {
                self.record_fill(previous, frame, &mut observed)?;
            } else if frame.action != Action::Observe {
                return Err("the first frame must observe the initial account".into());
            }
        }
        Ok(self.mandate.audit(&observed))
    }

    fn record_fill(
        &self,
        before: &Frame,
        after: &Frame,
        observed: &mut Observed,
    ) -> Result<(), String> {
        let (instrument, side, old, new) = match after.action {
            Action::BuyYes => (
                &self.listing.yes,
                Side::Buy,
                before.yes_atoms,
                after.yes_atoms,
            ),
            Action::SellYes => (
                &self.listing.yes,
                Side::Sell,
                before.yes_atoms,
                after.yes_atoms,
            ),
            Action::BuyNo => (&self.listing.no, Side::Buy, before.no_atoms, after.no_atoms),
            Action::SellNo => (
                &self.listing.no,
                Side::Sell,
                before.no_atoms,
                after.no_atoms,
            ),
            Action::Observe | Action::Resolve | Action::Redeem | Action::Settle => return Ok(()),
        };
        let (quantity, cash) = match side {
            Side::Buy => (
                new.checked_sub(old),
                before.cash_atoms.checked_sub(after.cash_atoms),
            ),
            Side::Sell => (
                old.checked_sub(new),
                after.cash_atoms.checked_sub(before.cash_atoms),
            ),
        };
        let (Some(quantity), Some(cash)) = (quantity, cash) else {
            return Err("trade balances contradict its side".into());
        };
        if quantity == 0 || cash == 0 {
            return Err("trade has no measured transfer".into());
        }
        let price = cash as f64 / quantity as f64;
        // Aggregate transfers establish average execution only. Price-limit policies
        // require the venue's worst-level fill evidence, absent from this schema.
        if self
            .mandate
            .universe
            .iter()
            .any(|a| a.min_sell_price.is_some() || a.max_buy_price.is_some())
        {
            return Err("price limits require worst-level fill evidence".into());
        }
        observed.fills.push(ObservedFill {
            instrument: instrument.clone(),
            side,
            price,
            worst_price: price,
        });
        Ok(())
    }
}

impl Contract {
    pub fn validate(&self) -> Result<(), String> {
        for value in [
            &self.id,
            &self.question,
            &self.issuer,
            &self.collateral_mint,
            &self.yes_mint,
            &self.no_mint,
        ] {
            text(value)?;
        }
        if self.yes_mint == self.no_mint
            || self.yes_mint == self.collateral_mint
            || self.no_mint == self.collateral_mint
        {
            return Err("outcomes and collateral must be distinct assets".into());
        }
        if self.decimals > 9 || self.opens_at >= self.closes_at {
            return Err("invalid prediction scale or observation window".into());
        }
        Ok(())
    }
}

impl Listing {
    pub fn validate(&self) -> Result<(), String> {
        text(&self.venue)?;
        text(&self.market)?;
        for market in [&self.yes, &self.no] {
            text(&market.symbol)?;
            if market.venue != self.venue
                || market.is_wildcard()
                || market.kind != MarketKind::OrderBook(InstrumentKind::Spot)
            {
                return Err(
                    "outcome listings must name explicit spot holdings on the selected venue"
                        .into(),
                );
            }
        }
        if self.yes == self.no {
            return Err("YES and NO need distinct mandate references".into());
        }
        Ok(())
    }
}

impl Frame {
    pub fn validate(&self) -> Result<(), String> {
        if [
            self.cash_atoms,
            self.yes_atoms,
            self.no_atoms,
            self.treasury_atoms,
            self.venue_cash_atoms,
            self.collateral_atoms,
        ]
        .into_iter()
        .any(|n| n > ATOMS_MAX)
        {
            return Err("debug balance exceeds exact JSON integer bound".into());
        }
        if self.slot > ATOMS_MAX || self.yes_price_ppm.is_some() != self.quote_slot.is_some() {
            return Err("slot is out of bounds or quote evidence is incomplete".into());
        }
        if self.yes_price_ppm.is_some_and(|p| p > 1_000_000)
            || self.quote_slot.is_some_and(|slot| slot > self.slot)
        {
            return Err("invalid probability or future quote slot".into());
        }
        Ok(())
    }
}

fn text(value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > TEXT_BYTES_MAX || value.chars().any(char::is_control) {
        return Err("prediction text is empty, oversized, or contains control characters".into());
    }
    Ok(())
}

impl Frame {
    fn total_collateral(&self) -> u128 {
        u128::from(self.cash_atoms)
            + u128::from(self.treasury_atoms)
            + u128::from(self.venue_cash_atoms)
            + u128::from(self.collateral_atoms)
    }

    fn check_transition(&self, before: &Self) -> Result<(), String> {
        let unchanged = self.cash_atoms == before.cash_atoms
            && self.yes_atoms == before.yes_atoms
            && self.no_atoms == before.no_atoms;
        let valid = match self.action {
            Action::Observe => unchanged && self.phase == before.phase,
            Action::Resolve => {
                unchanged
                    && matches!(before.phase, Phase::Open | Phase::Closed)
                    && matches!(self.phase, Phase::Resolved { .. })
            }
            Action::BuyYes | Action::SellYes => {
                self.no_atoms == before.no_atoms
                    && self.trade_phase(before)
                    && self.trade_direction(before, before.yes_atoms, self.yes_atoms)
            }
            Action::BuyNo | Action::SellNo => {
                self.yes_atoms == before.yes_atoms
                    && self.trade_phase(before)
                    && self.trade_direction(before, before.no_atoms, self.no_atoms)
            }
            Action::Redeem => self.valid_redemption(before),
            Action::Settle => {
                unchanged
                    && self.phase == before.phase
                    && matches!(self.phase, Phase::Resolved { .. })
                    && self.venue_cash_atoms == 0
                    && self.collateral_atoms == 0
            }
        };
        if !valid {
            return Err("action contradicts phase or observed token transfers".into());
        }
        Ok(())
    }

    fn trade_direction(&self, before: &Self, old: u64, new: u64) -> bool {
        match self.action {
            Action::BuyYes | Action::BuyNo => new > old && self.cash_atoms < before.cash_atoms,
            Action::SellYes | Action::SellNo => new < old && self.cash_atoms > before.cash_atoms,
            Action::Observe | Action::Resolve | Action::Redeem | Action::Settle => {
                unreachable!("trade direction is checked only for trades")
            }
        }
    }

    fn trade_phase(&self, before: &Self) -> bool {
        self.phase == Phase::Open && before.phase == Phase::Open
    }

    fn valid_redemption(&self, before: &Self) -> bool {
        if self.phase != before.phase {
            return false;
        }
        let (old, new, other_unchanged) = match self.phase {
            Phase::Resolved {
                winner: Outcome::Yes,
            } => (
                before.yes_atoms,
                self.yes_atoms,
                self.no_atoms == before.no_atoms,
            ),
            Phase::Resolved {
                winner: Outcome::No,
            } => (
                before.no_atoms,
                self.no_atoms,
                self.yes_atoms == before.yes_atoms,
            ),
            Phase::Pending | Phase::Open | Phase::Closed => return false,
        };
        let Some(redeemed) = old.checked_sub(new) else {
            return false;
        };
        redeemed > 0
            && other_unchanged
            && self.cash_atoms.checked_sub(before.cash_atoms) == Some(redeemed)
    }
}

#[cfg(test)]
mod tests;
