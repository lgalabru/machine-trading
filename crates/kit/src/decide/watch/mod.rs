//! What a strategy watches on a market, read by the kit: a perp
//! ([`Perp`](venue::Perp)), any venue as the host reads it
//! ([`Venue`](venue::Venue)), the session's reference price
//! ([`Reference`](venue::Reference)), a venue's trades this step
//! ([`Tape`](tape::Tape)), a pool ready to quote ([`pools`]), a lending
//! reserve, its market and obligations, and Scope's prices ([`lending`]),
//! and a Phoenix market's traders or spot book ([`phoenix`]).
//!
//! Each is a [`Feed`](super::Feed) whose source is the market's typed id,
//! the one [`Session::perp`](super::Session::perp), `pool` or `reserve`
//! gives (a pool can't be watched as a perp), and whose reading (every
//! account it needs, one depending on the last) is the kit's, written once
//! and tested against a fake chain. `Venue` and `Tape` take any market's
//! plain [`VenueId`](super::VenueId). `Tape` is empty in a session that
//! doesn't report trades.

pub mod lending;
pub mod phoenix;
pub mod pools;
pub mod tape;
pub mod venue;
