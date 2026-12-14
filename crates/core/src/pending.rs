//! What a transaction seen before replay asks for (`docs/rfd/0007`).
//!
//! The deshred feed ([`crate::feed::DeshredTransaction`]) carries a
//! transaction as the validator rebuilds it from shreds, before it runs.
//! Decoders turn each of its top-level instructions into an [`Intent`]: a
//! closed set of things a strategy family cares about. Each comes wrapped
//! in [`Pending`], with the transaction's slot and signature: an intent is
//! what a transaction *asks*, not what it did. It may fail, be reordered, or
//! its slot may be skipped.
//!
//! Nothing here is observed state. A host must never feed an intent, or
//! state predicted from one, into risk admission, settlement, marks or
//! reference prices.
//!
//! The set is closed on purpose: a strategy's wake declaration
//! ([`PendingSpec`]), the strategy interface and every filter match on it.
//! Adding a variant is a breaking change.

use serde::{Deserialize, Serialize};

use crate::{Side, feed::Address};

/// The most accounts a strategy may declare its wake intents must touch.
/// Each is watched, so the plugin keeps every deshredded transaction that
/// names it; sixteen covers a pool desk's twelve pools with room for their
/// vaults, and keeps the plugin's watch set small.
pub const PENDING_ACCOUNTS_MAX: usize = 16;

/// The most bytes of an operator wake filter's label: a name in a log.
pub const PENDING_FILTER_LABEL_BYTES_MAX: usize = 64;

/// One intent of a transaction not yet executed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pending {
    /// The slot whose shreds carried the transaction.
    pub slot: u64,
    pub signature: [u8; 64],
    /// The instruction's place in its transaction.
    pub instruction: u8,
    pub intent: Intent,
}

/// What one top-level instruction asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intent {
    Swap(Swap),
    BookOrder(BookOrder),
    OracleUpdate(OracleUpdate),
    LiquidityChange(LiquidityChange),
    TokenTransfer(TokenTransfer),
}

/// A trade against a pool's curve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Swap {
    /// The pool's program.
    pub venue: Address,
    pub pool: Address,
    pub direction: SwapDirection,
    /// Atoms in for exact in, out for exact out.
    pub amount: u64,
    /// The least it takes out (exact in) or the most it pays in (exact
    /// out): the swap fails past it.
    pub limit: u64,
    pub exact_in: bool,
    /// A concentrated pool's square-root price limit (Q64.64) as the
    /// instruction gives it: the program stops the swap there and fills
    /// the rest of `amount` no further. `0` for none, and for venues
    /// without one. A swap with a huge `amount`, a trivial `limit` and a
    /// price limit moves the pool to that price, not by that amount.
    pub price_limit: u128,
}

/// Which way a swap goes, as its instruction says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwapDirection {
    /// It pays the pool's first token (a Whirlpool's A) in.
    BaseIn,
    /// It pays the pool's second token in.
    QuoteIn,
    /// It names the vault it pays into: which token that is takes the
    /// pool's state (a Raydium CLMM swap).
    PaysInto(Address),
}

/// An order to a central limit order book.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BookOrder {
    /// The book's program.
    pub venue: Address,
    pub market: Address,
    pub side: Side,
    /// In the book's ticks; `None` for a taking order with no limit, and
    /// for a cancel.
    pub price_ticks: Option<u64>,
    /// In the book's base lots; 0 for a cancel, or a taking order sized in
    /// quote.
    pub size_lots: u64,
    pub action: OrderAction,
}

/// What a book order does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderAction {
    /// Rests, or takes what crosses and rests the rest.
    Place,
    /// Takes what crosses now; nothing rests.
    Take,
    /// Cancels every resting order of its trader: its side is meaningless.
    CancelAll,
}

/// A new price for an oracle feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OracleUpdate {
    /// The oracle's program.
    pub venue: Address,
    pub feed: Address,
    /// `price * 10^exponent` is the price.
    pub price: i64,
    pub confidence: u64,
    pub exponent: i32,
}

/// Liquidity added to or taken from a pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiquidityChange {
    /// The pool's program.
    pub venue: Address,
    pub pool: Address,
    /// In the pool's own liquidity units: above zero adds.
    pub delta: i128,
}

/// Tokens moved between two accounts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenTransfer {
    /// The token program: SPL Token or Token-2022.
    pub program: Address,
    /// Named only by a checked transfer.
    pub mint: Option<Address>,
    /// The token accounts.
    pub from: Address,
    pub to: Address,
    /// In the mint's atoms.
    pub amount: u64,
}

/// Which variant an [`Intent`] is: what a strategy declares wakes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntentKind {
    Swap,
    BookOrder,
    OracleUpdate,
    LiquidityChange,
    TokenTransfer,
}

impl Intent {
    pub fn kind(&self) -> IntentKind {
        match self {
            Self::Swap(_) => IntentKind::Swap,
            Self::BookOrder(_) => IntentKind::BookOrder,
            Self::OracleUpdate(_) => IntentKind::OracleUpdate,
            Self::LiquidityChange(_) => IntentKind::LiquidityChange,
            Self::TokenTransfer(_) => IntentKind::TokenTransfer,
        }
    }

    /// Whether it names `account`: its pool, market or feed, a vault it pays
    /// into, or either side of a transfer.
    pub fn touches(&self, account: &Address) -> bool {
        match self {
            Self::Swap(swap) => {
                swap.pool == *account
                    || matches!(swap.direction, SwapDirection::PaysInto(vault) if vault == *account)
            }
            Self::BookOrder(order) => order.market == *account,
            Self::OracleUpdate(update) => update.feed == *account,
            Self::LiquidityChange(change) => change.pool == *account,
            Self::TokenTransfer(transfer) => transfer.from == *account || transfer.to == *account,
        }
    }
}

/// A strategy's opt-in to pending intents, in its `add`: which wake it.
///
/// A matching intent steps the strategy at once, outside its banked
/// schedule, which does not move. Off when absent.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PendingSpec {
    /// The kinds that wake it; at least one.
    pub wake_on: Vec<IntentKind>,
    /// The accounts a waking intent must touch, in base58; one to
    /// [`PENDING_ACCOUNTS_MAX`]. The runtime watches them.
    pub accounts: Vec<String>,
    /// An operator's wake filter, by the label it registered under, in
    /// place of mtx's (a declared kind touching a declared account).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<String>,
}

impl PendingSpec {
    /// Whether it can be hosted. The accounts' encoding is checked where
    /// they are parsed.
    pub fn validate(&self) -> Result<(), String> {
        if self.wake_on.is_empty() {
            return Err("pending.wake_on: at least one intent kind".into());
        }
        let mut kinds = self.wake_on.clone();
        kinds.sort();
        kinds.dedup();
        if kinds.len() != self.wake_on.len() {
            return Err("pending.wake_on: a kind named twice".into());
        }
        if !(1..=PENDING_ACCOUNTS_MAX).contains(&self.accounts.len()) {
            return Err(format!(
                "pending.accounts: {} accounts, from 1 to {PENDING_ACCOUNTS_MAX}",
                self.accounts.len()
            ));
        }
        if let Some(label) = &self.filter
            && (label.is_empty() || label.len() > PENDING_FILTER_LABEL_BYTES_MAX)
        {
            return Err(format!(
                "pending.filter: 1 to {PENDING_FILTER_LABEL_BYTES_MAX} bytes"
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> PendingSpec {
        PendingSpec {
            wake_on: vec![IntentKind::Swap],
            accounts: vec!["11111111111111111111111111111111".into()],
            filter: None,
        }
    }

    #[test]
    fn a_spec_is_bounded() {
        assert_eq!(spec().validate(), Ok(()));
        let mut none = spec();
        none.wake_on.clear();
        assert!(none.validate().is_err());
        let mut twice = spec();
        twice.wake_on.push(IntentKind::Swap);
        assert!(twice.validate().is_err());
        let mut no_accounts = spec();
        no_accounts.accounts.clear();
        assert!(no_accounts.validate().is_err());
        let mut too_many = spec();
        too_many.accounts = vec![String::new(); PENDING_ACCOUNTS_MAX + 1];
        assert!(too_many.validate().is_err());
        let mut at_most = spec();
        at_most.accounts = vec![String::new(); PENDING_ACCOUNTS_MAX];
        assert_eq!(at_most.validate(), Ok(()));
        let mut long_label = spec();
        long_label.filter = Some("x".repeat(PENDING_FILTER_LABEL_BYTES_MAX + 1));
        assert!(long_label.validate().is_err());
        let mut empty_label = spec();
        empty_label.filter = Some(String::new());
        assert!(empty_label.validate().is_err());
    }

    #[test]
    fn a_spec_reads_as_a_sidecar_writes_it() {
        let read: PendingSpec = serde_json::from_str(
            r#"{"wake_on": ["swap", "token_transfer"], "accounts": ["11111111111111111111111111111111"]}"#,
        )
        .expect("a spec");
        assert_eq!(
            read.wake_on,
            vec![IntentKind::Swap, IntentKind::TokenTransfer]
        );
        assert!(
            serde_json::from_str::<PendingSpec>(r#"{"wake_on": ["mint"], "accounts": []}"#)
                .is_err()
        );
    }

    #[test]
    fn an_intent_touches_what_it_names() {
        let [pool, vault, other] = [[1; 32], [2; 32], [3; 32]];
        let swap = Intent::Swap(Swap {
            venue: other,
            pool,
            direction: SwapDirection::PaysInto(vault),
            amount: 1,
            limit: 0,
            exact_in: true,
            price_limit: 0,
        });
        assert!(swap.touches(&pool) && swap.touches(&vault) && !swap.touches(&other));
        let transfer = Intent::TokenTransfer(TokenTransfer {
            program: other,
            mint: None,
            from: pool,
            to: vault,
            amount: 1,
        });
        assert!(transfer.touches(&pool) && transfer.touches(&vault));
        assert_eq!(transfer.kind(), IntentKind::TokenTransfer);
        let order = Intent::BookOrder(BookOrder {
            venue: other,
            market: pool,
            side: Side::Buy,
            price_ticks: Some(1),
            size_lots: 1,
            action: OrderAction::Place,
        });
        assert!(order.touches(&pool) && !order.touches(&vault));
    }
}
