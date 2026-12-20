//! Transactions from turbine shreds as they reach the network card.
//!
//! A validator hands a Geyser plugin a slot's transactions only once a whole
//! data set (one batch of the leader's entries) has arrived, been verified
//! and stored. Turbine sends each shred by its own path, so a data set is as
//! late as its slowest shred. This crate reads data shreds as they arrive,
//! reassembles data sets, and tells, for each transaction, when the shreds
//! holding it had all arrived: the earliest a reader could decode it.
//!
//! Shreds are parsed, not verified (a transaction's own signature is,
//! [`verify`]): a capture for measurement, or a trigger
//! source whose output the runtime treats as a prediction, never as state.

pub mod assemble;
pub mod lookup;
pub mod pin;
pub mod recover;
pub mod scan;
pub mod shred;
pub mod verify;
pub mod wire;
