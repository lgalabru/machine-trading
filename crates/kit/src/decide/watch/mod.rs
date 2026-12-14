//! What a strategy watches on a market, read by the kit: the general
//! watches of `mtx-kit-core` ([`venue`], [`tape`]), a pool ready to quote
//! ([`pools`]), a lending reserve, its market and obligations, and Scope's
//! prices ([`lending`]), and a Phoenix market's traders or spot book
//! ([`phoenix`]).

pub use mtx_kit_core::decide::watch::*;

pub mod lending;
pub mod phoenix;
pub mod pools;
