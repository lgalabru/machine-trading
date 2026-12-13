//! What a strategy reads beyond the market, declared once and handed to
//! every step: its feeds.
//!
//! A strategy describes its feeds as a struct with [`feeds!`](crate::feeds):
//! a field per feed, typed by what the host decodes there. [`Strategy::init`]
//! says where each comes from (a [`Source`] per field); before every step
//! the host reads them all in one batch and gives
//! [`Strategy::decide`] a [`Reading`] per field: the decoded value and the
//! slot it was read at, or why there is none. Reads are inputs, like the
//! market, so a step stays a pure function, a session replays exactly, and a
//! proof treats a feed as any other symbolic input.
//!
//! [`Strategy::init`]: super::Strategy::init
//! [`Strategy::decide`]: super::Strategy::decide

use std::marker::PhantomData;

use super::{units::TokenAtoms, window::Window};

/// The most feeds a strategy declares: one batched read carries a hundred
/// accounts (`rpc_account_snapshot`), and a third of that leaves room for
/// what the host reads for the market itself.
pub const FEEDS_MAX: usize = 32;

/// The largest account [`RawAccount`] holds: Solana's own limit on what a
/// transaction can grow an account by, which bounds a feed's copy.
pub const RAW_BYTES_MAX: usize = 10_240;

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
pub trait Decode: Copy + Sized {
    fn decode(owner: &Address, data: &[u8]) -> Result<Self, FeedError>;
}

/// What a feed asks the host to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    /// One account.
    Account(Address),
    /// Every account of a program that matches the filters
    /// (`getProgramAccounts`).
    Program(ProgramQuery),
}

/// The most filters a program scan carries: a size and two byte matches
/// pick out one kind of account of one owner.
pub const FILTERS_MAX: usize = 3;

/// The most bytes one filter matches: an address.
pub const FILTER_BYTES_MAX: usize = 32;

/// A program's accounts that match every filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProgramQuery {
    pub program: Address,
    pub filters: [Option<Filter>; FILTERS_MAX],
}

/// One filter of a program scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    /// Accounts of exactly this many bytes.
    DataSize(u64),
    /// Accounts whose bytes at `offset` are `bytes`.
    Memcmp {
        offset: u32,
        bytes: super::raw::Bytes<FILTER_BYTES_MAX>,
    },
}

/// What the host read for one request.
#[derive(Debug, Clone, Copy)]
pub enum Read<'a> {
    /// The account, if there is one.
    Account(Option<AccountData<'a>>),
    /// The program's matching accounts, by address.
    Program(&'a [(Address, AccountData<'a>)]),
}

/// A kind of feed: where it is read from, and how its value is decoded.
/// Every [`Decode`] type is one, read from one account; [`Scan`] reads a
/// program's accounts.
pub trait Feed: Copy {
    type Source: Copy + PartialEq + std::fmt::Debug;

    fn request(source: &Self::Source) -> Request;

    fn decode(read: Read<'_>) -> Result<Self, FeedError>;
}

impl<T: Decode> Feed for T {
    type Source = Source<T>;

    fn request(source: &Source<T>) -> Request {
        Request::Account(source.address)
    }

    fn decode(read: Read<'_>) -> Result<Self, FeedError> {
        match read {
            Read::Account(Some(account)) => T::decode(&account.owner, account.data),
            Read::Account(None) => Err(FeedError::Missing),
            Read::Program(_) => unreachable!("an account's feed is read as an account"),
        }
    }
}

/// Up to `N` of a program's accounts that match a query, decoded as `T`, in
/// address order: the obligations of a lending market, say. What doesn't
/// fit or doesn't decode is counted, not dropped silently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scan<T: Decode, const N: usize> {
    pub found: Window<(Address, T), N>,
    /// Matching accounts that didn't decode as `T`.
    pub undecodable: u32,
}

#[cfg(kani)]
impl<T: Decode + kani::Arbitrary, const N: usize> kani::Arbitrary for Scan<T, N> {
    fn any() -> Self {
        Scan {
            found: kani::any(),
            undecodable: kani::any(),
        }
    }
}

/// Where a [`Scan`] reads from.
pub struct ScanSource<T, const N: usize> {
    query: ProgramQuery,
    value: PhantomData<fn() -> T>,
}

impl<T, const N: usize> Clone for ScanSource<T, N> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T, const N: usize> Copy for ScanSource<T, N> {}

impl<T, const N: usize> PartialEq for ScanSource<T, N> {
    fn eq(&self, other: &Self) -> bool {
        self.query == other.query
    }
}

impl<T, const N: usize> std::fmt::Debug for ScanSource<T, N> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ScanSource({:?})", self.query)
    }
}

impl<T: Decode, const N: usize> ScanSource<T, N> {
    /// `program`'s accounts that match every filter.
    pub fn of(program: Address, filters: &[Filter]) -> Result<ScanSource<T, N>, FeedError> {
        if filters.len() > FILTERS_MAX {
            return Err(FeedError::Undecodable);
        }
        let mut query = ProgramQuery {
            program,
            filters: [None; FILTERS_MAX],
        };
        for (slot, filter) in query.filters.iter_mut().zip(filters) {
            *slot = Some(*filter);
        }
        Ok(ScanSource {
            query,
            value: PhantomData,
        })
    }
}

impl<T: Decode, const N: usize> Feed for Scan<T, N> {
    type Source = ScanSource<T, N>;

    fn request(source: &ScanSource<T, N>) -> Request {
        Request::Program(source.query)
    }

    fn decode(read: Read<'_>) -> Result<Self, FeedError> {
        let Read::Program(accounts) = read else {
            unreachable!("a scan is read as a program's accounts")
        };
        let mut scan = Scan {
            found: Window::new(),
            undecodable: 0,
        };
        for (address, account) in accounts {
            match T::decode(&account.owner, account.data) {
                Ok(value) => scan.found.push((*address, value)),
                Err(_) => scan.undecodable = scan.undecodable.saturating_add(1),
            }
        }
        Ok(scan)
    }
}

/// A strategy's feeds: a struct [`feeds!`](crate::feeds) writes. `()` for
/// none.
pub trait Feeds: Copy {
    /// Where each feed comes from: a source per field.
    type Sources: Copy;

    /// Every source's request, in field order.
    fn requests(sources: &Self::Sources, visit: &mut dyn FnMut(Request));

    /// The feeds from the host's reads, in field order.
    fn read(reads: &mut Reads<'_>) -> Self;
}

impl Feeds for () {
    type Sources = ();

    fn requests(_: &(), _: &mut dyn FnMut(Request)) {}

    fn read(_: &mut Reads<'_>) {}
}

/// One account as the host read it.
#[derive(Debug, Clone, Copy)]
pub struct AccountData<'a> {
    pub owner: Address,
    pub data: &'a [u8],
}

/// The host's reads for one step, handed out in field order.
pub struct Reads<'a> {
    slot: u64,
    /// One per request; `None` when the batch failed as a whole.
    reads: Option<&'a [Result<Read<'a>, FeedError>]>,
    next: usize,
}

impl<'a> Reads<'a> {
    /// The reads of one batch at `slot`, one per request in order.
    pub fn new(slot: u64, reads: &'a [Result<Read<'a>, FeedError>]) -> Reads<'a> {
        Reads {
            slot,
            reads: Some(reads),
            next: 0,
        }
    }

    /// No reads: every feed is [`FeedError::Unavailable`].
    pub fn unavailable(slot: u64) -> Reads<'a> {
        Reads {
            slot,
            reads: None,
            next: 0,
        }
    }

    /// The next feed, decoded as `F`: each call takes the next read.
    pub fn take<F: Feed>(&mut self) -> Reading<F> {
        let index = self.next;
        self.next += 1;
        let value = match self.reads {
            None => Err(FeedError::Unavailable),
            Some(reads) => match reads
                .get(index)
                .expect("a read for every request, in order")
            {
                Err(error) => Err(*error),
                Ok(read) => F::decode(*read),
            },
        };
        Reading {
            slot: self.slot,
            value,
        }
    }
}

/// The sysvar program, which owns the clock.
const SYSVAR_PROGRAM: Address = Address([
    6, 167, 213, 23, 24, 117, 247, 41, 199, 61, 147, 64, 143, 33, 97, 32, 6, 126, 216, 140, 118,
    224, 140, 40, 127, 193, 148, 96, 0, 0, 0, 0,
]);

impl Address {
    /// The clock sysvar, `SysvarC1ock11111111111111111111111111111111`.
    pub const CLOCK: Address = Address([
        6, 167, 213, 23, 24, 199, 116, 201, 40, 86, 99, 152, 105, 29, 94, 182, 139, 94, 184, 163,
        155, 75, 109, 92, 115, 85, 91, 33, 0, 0, 0, 0,
    ]);
}

/// The chain's clock (the clock sysvar): read it from [`Address::CLOCK`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct ChainClock {
    pub slot: u64,
    pub epoch_start_timestamp: i64,
    pub epoch: u64,
    pub leader_schedule_epoch: u64,
    pub unix_timestamp: i64,
}

/// The clock sysvar's five little-endian 8-byte fields.
const CLOCK_LEN: usize = 40;

impl Decode for ChainClock {
    fn decode(owner: &Address, data: &[u8]) -> Result<Self, FeedError> {
        if *owner != SYSVAR_PROGRAM {
            return Err(FeedError::WrongOwner);
        }
        if data.len() < CLOCK_LEN {
            return Err(FeedError::Undecodable);
        }
        let word = |at: usize| -> [u8; 8] { data[at..at + 8].try_into().expect("an 8-byte range") };
        Ok(ChainClock {
            slot: u64::from_le_bytes(word(0)),
            epoch_start_timestamp: i64::from_le_bytes(word(8)),
            epoch: u64::from_le_bytes(word(16)),
            leader_schedule_epoch: u64::from_le_bytes(word(24)),
            unix_timestamp: i64::from_le_bytes(word(32)),
        })
    }
}

/// The SPL Token and Token-2022 programs, which own token accounts.
const TOKEN_PROGRAMS: [Address; 2] = [
    // TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA
    Address([
        6, 221, 246, 225, 215, 101, 161, 147, 217, 203, 225, 70, 206, 235, 121, 172, 28, 180, 133,
        237, 95, 91, 55, 145, 58, 140, 245, 133, 126, 255, 0, 169,
    ]),
    // TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb
    Address([
        6, 221, 246, 225, 238, 117, 143, 222, 24, 66, 93, 188, 228, 108, 205, 218, 182, 26, 252,
        77, 131, 185, 13, 39, 254, 189, 249, 40, 216, 161, 139, 252,
    ]),
];

/// A token account's balance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct TokenBalance {
    pub mint: Address,
    pub owner: Address,
    pub amount: TokenAtoms,
}

/// A token account's fixed part: mint, owner, amount, and the rest of the
/// 165 bytes every SPL Token account starts with (Token-2022 extensions
/// follow it).
const TOKEN_ACCOUNT_LEN: usize = 165;

impl Decode for TokenBalance {
    fn decode(owner: &Address, data: &[u8]) -> Result<Self, FeedError> {
        if !TOKEN_PROGRAMS.contains(owner) {
            return Err(FeedError::WrongOwner);
        }
        if data.len() < TOKEN_ACCOUNT_LEN {
            return Err(FeedError::Undecodable);
        }
        let address = |range: std::ops::Range<usize>| {
            Address(data[range].try_into().expect("a 32-byte range"))
        };
        let amount = u64::from_le_bytes(data[64..72].try_into().expect("an 8-byte range"));
        Ok(TokenBalance {
            mint: address(0..32),
            owner: address(32..64),
            amount: TokenAtoms::new(amount).expect("token atoms span every u64"),
        })
    }
}

/// An account's bytes, for what the kit has no decoder for yet: up to `N`
/// bytes, refused as [`FeedError::Undecodable`] beyond.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawAccount<const N: usize> {
    pub owner: Address,
    length: usize,
    bytes: [u8; N],
}

impl<const N: usize> RawAccount<N> {
    pub fn data(&self) -> &[u8] {
        &self.bytes[..self.length]
    }
}

impl<const N: usize> Decode for RawAccount<N> {
    fn decode(owner: &Address, data: &[u8]) -> Result<Self, FeedError> {
        const {
            assert!(
                N <= RAW_BYTES_MAX,
                "a raw feed holds at most RAW_BYTES_MAX bytes"
            )
        };
        if data.len() > N {
            return Err(FeedError::Undecodable);
        }
        let mut bytes = [0u8; N];
        bytes[..data.len()].copy_from_slice(data);
        Ok(RawAccount {
            owner: *owner,
            length: data.len(),
            bytes,
        })
    }
}

/// Declare a strategy's feeds: a struct of [`Reading`]s handed to `decide`,
/// a struct of [`Source`]s returned by `init`, and the [`Feeds`] glue.
///
/// ```
/// use mtx_kit::decide::*;
///
/// mtx_kit::feeds! {
///     pub struct Inputs, sources InputsSources {
///         treasury: TokenBalance,
///     }
/// }
/// ```
#[macro_export]
macro_rules! feeds {
    (
        $(#[$meta:meta])*
        $vis:vis struct $name:ident, sources $sources:ident {
            $($field:ident : $kind:ty),* $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq)]
        $vis struct $name {
            $(pub $field: $crate::decide::Reading<$kind>,)*
        }

        /// Where each of the feeds comes from.
        #[derive(Debug, Clone, Copy, PartialEq)]
        $vis struct $sources {
            $(pub $field: <$kind as $crate::decide::Feed>::Source,)*
        }

        const _: () = assert!(
            [$(stringify!($field)),*].len() <= $crate::decide::FEEDS_MAX,
            "a strategy declares at most FEEDS_MAX feeds"
        );

        impl $crate::decide::Feeds for $name {
            type Sources = $sources;

            fn requests(sources: &$sources, visit: &mut dyn FnMut($crate::decide::Request)) {
                $(visit(<$kind as $crate::decide::Feed>::request(&sources.$field));)*
            }

            fn read(reads: &mut $crate::decide::Reads<'_>) -> Self {
                $name { $($field: reads.take::<$kind>(),)* }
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
