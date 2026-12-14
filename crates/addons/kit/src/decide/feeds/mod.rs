//! What a strategy watches: [`Watch`], and the general watches it is built
//! from.
//!
//! A strategy's [`Strategy::Watch`] is one watch, or several in a struct
//! declared with [`watches!`](crate::watches): a field per watch, typed by
//! what it reads (a perp, a pool, a lending reserve, a market's recent
//! signers, the clock, an account's bytes). [`Strategy::start`] returns
//! where each comes from (its sources: a market's typed id, an address);
//! before every step the driver reads them and hands `step` the watch. In a
//! `watches!` struct each field is a [`Reading`]: the value and the slot it
//! was read at, or why there is none ([`FeedError`]). A single watch that
//! can't be read skips the step.
//!
//! The general watches are here: an account decoded as your own [`Decode`]
//! type, its bytes ([`RawAccount`]), several accounts by place
//! ([`Accounts`]), a program scan ([`Scan`]), what an owner holds of a mint
//! ([`Holdings`], [`TokenBalance`]), an address's recent transactions
//! ([`Signatures`], [`Signers`]) and the clock ([`ChainClock`]). The
//! markets' own watches ([`Perp`](super::Perp), pools, lending, Phoenix's
//! traders) are in [`watch`](super::watch).
//!
//! How a watch is read belongs to its type, not to the strategy: a
//! [`Feed`] reads through a [`Reader`] (accounts, program scans, an
//! address's transactions), as many reads as it needs, one depending on the
//! last: a pool reads its state, then the tick arrays around its price.
//! The reads are bounded per step ([`READ_CALLS_MAX`],
//! [`READ_ACCOUNTS_MAX`]), cached, and done by the driver; a step stays a
//! pure function of its inputs, and a proof treats a watch as any other
//! symbolic input.
//!
//! [`Strategy::Watch`]: super::Strategy::Watch
//! [`Strategy::start`]: super::Strategy::start

use std::marker::PhantomData;

mod kinds;
mod reader;

pub use kinds::*;
pub use reader::*;

/// The most feeds (fields) a strategy declares: a struct a reader can take
/// in at a glance. A field may read many accounts; the step's reads are
/// bounded by [`READ_CALLS_MAX`] and [`READ_ACCOUNTS_MAX`] in all.
pub const FEEDS_MAX: usize = 32;

/// The largest account a feed reads: the host's own limit
/// ([`SNAPSHOT_ACCOUNT_BYTES_MAX`](crate::SNAPSHOT_ACCOUNT_BYTES_MAX)), which
/// Phoenix's 1.6 MB perp asset map fits. Feeds are read by reference, so it
/// bounds an account without copying it.
pub const RAW_BYTES_MAX: usize = crate::SNAPSHOT_ACCOUNT_BYTES_MAX;

/// A Solana account address.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct Address(pub [u8; 32]);

impl Address {
    /// An address from its base58 text.
    pub fn from_base58(text: &str) -> Result<Address, FeedError> {
        let mut bytes = [0u8; 32];
        let length = bs58::decode(text)
            .onto(&mut bytes)
            .map_err(|_| FeedError::Undecodable)?;
        if length != 32 {
            return Err(FeedError::Undecodable);
        }
        Ok(Address(bytes))
    }

    pub fn to_base58(&self) -> String {
        bs58::encode(self.0).into_string()
    }
}

/// Why a feed has no value this step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub enum FeedError {
    /// The host's read failed as a whole: nothing was read this step.
    Unavailable,
    /// There is no account at the source's address.
    Missing,
    /// The account belongs to a program the decoder doesn't read.
    WrongOwner,
    /// The account's bytes aren't what the decoder reads.
    Undecodable,
    /// The value was read too long ago ([`Reading::fresh`]).
    Stale,
    /// The step's read budget ran out before this feed was read
    /// ([`READ_CALLS_MAX`], [`READ_ACCOUNTS_MAX`]).
    OverBudget,
}

impl std::fmt::Display for FeedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self, f)
    }
}

impl std::error::Error for FeedError {}

/// Where a feed of `T` comes from. Its type is the field it fills, so a
/// source can't be pointed at a feed of another kind.
pub struct Source<T> {
    address: Address,
    value: PhantomData<fn() -> T>,
}

impl<T> Clone for Source<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Source<T> {}

impl<T> PartialEq for Source<T> {
    fn eq(&self, other: &Self) -> bool {
        self.address == other.address
    }
}

impl<T> std::fmt::Debug for Source<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Source({})", self.address.to_base58())
    }
}

impl<T: Decode> Source<T> {
    /// The feed read from the account at `address`.
    pub fn at(address: Address) -> Source<T> {
        Source {
            address,
            value: PhantomData,
        }
    }

    pub fn address(&self) -> Address {
        self.address
    }
}

/// A feed's value at one step, and the slot it was read at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reading<T> {
    pub slot: u64,
    pub value: Result<T, FeedError>,
}

impl<T> Reading<T> {
    /// The value, by reference, if it was read no more than
    /// `age_slots_max` slots before `now_slot`.
    pub fn fresh_ref(&self, now_slot: u64, age_slots_max: u64) -> Result<&T, FeedError> {
        let value = self.value.as_ref().map_err(|error| *error)?;
        if now_slot.saturating_sub(self.slot) > age_slots_max {
            return Err(FeedError::Stale);
        }
        Ok(value)
    }
}

impl<T: Copy> Reading<T> {
    /// The value, if it was read no more than `age_slots_max` slots before
    /// `now_slot`.
    pub fn fresh(&self, now_slot: u64, age_slots_max: u64) -> Result<T, FeedError> {
        let value = self.value?;
        if now_slot.saturating_sub(self.slot) > age_slots_max {
            return Err(FeedError::Stale);
        }
        Ok(value)
    }
}

#[cfg(kani)]
impl<T: kani::Arbitrary> kani::Arbitrary for Reading<T> {
    fn any() -> Self {
        let value = if kani::any() {
            Ok(kani::any())
        } else {
            Err(kani::any())
        };
        Reading {
            slot: kani::any(),
            value,
        }
    }
}

/// A value the host can decode from an account.
pub trait Decode: Sized {
    fn decode(owner: &Address, data: &[u8]) -> Result<Self, FeedError>;
}

/// A kind of feed: what it watches and how it is read. A [`Decode`] type is
/// one, read from one account; the kit's watches ([`Accounts`], [`Scan`],
/// [`Holdings`], [`Signers`], and the venues' own) read what they need
/// through the [`Reader`].
pub trait Feed: Sized {
    /// What the strategy names to watch.
    type Source: Copy + PartialEq + std::fmt::Debug;

    fn read(source: &Self::Source, reader: &mut Reader<'_>) -> Result<Self, FeedError>;

    /// The accounts this source reads that are known before any read, so
    /// the driver fetches every feed's in one batch first. The default
    /// knows none.
    fn prefetch(source: &Self::Source, visit: &mut dyn FnMut(Address)) {
        let _ = (source, visit);
    }
}

impl<T: Decode> Feed for T {
    type Source = Source<T>;

    fn prefetch(source: &Source<T>, visit: &mut dyn FnMut(Address)) {
        visit(source.address());
    }

    fn read(source: &Source<T>, reader: &mut Reader<'_>) -> Result<Self, FeedError> {
        let account = reader
            .account(source.address())?
            .ok_or(FeedError::Missing)?;
        T::decode(&account.owner, &account.data)
    }
}

/// What a strategy watches: one venue's watch ([`Perp`](crate::decide::watch::venue::Perp),
/// [`Venue`](crate::decide::watch::venue::Venue), a pool…), several in a
/// [`watches!`](crate::watches) struct, or `()` for nothing. Read before
/// every step; a single watch that can't be read skips the step, a
/// `watches!` struct hands each field its own [`Reading`].
pub trait Watch: Sized {
    /// Where it is read from: a venue, or a struct of sources.
    type Sources: Copy;

    fn read(sources: &Self::Sources, reader: &mut Reader<'_>) -> Result<Self, FeedError>;

    /// Every account it knows it reads, for one batch up front.
    fn prefetch(sources: &Self::Sources, visit: &mut dyn FnMut(Address)) {
        let _ = (sources, visit);
    }
}

impl Watch for () {
    type Sources = ();

    fn read(_: &(), _: &mut Reader<'_>) -> Result<(), FeedError> {
        Ok(())
    }
}

/// A watch of one thing: a market by its id, an account by its address.
impl<F: Feed> Watch for F {
    type Sources = F::Source;

    fn read(source: &F::Source, reader: &mut Reader<'_>) -> Result<Self, FeedError> {
        F::read(source, reader)
    }

    fn prefetch(source: &F::Source, visit: &mut dyn FnMut(Address)) {
        F::prefetch(source, visit);
    }
}

/// Declare what a strategy watches when it is more than one thing: a struct
/// of [`Reading`]s handed to `step`, a struct of where each comes from,
/// returned by `watch`, and the [`Watch`] glue.
///
/// ```
/// use mtx_addon_kit::decide::*;
///
/// mtx_addon_kit::watches! {
///     pub struct Inputs, sources InputsSources {
///         treasury: TokenBalance,
///     }
/// }
/// ```
#[macro_export]
macro_rules! watches {
    (
        $(#[$meta:meta])*
        $vis:vis struct $name:ident, sources $sources:ident {
            $($(#[doc = $doc:expr])* $field:ident : $kind:ty),* $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq)]
        $vis struct $name {
            $($(#[doc = $doc])* pub $field: $crate::decide::Reading<$kind>,)*
        }

        /// Where each of the feeds comes from.
        #[derive(Debug, Clone, Copy, PartialEq)]
        $vis struct $sources {
            $($(#[doc = $doc])* pub $field: <$kind as $crate::decide::Feed>::Source,)*
        }

        const _: () = assert!(
            [$(stringify!($field)),*].len() <= $crate::decide::FEEDS_MAX,
            "a strategy declares at most FEEDS_MAX feeds"
        );

        impl $crate::decide::Watch for $name {
            type Sources = $sources;

            fn read(
                sources: &$sources,
                reader: &mut $crate::decide::Reader<'_>,
            ) -> ::std::result::Result<Self, $crate::decide::FeedError> {
                let mut known = ::std::vec::Vec::new();
                <Self as $crate::decide::Watch>::prefetch(sources, &mut |address| known.push(address));
                // A prefetch that fails leaves each feed to read, and fail, on its own.
                let _ = reader.accounts(&known);
                Ok($name { $($field: reader.reading::<$kind>(&sources.$field),)* })
            }

            fn prefetch(sources: &$sources, visit: &mut dyn FnMut($crate::decide::Address)) {
                $(<$kind as $crate::decide::Feed>::prefetch(&sources.$field, visit);)*
            }
        }

        $crate::__feeds_arbitrary!($name { $($field),* });
    };
}

/// Under Kani, feeds are symbolic inputs: any reading of every feed.
#[cfg(kani)]
#[doc(hidden)]
#[macro_export]
macro_rules! __feeds_arbitrary {
    ($name:ident { $($field:ident),* }) => {
        impl kani::Arbitrary for $name {
            fn any() -> Self {
                $name { $($field: kani::any(),)* }
            }
        }
    };
}

#[cfg(not(kani))]
#[doc(hidden)]
#[macro_export]
macro_rules! __feeds_arbitrary {
    ($name:ident { $($field:ident),* }) => {};
}
