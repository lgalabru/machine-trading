//! The strategy interface, as `mtx-kit-core` defines it
//! ([`mtx_kit_core::decide`]), with the protocols' watches under [`watch`]
//! and a [`Driver`] that reads a Phoenix perp's units from the session's
//! metadata.
//!
//! ```
//! use mtx_kit::prelude::*;
//!
//! /// Buys a 1% dip below where the session started, sells the recovery.
//! #[derive(Clone, Copy, Default)]
//! struct BuyTheDip {
//!     start: Price,
//! }
//!
//! impl Strategy for BuyTheDip {
//!     // What it watches: one perp.
//!     type Watch = Perp;
//!
//!     // Which perp: named in the mandate's universe. A session without it
//!     // is refused before the first step.
//!     fn start(&mut self, session: &Session) -> Result<PerpId, Unresolved> {
//!         let sol = session.perp("phoenix:perp:SOL")?;
//!         self.start = sol.mark_at_start()?;
//!         Ok(sol.id)
//!     }
//!
//!     fn step(&mut self, _now: &Now, perp: &Perp, intents: &mut Intents) {
//!         if perp.flat() && perp.mark.below(self.start, pct(1)) {
//!             intents.on(perp).target(perp.cap.half());
//!         } else if perp.long() && perp.mark >= self.start {
//!             intents.on(perp).target(Position::FLAT);
//!         }
//!     }
//! }
//!
//! // In a bot crate (the kit's `component` feature): mtx_kit::export!(BuyTheDip);
//! ```

pub use mtx_kit_core::decide::*;

pub(crate) mod metadata;
pub mod watch;

pub use metadata::{PhoenixScale, PhoenixUnits};

/// A [`Strategy`] in a host's session, as
/// [`mtx_kit_core::decide::Driver`]: a Phoenix perp's units come from the
/// venue's metadata ([`PhoenixUnits`]), anything else is in the pools' units
/// ([`Scale::POOL`]).
pub type Driver<S> = mtx_kit_core::decide::Driver<S, PhoenixUnits>;
