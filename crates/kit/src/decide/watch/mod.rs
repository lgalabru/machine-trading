//! What a strategy watches on a venue, read by the kit: a pool ready to
//! quote, a lending reserve and its obligations, a market's traders. Each is
//! a [`Feed`](super::Feed) whose source is the venue (a [`VenueId`]) or an
//! address, and whose reading (every account it needs, one depending on the
//! last) is the kit's, written once and tested against a fake chain.
//!
//! [`VenueId`]: super::VenueId

pub mod lending;
pub mod phoenix;
pub mod pools;
pub mod tape;
pub mod venue;
