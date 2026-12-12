//! Pending intents: what transactions seen before replay ask for, and what
//! a strategy may do with them (`docs/rfd/0007`,
//! `specs/reference/pending-intents.md`).
//!
//! # The pipeline
//!
//! ```text
//! deshred feed ──► PendingDecoder ──► Pending intents ──► Predictor ──► Prediction ──► Trigger { predicted }
//!                                          │
//!                                          └──► WakeFilter ──► the strategy steps now
//! ```
//!
//! 1. **Deshred feed** ([`super::deshred`]): the validator hands the plugin
//!    each transaction rebuilt from shreds, before replay. Those touching a
//!    watched account land in a bounded ring.
//! 2. **Decoders** ([`PendingDecoder`]): each top-level instruction of a
//!    program a decoder claims becomes at most one typed
//!    [`Intent`](mtx_core::pending::Intent), wrapped in
//!    [`Pending`](mtx_core::pending::Pending) with its transaction's slot and
//!    signature.
//! 3. **Predictors** ([`Predictor`]): a venue model applies the intents, in
//!    order, to a private copy of what the runtime observed ([`Observed`]),
//!    and may say a market is about to move ([`Prediction`]).
//! 4. **Wake** ([`WakeFilter`]): a strategy that declared
//!    [`PendingSpec`](mtx_core::pending::PendingSpec) in its `add` is stepped
//!    at once when its filter accepts an intent, at most
//!    [`PENDING_WAKES_PER_SLOT_MAX`] times a slot, outside its banked
//!    schedule, which does not move.
//! 5. **Strategy**: the woken step carries the intents that woke it, and on
//!    a desk with a predictor, a trigger marked
//!    [`predicted`](mtx_core::turns::Trigger::predicted).
//!
//! mtx's own decoders, predictor and filter are implementations of these
//! traits ([`amm::ClmmPools`], [`pumpswap::PumpSwapPools`], [`damm::DammV2Pools`], [`dlmm::DlmmPairs`], [`tokens::TokenTransfers`], [`phoenix::PhoenixOrders`],
//! [`amm::AmmPredictor`], [`DeclaredIntents`]).
//! An operator adds their own through [`super::extensions::Extensions`]:
//! [`decoder`](super::extensions::Extensions::decoder),
//! [`predictor`](super::extensions::Extensions::predictor) and
//! [`wake_filter`](super::extensions::Extensions::wake_filter). The runtime
//! enforces each bound when it starts ([`OPERATOR_DECODERS_MAX`],
//! [`OPERATOR_PREDICTORS_MAX`], [`OPERATOR_WAKE_FILTERS_MAX`]) and refuses to
//! start past one. An operator's decoder or predictor is asked before mtx's,
//! so it can replace mtx's model for what it knows.
//!
//! # The invariant
//!
//! **Predicted state never reaches risk admission, settlement, marks or
//! reference prices.** The types carry it: a decoder sees bytes, a
//! predictor borrows observed state immutably and owns any copy it
//! advances, and the only thing that leaves the pipeline is a
//! [`Prediction`], which becomes nothing but a trigger with `predicted` set,
//! and the intents themselves. The wallet, the marks, the next step's
//! reference prices and admission keep reading banked accounts and real
//! quotes.
//!
//! # Writing an extension
//!
//! A decoder for a synthetic program whose instruction is a tag `7` and a
//! little-endian `u64` amount, paying the pool its first account names, and
//! a predictor that calls any such swap of 1,000 atoms or more on a desk's
//! pool a buy:
//!
//! ```
//! use mtx_core::{
//!     Side,
//!     feed::{Address, CompiledInstruction},
//!     pending::{Intent, Pending, Swap, SwapDirection},
//! };
//! use mtx_runtime::live::{
//!     extensions::Extensions,
//!     pending::{Observed, PendingDecoder, Prediction, Predictor},
//! };
//!
//! const TOY_PROGRAM: Address = [7; 32];
//!
//! struct ToySwaps;
//!
//! impl PendingDecoder for ToySwaps {
//!     fn label(&self) -> &str {
//!         "toy-swaps"
//!     }
//!     fn programs(&self) -> &[Address] {
//!         &[TOY_PROGRAM]
//!     }
//!     fn decode(&self, keys: &[Address], instruction: &CompiledInstruction) -> Option<Intent> {
//!         let (&tag, amount) = instruction.data.split_first()?;
//!         if tag != 7 {
//!             return None;
//!         }
//!         let amount = u64::from_le_bytes(amount.try_into().ok()?);
//!         let pool = *keys.get(usize::from(*instruction.accounts.first()?))?;
//!         Some(Intent::Swap(Swap {
//!             venue: TOY_PROGRAM,
//!             pool,
//!             direction: SwapDirection::QuoteIn,
//!             amount,
//!             limit: 0,
//!             exact_in: true,
//!             price_limit: 0,
//!         }))
//!     }
//! }
//!
//! struct LargeToySwaps;
//!
//! impl Predictor for LargeToySwaps {
//!     fn label(&self) -> &str {
//!         "large-toy-swaps"
//!     }
//!     fn predict(&self, observed: &Observed<'_>, pending: &[Pending]) -> Option<Prediction> {
//!         let Observed::Pools(view) = observed else {
//!             return None;
//!         };
//!         pending.iter().find_map(|pending| {
//!             let Intent::Swap(swap) = &pending.intent else {
//!                 return None;
//!             };
//!             let pool = view.pools.iter().find(|pool| pool.address.to_bytes() == swap.pool)?;
//!             (swap.venue == TOY_PROGRAM && swap.amount >= 1_000).then(|| Prediction {
//!                 slot: pending.slot,
//!                 signature: pending.signature,
//!                 market: pool.instrument.clone(),
//!                 side: Side::Buy,
//!                 base: 0.0,
//!                 move_bps: f64::NAN,
//!             })
//!         })
//!     }
//! }
//!
//! let pool = [9; 32];
//! let mut data = vec![7];
//! data.extend_from_slice(&5_000_u64.to_le_bytes());
//! let instruction = CompiledInstruction { program: 1, accounts: vec![0], data };
//! let Some(Intent::Swap(swap)) = ToySwaps.decode(&[pool, TOY_PROGRAM], &instruction) else {
//!     panic!("a toy swap");
//! };
//! assert_eq!((swap.pool, swap.amount), (pool, 5_000));
//!
//! // Linked into the operator's own build of the plugin (`export_plugin!`).
//! let mut extensions = Extensions::default();
//! extensions.decoder(ToySwaps).predictor(LargeToySwaps);
//! ```

pub mod amm;
pub mod damm;
pub mod dlmm;
pub mod phoenix;
pub mod pumpswap;
pub mod tokens;

use std::sync::Arc;

use mtx_core::{
    Side,
    feed::{Address, CompiledInstruction, DeshredTransaction},
    mandate::MarketRef,
    pending::{Intent, IntentKind, Pending},
    turns::Trigger,
};

use crate::venue::amm as venue_amm;

/// Decoders an operator may add: each is asked of every watched
/// transaction's instructions on the strategies' loop, so a handful.
pub const OPERATOR_DECODERS_MAX: usize = 8;
/// Predictors an operator may add: each may be asked once a step per
/// predicting desk, inside its step's budget.
pub const OPERATOR_PREDICTORS_MAX: usize = 4;
/// Wake filters an operator may add, chosen by label in a strategy's spec.
pub const OPERATOR_WAKE_FILTERS_MAX: usize = 4;
/// Programs one decoder may claim: a venue's current and legacy programs fit
/// with room.
pub const DECODER_PROGRAMS_MAX: usize = 8;
/// The most bytes of an extension's label: a name in a log.
pub const LABEL_BYTES_MAX: usize = mtx_core::pending::PENDING_FILTER_LABEL_BYTES_MAX;
/// Steps one strategy is woken for in a slot at most, beside its banked
/// one. Two lets a strategy answer the first large intent of a slot and one
/// more; past that, it waits for its schedule. A step is a few milliseconds
/// of a ~210 ms slot, so this bounds a flood's cost to a strategy at a few
/// per cent of its time.
pub const PENDING_WAKES_PER_SLOT_MAX: u32 = 2;
/// Intents decoded from one read of the feed at most. A slot of the
/// busiest pools carries a few hundred watched transactions; past this a
/// read is a flood, and the rest is left for the banked step.
pub const PENDING_INTENTS_PER_READ_MAX: usize = 1024;

/// Turns a program's instructions into intents.
///
/// # Contract
///
/// - **Input:** one top-level instruction of a transaction not yet executed,
///   of a program [`programs`](Self::programs) names, with the
///   transaction's account keys (static, then loaded writable, then loaded
///   read-only). Inner instructions don't exist before replay: a call
///   routed through another program is invisible.
/// - **Output:** at most one intent, or `None` for anything it doesn't
///   recognize or can't read whole. Malformed data is ordinary: never
///   panic on it.
/// - **Bounds:** called on the strategies' loop for each instruction of a
///   claimed program, at most [`super::deshred::DESHRED_INSTRUCTIONS_MAX`] a
///   transaction. Never block, never do I/O, allocate no more than the
///   intent. [`programs`](Self::programs) is read once, at start; at most
///   [`DECODER_PROGRAMS_MAX`].
/// - **Never:** treat an intent as executed. A decoder says what a
///   transaction asks; it may fail, and its slot may be skipped.
pub trait PendingDecoder: Send + Sync + 'static {
    /// For logs: operator text, written in the operator's logs only.
    fn label(&self) -> &str;
    /// The programs whose instructions it decodes.
    fn programs(&self) -> &[Address];
    /// The intent `instruction` asks for, if it is one this decoder knows.
    fn decode(&self, keys: &[Address], instruction: &CompiledInstruction) -> Option<Intent>;
}

/// A venue model: what pending intents would do to observed state.
///
/// # Contract
///
/// - **Input:** a view of state the runtime observed from banked accounts
///   ([`Observed`]), and the intents of transactions not yet executed, in
///   the order the feed saw them.
/// - **Output:** the first intent that, applied in order, would move a
///   market of the view past the view's threshold, or `None`. Its slot and
///   signature must be one of `pending`'s; the runtime drops a prediction
///   that names a transaction it wasn't given.
/// - **Bounds:** called once a step of each predicting desk, inside that
///   step's budget (a few milliseconds). Quote at most
///   [`amm::PREDICTED_SWAPS_MAX`] intents, never block, never do I/O.
/// - **Never:** mutate or keep what `observed` lends. Advance a private
///   copy and drop it when this returns: predicted state must never reach
///   risk admission, settlement, marks or reference prices. Views the
///   predictor doesn't model are `None`, not an error.
pub trait Predictor: Send + Sync + 'static {
    /// For logs: operator text, written in the operator's logs only.
    fn label(&self) -> &str;
    /// What `pending` would do to `observed`, if it moves a market enough.
    fn predict(&self, observed: &Observed<'_>, pending: &[Pending]) -> Option<Prediction>;
}

/// Which pending intents step a strategy at once.
///
/// # Contract
///
/// - **Input:** the strategy's declaration, its accounts parsed
///   ([`WakeSpec`]), and one intent.
/// - **Output:** whether it should step now. The runtime still bounds the
///   wakes ([`PENDING_WAKES_PER_SLOT_MAX`]) and skips one while the
///   strategy's previous step runs.
/// - **Bounds:** called on the strategies' loop for every intent of every
///   read and every opted-in strategy. Answer in microseconds: no I/O, no
///   locks, no allocation.
/// - **Never:** wake a strategy that didn't opt in: the runtime asks only
///   strategies with a `pending` spec, and a filter has no way to reach
///   others.
pub trait WakeFilter: Send + Sync + 'static {
    /// The name a strategy's `pending.filter` chooses it by: unique among
    /// the operator's filters, 1 to [`LABEL_BYTES_MAX`] bytes.
    fn label(&self) -> &str;
    /// Whether `pending` should step the strategy `spec` declares now.
    fn wakes(&self, spec: &WakeSpec, pending: &Pending) -> bool;
}

/// A strategy's wake declaration, as the runtime holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeSpec {
    pub kinds: Vec<IntentKind>,
    /// Watched: the plugin keeps every deshredded transaction naming one.
    pub accounts: Vec<Address>,
}

impl WakeSpec {
    /// `spec` with its accounts read from base58.
    pub fn parse(spec: &mtx_core::pending::PendingSpec) -> Result<Self, String> {
        spec.validate()?;
        let accounts = spec
            .accounts
            .iter()
            .map(|account| {
                account
                    .parse::<solana_pubkey::Pubkey>()
                    .map(|key| key.to_bytes())
                    .map_err(|_| format!("pending.accounts: {account} is not an address"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            kinds: spec.wake_on.clone(),
            accounts,
        })
    }
}

/// mtx's wake filter: a declared kind that touches a declared account.
pub struct DeclaredIntents;

impl WakeFilter for DeclaredIntents {
    fn label(&self) -> &str {
        "declared"
    }

    fn wakes(&self, spec: &WakeSpec, pending: &Pending) -> bool {
        spec.kinds.contains(&pending.intent.kind())
            && spec
                .accounts
                .iter()
                .any(|account| pending.intent.touches(account))
    }
}

/// What the runtime observed, lent to a predictor for one call. Each
/// variant is a family's banked view; families without one yet (books,
/// lending) are later variants.
#[non_exhaustive]
pub enum Observed<'a> {
    Pools(PoolsView<'a>),
}

/// A pool desk's pools as its step read them from the node.
pub struct PoolsView<'a> {
    pub pools: &'a [venue_amm::Pool],
    /// Each pool's state, by the same index.
    pub states: &'a [venue_amm::State],
    /// Each pool's observed mid price.
    pub mids: &'a [f64],
    /// A move this many basis points from a pool's mid is worth a trigger.
    pub trigger_bps: f64,
}

/// What a predictor says a pending transaction will do.
#[derive(Debug, Clone, PartialEq)]
pub struct Prediction {
    /// The transaction: one of the intents the predictor was given.
    pub slot: u64,
    pub signature: [u8; 64],
    /// Where it trades, as mandates name instruments.
    pub market: MarketRef,
    /// The trader's side: `sell` sells the market's base.
    pub side: Side,
    /// Its size, in base units; 0 when the model can't size it.
    pub base: f64,
    /// The market's predicted move from its observed price, in basis
    /// points; not a number when the model can't say.
    pub move_bps: f64,
}

impl Prediction {
    /// The step's trigger: the only thing a prediction becomes, and always
    /// marked predicted.
    pub fn into_trigger(self) -> Trigger {
        Trigger {
            signature: solana_transaction::Signature::from(self.signature).to_string(),
            slot: self.slot,
            market: self.market.to_string(),
            side: self.side,
            base: self.base,
            predicted: true,
        }
    }
}

/// What an operator registered, before the runtime checks it.
#[derive(Default)]
pub struct PendingExtensions {
    pub(super) decoders: Vec<Arc<dyn PendingDecoder>>,
    pub(super) predictors: Vec<Arc<dyn Predictor>>,
    pub(super) wake_filters: Vec<Arc<dyn WakeFilter>>,
}

impl PendingExtensions {
    pub(super) fn counts(&self) -> (usize, usize, usize) {
        (
            self.decoders.len(),
            self.predictors.len(),
            self.wake_filters.len(),
        )
    }
}

/// The decoders, predictors and filters a runtime runs: the operator's
/// first, then mtx's.
pub struct Registry {
    decoders: Vec<Arc<dyn PendingDecoder>>,
    /// Each claimed program and the first decoder that claims it.
    programs: Vec<(Address, usize)>,
    predictors: Vec<Arc<dyn Predictor>>,
    filters: Vec<Arc<dyn WakeFilter>>,
}

impl Default for Registry {
    fn default() -> Self {
        Self::new(PendingExtensions::default()).expect("mtx's own extensions fit their bounds")
    }
}

impl Registry {
    /// mtx's defaults after `operator`'s, refused past a bound.
    pub fn new(operator: PendingExtensions) -> Result<Self, String> {
        let PendingExtensions {
            decoders,
            predictors,
            wake_filters,
        } = operator;
        check_count("decoders", decoders.len(), OPERATOR_DECODERS_MAX)?;
        check_count("predictors", predictors.len(), OPERATOR_PREDICTORS_MAX)?;
        check_count(
            "wake filters",
            wake_filters.len(),
            OPERATOR_WAKE_FILTERS_MAX,
        )?;
        let mut all_decoders = decoders;
        all_decoders.extend(defaults::decoders());
        let mut programs: Vec<(Address, usize)> = Vec::new();
        for (index, decoder) in all_decoders.iter().enumerate() {
            check_label(decoder.label())?;
            let claimed = decoder.programs();
            if claimed.is_empty() || claimed.len() > DECODER_PROGRAMS_MAX {
                return Err(format!(
                    "decoder {}: 1 to {DECODER_PROGRAMS_MAX} programs",
                    decoder.label()
                ));
            }
            for program in claimed {
                // The first claim wins: an operator's, before mtx's.
                if !programs.iter().any(|(known, _)| known == program) {
                    programs.push((*program, index));
                }
            }
        }
        let mut all_predictors = predictors;
        all_predictors.extend(defaults::predictors());
        for predictor in &all_predictors {
            check_label(predictor.label())?;
        }
        let mut filters = wake_filters;
        filters.push(Arc::new(DeclaredIntents));
        for (index, filter) in filters.iter().enumerate() {
            check_label(filter.label())?;
            if filters[..index]
                .iter()
                .any(|other| other.label() == filter.label())
            {
                return Err(format!("two wake filters are labelled {}", filter.label()));
            }
        }
        Ok(Self {
            decoders: all_decoders,
            programs,
            predictors: all_predictors,
            filters,
        })
    }

    /// The intents `transaction`'s top-level instructions ask for, in
    /// order, appended to `out` until it holds `limit`. Whether all fit.
    pub fn decode_into(
        &self,
        transaction: &DeshredTransaction,
        out: &mut Vec<Pending>,
        limit: usize,
    ) -> bool {
        let keys = &transaction.account_keys;
        for (index, instruction) in transaction.instructions.iter().enumerate() {
            let Some(program) = keys.get(usize::from(instruction.program)) else {
                continue;
            };
            let Some(&(_, decoder)) = self.programs.iter().find(|(known, _)| known == program)
            else {
                continue;
            };
            let Some(intent) = self.decoders[decoder].decode(keys, instruction) else {
                continue;
            };
            if out.len() == limit {
                return false;
            }
            out.push(Pending {
                slot: transaction.slot,
                signature: transaction.signature,
                instruction: u8::try_from(index)
                    .expect("the plugin keeps 256 instructions at most"),
                intent,
            });
        }
        assert!(out.len() <= limit, "decoding stops at its limit");
        true
    }

    /// The intents of `transactions`, in order, up to
    /// [`PENDING_INTENTS_PER_READ_MAX`].
    pub fn decode(&self, transactions: &[DeshredTransaction]) -> Vec<Pending> {
        let mut out = Vec::new();
        for transaction in transactions {
            if !self.decode_into(transaction, &mut out, PENDING_INTENTS_PER_READ_MAX) {
                tracing::warn!(
                    intents = PENDING_INTENTS_PER_READ_MAX,
                    "more pending intents than a read decodes; the rest are left out"
                );
                break;
            }
        }
        out
    }

    /// The first predictor's prediction of `pending` on `observed`. One that
    /// names a transaction it wasn't given, or a size that isn't one, is
    /// dropped.
    pub fn predict(&self, observed: &Observed<'_>, pending: &[Pending]) -> Option<Prediction> {
        for predictor in &self.predictors {
            let Some(prediction) = predictor.predict(observed, pending) else {
                continue;
            };
            let is_given = pending.iter().any(|given| {
                given.signature == prediction.signature && given.slot == prediction.slot
            });
            let is_sized = prediction.base.is_finite() && prediction.base >= 0.0;
            if is_given && is_sized {
                return Some(prediction);
            }
            tracing::error!(
                predictor = predictor.label(),
                is_given,
                is_sized,
                "a predictor broke its contract; its prediction is dropped"
            );
        }
        None
    }

    /// The wake filter `label` names, or mtx's for `None`.
    pub fn filter(&self, label: Option<&str>) -> Result<Arc<dyn WakeFilter>, String> {
        let label = label.unwrap_or_else(|| DeclaredIntents.label());
        self.filters
            .iter()
            .find(|filter| filter.label() == label)
            .cloned()
            .ok_or_else(|| format!("pending.filter: no wake filter is labelled {label}"))
    }

    /// How many decoders, predictors and filters run, mtx's included.
    pub fn counts(&self) -> (usize, usize, usize) {
        (
            self.decoders.len(),
            self.predictors.len(),
            self.filters.len(),
        )
    }
}

fn check_count(what: &str, count: usize, max: usize) -> Result<(), String> {
    if count > max {
        return Err(format!(
            "{count} operator {what}: a runtime takes {max} at most"
        ));
    }
    Ok(())
}

fn check_label(label: &str) -> Result<(), String> {
    if label.is_empty() || label.len() > LABEL_BYTES_MAX {
        return Err(format!(
            "an extension's label is 1 to {LABEL_BYTES_MAX} bytes: {label:?}"
        ));
    }
    Ok(())
}

/// mtx's own implementations, in the order they are asked.
mod defaults {
    use std::sync::Arc;

    use super::{PendingDecoder, Predictor, amm, damm, dlmm, phoenix, pumpswap, tokens};

    pub fn decoders() -> Vec<Arc<dyn PendingDecoder>> {
        vec![
            Arc::new(amm::ClmmPools),
            Arc::new(pumpswap::PumpSwapPools),
            Arc::new(damm::DammV2Pools),
            Arc::new(dlmm::DlmmPairs),
            Arc::new(tokens::TokenTransfers),
            Arc::new(phoenix::PhoenixOrders),
        ]
    }

    pub fn predictors() -> Vec<Arc<dyn Predictor>> {
        vec![Arc::new(amm::AmmPredictor)]
    }
}

#[cfg(test)]
mod tests;
