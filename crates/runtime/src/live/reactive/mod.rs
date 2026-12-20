//! Same-slot reactive round trips (`docs/rfd/0008-same-slot-reactive-execution.md`):
//! pools discovered from the plugin's account feed, cycles searched on the
//! state a pending swap leaves, sent to the leader producing it.
//!
//! - [`sightings`]: pool account writes of the discovery venues, kept on
//!   the validator's thread at the cost of an owner comparison;
//! - [`discovery`]: tokens paired with the settlement token on several
//!   venues, judged by their mints and depth, watched within bounds;
//! - [`cycle`]: the best two-pool cycle through one token, sized exactly;
//! - [`desk`]: on a pending swap through a watched pool, the cycles its
//!   token offers on the predicted state, and the send;
//! - [`outcomes`]: whether the triggers the desk saw landed, reported by
//!   the host as it replays;
//! - [`reliability`]: each kind of trigger's landing rate, which the desk
//!   weighs triggers by;
//! - [`touches`]: every write to a scanned pool, which a scanning desk
//!   re-prices;
//! - [`propprobe`]: prop-AMM cycles simulated at the node's bank, evidence
//!   of their lag, never sent.

pub mod compute;
pub mod cycle;
pub mod desk;
pub mod discovery;
pub mod estimate;
pub mod outcomes;
pub mod propprobe;
pub mod reliability;
pub mod sightings;
pub mod timing;
pub mod touches;
