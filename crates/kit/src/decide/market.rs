//! What a decision reads: small `Copy` values in exact units, with no heap,
//! so a proof can range over every one of them.

use super::units::{Lots, QuoteAtoms, SignedLots, SignedQuoteAtoms, Ticks};

/// The market at one step, on the session's own venue.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct Market {
    pub clock: Clock,
    pub prices: Prices,
    pub account: Account,
    pub limits: Limits,
}

/// Where the session is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct Clock {
    /// The step, from zero, and how many are left after it.
    pub step: u64,
    pub steps_left: u64,
    /// The slot the chain is at.
    pub slot: u64,
}

impl Clock {
    /// Whether this is the session's last step: what is sent now is the last
    /// chance to change the position.
    pub fn is_last(&self) -> bool {
        self.steps_left == 0
    }
}

/// The venue's prices.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct Prices {
    /// The mark, which values the account, and the oracle.
    pub mark: Ticks,
    pub oracle: Ticks,
    /// The book's best bid and ask: `None` for an empty side.
    pub best_bid: Option<Ticks>,
    pub best_ask: Option<Ticks>,
}

/// The strategy's account on the venue.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct Account {
    pub position: SignedLots,
    /// What rests on the book each way: every order placed since the last
    /// cancel, counted as if it all fills.
    pub resting_bids: Lots,
    pub resting_asks: Lots,
    /// The profit and loss since the session started, marked to market, and
    /// how far it is below its peak.
    pub pnl: SignedQuoteAtoms,
    pub drawdown: QuoteAtoms,
}

/// The mandate's limits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct Limits {
    /// The position cap, either way.
    pub cap: Lots,
    /// The drawdown the mandate allows.
    pub drawdown_max: QuoteAtoms,
}

impl Market {
    /// How much further the account may draw down before the mandate's
    /// limit: zero once it is used up.
    pub fn drawdown_room(&self) -> QuoteAtoms {
        self.limits.drawdown_max.saturating_sub(self.account.drawdown)
    }
}

/// The session, as [`Strategy::init`](super::Strategy::init) sees it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Session {
    /// Steps in the session.
    pub steps: u64,
    /// The mark and the oracle when the session starts.
    pub start_mark: Ticks,
    pub start_oracle: Ticks,
    pub limits: Limits,
    /// The same in every run of the session: for a strategy that wants
    /// randomness.
    pub seed: u64,
    /// The venue's units, for a strategy that reports in base units or
    /// dollars.
    pub scale: super::Scale,
}
