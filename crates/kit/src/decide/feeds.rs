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

use super::{market::Signature, units::TokenAtoms, window::Window};

/// The most feeds (fields) a strategy declares: a struct a reader can take
/// in at a glance. A field may read several accounts ([`Accounts`]); the
/// reads of a step are bounded by `READ_ACCOUNTS_MAX` in all.
pub const FEEDS_MAX: usize = 32;

/// The most accounts one round of a step's reads names: twelve pools with
/// their configs and a score of tick arrays each, in three batches of the
/// host's hundred.
pub const READ_ACCOUNTS_MAX: usize = 300;

/// The largest account [`RawAccount`] holds: a spot book's market account
/// is a few hundred kilobytes, and a raw feed is held on the heap and read by
/// reference, so a megabyte bounds it without copying it.
pub const RAW_BYTES_MAX: usize = 1 << 20;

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

/// What a feed asks the host to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    /// One account.
    Account(Address),
    /// Every account of a program that matches the filters
    /// (`getProgramAccounts`).
    Program(ProgramQuery),
    /// Every token account `owner` holds of `mint`
    /// (`getTokenAccountsByOwner`).
    TokenAccounts { owner: Address, mint: Address },
    /// The newest transactions naming `address`, up to `limit`
    /// (`getSignaturesForAddress`).
    Signatures { address: Address, limit: u16 },
    /// One transaction (`getTransaction`).
    Transaction(Signature),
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
    /// A list of accounts (a program scan, an owner's token accounts), by
    /// address.
    List(&'a [(Address, AccountData<'a>)]),
    /// An address's newest transactions, newest first.
    Signatures(&'a [SignatureInfo]),
    /// A transaction, if the host has it.
    Transaction(Option<&'a TransactionInfo>),
}

/// One of an address's transactions, as its signature list names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignatureInfo {
    pub signature: Signature,
    pub slot: u64,
    /// Whether it failed.
    pub failed: bool,
}

/// The most account keys of a transaction a feed keeps: a v0 message
/// names at most 64 without lookup tables.
pub const TRANSACTION_KEYS_MAX: usize = 64;

/// A transaction: where it landed, whether it failed, and the accounts its
/// message names, the fee payer (its first signer) first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransactionInfo {
    pub slot: u64,
    pub failed: bool,
    pub keys: Window<Address, TRANSACTION_KEYS_MAX>,
}

impl TransactionInfo {
    /// The fee payer: the first signer.
    pub fn payer(&self) -> Option<Address> {
        self.keys.iter().next().copied()
    }
}

/// An address's newest transactions, up to `N`, newest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Signatures<const N: usize> {
    pub list: Window<SignatureInfo, N>,
}

/// Where [`Signatures`] are read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignaturesSource {
    pub address: Address,
}

impl<const N: usize> Feed for Signatures<N> {
    type Source = SignaturesSource;

    fn requests(source: &SignaturesSource, visit: &mut dyn FnMut(Request)) {
        let limit = u16::try_from(N).unwrap_or(u16::MAX);
        visit(Request::Signatures {
            address: source.address,
            limit,
        });
    }

    fn decode(
        _: &SignaturesSource,
        reads: &[Result<Read<'_>, FeedError>],
    ) -> Result<Self, FeedError> {
        match reads.first().expect("one read for signatures") {
            Err(error) => Err(*error),
            Ok(Read::Signatures(list)) => Ok(Signatures {
                list: Window::of(list.iter().copied()),
            }),
            Ok(_) => unreachable!("signatures are read as signatures"),
        }
    }
}

/// Up to `N` transactions by signature, by place: the ones a
/// [`Signatures`] feed named, read in the next round
/// ([`Strategy::follow`](super::Strategy::follow)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Transactions<const N: usize> {
    items: [Option<Result<TransactionInfo, FeedError>>; N],
}

impl<const N: usize> Transactions<N> {
    pub fn get(&self, index: usize) -> Option<&Result<TransactionInfo, FeedError>> {
        self.items.get(index)?.as_ref()
    }

    pub fn iter(&self) -> impl Iterator<Item = (usize, &Result<TransactionInfo, FeedError>)> + '_ {
        self.items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| Some((index, item.as_ref()?)))
    }
}

/// Where [`Transactions`] are read from: up to `N` signatures, by place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransactionsSource<const N: usize> {
    signatures: [Option<Signature>; N],
}

impl<const N: usize> Default for TransactionsSource<N> {
    fn default() -> Self {
        TransactionsSource {
            signatures: [None; N],
        }
    }
}

impl<const N: usize> TransactionsSource<N> {
    /// Name, or clear, the transaction at `index`.
    pub fn set(&mut self, index: usize, signature: Option<Signature>) -> Result<(), FeedError> {
        let slot = self
            .signatures
            .get_mut(index)
            .ok_or(FeedError::Undecodable)?;
        *slot = signature;
        Ok(())
    }
}

impl<const N: usize> Feed for Transactions<N> {
    type Source = TransactionsSource<N>;

    fn requests(source: &Self::Source, visit: &mut dyn FnMut(Request)) {
        for signature in source.signatures.iter().flatten() {
            visit(Request::Transaction(*signature));
        }
    }

    fn decode(
        source: &Self::Source,
        reads: &[Result<Read<'_>, FeedError>],
    ) -> Result<Self, FeedError> {
        let mut reads = reads.iter();
        let mut items = [None; N];
        for (item, signature) in items.iter_mut().zip(&source.signatures) {
            if signature.is_some() {
                *item = Some(
                    match reads.next().expect("a read for every named transaction") {
                        Err(error) => Err(*error),
                        Ok(Read::Transaction(Some(info))) => Ok(**info),
                        Ok(Read::Transaction(None)) => Err(FeedError::Missing),
                        Ok(_) => unreachable!("a transaction is read as a transaction"),
                    },
                );
            }
        }
        Ok(Transactions { items })
    }
}

/// A kind of feed: what it asks the host to read, and how its value is
/// decoded from the reads. Every [`Decode`] type is one, read from one
/// account; [`Accounts`], [`Scan`] and [`Holdings`] read several.
pub trait Feed: Sized {
    type Source: Copy + PartialEq + std::fmt::Debug;

    /// The reads this source needs, in order.
    fn requests(source: &Self::Source, visit: &mut dyn FnMut(Request));

    /// The value, from one read per request, in the same order.
    fn decode(
        source: &Self::Source,
        reads: &[Result<Read<'_>, FeedError>],
    ) -> Result<Self, FeedError>;
}

impl<T: Decode> Feed for T {
    type Source = Source<T>;

    fn requests(source: &Source<T>, visit: &mut dyn FnMut(Request)) {
        visit(Request::Account(source.address));
    }

    fn decode(_: &Source<T>, reads: &[Result<Read<'_>, FeedError>]) -> Result<Self, FeedError> {
        match reads.first().expect("one read for an account's feed") {
            Err(error) => Err(*error),
            Ok(Read::Account(Some(account))) => T::decode(&account.owner, account.data),
            Ok(Read::Account(None)) => Err(FeedError::Missing),
            Ok(_) => unreachable!("an account's feed is read as an account"),
        }
    }
}

/// Up to `N` accounts in one field, each decoded as `T`: the tick arrays
/// around a pool's price, the reserves of a market. Each has its own
/// result; a slot with no address has none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Accounts<T, const N: usize> {
    items: [Option<Result<T, FeedError>>; N],
}

impl<T, const N: usize> Accounts<T, N> {
    /// The account at `index` of the source, if it named one there.
    pub fn get(&self, index: usize) -> Option<&Result<T, FeedError>> {
        self.items.get(index)?.as_ref()
    }

    /// Every account the source named, with its place.
    pub fn iter(&self) -> impl Iterator<Item = (usize, &Result<T, FeedError>)> + '_ {
        self.items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| Some((index, item.as_ref()?)))
    }
}

/// Where an [`Accounts`] reads from: up to `N` addresses, by place.
pub struct AccountsSource<T, const N: usize> {
    addresses: [Option<Address>; N],
    value: PhantomData<fn() -> T>,
}

impl<T, const N: usize> Clone for AccountsSource<T, N> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T, const N: usize> Copy for AccountsSource<T, N> {}

impl<T, const N: usize> PartialEq for AccountsSource<T, N> {
    fn eq(&self, other: &Self) -> bool {
        self.addresses == other.addresses
    }
}

impl<T, const N: usize> std::fmt::Debug for AccountsSource<T, N> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "AccountsSource({} of {N})",
            self.addresses.iter().flatten().count()
        )
    }
}

impl<T: Decode, const N: usize> Default for AccountsSource<T, N> {
    fn default() -> Self {
        AccountsSource {
            addresses: [None; N],
            value: PhantomData,
        }
    }
}

impl<T: Decode, const N: usize> AccountsSource<T, N> {
    /// Name, or clear, the account at `index`; past `N`, nothing is named.
    pub fn set(&mut self, index: usize, address: Option<Address>) -> Result<(), FeedError> {
        let slot = self
            .addresses
            .get_mut(index)
            .ok_or(FeedError::Undecodable)?;
        *slot = address;
        Ok(())
    }

    pub fn addresses(&self) -> &[Option<Address>; N] {
        &self.addresses
    }
}

impl<T: Decode, const N: usize> Feed for Accounts<T, N> {
    type Source = AccountsSource<T, N>;

    fn requests(source: &Self::Source, visit: &mut dyn FnMut(Request)) {
        for address in source.addresses.iter().flatten() {
            visit(Request::Account(*address));
        }
    }

    fn decode(
        source: &Self::Source,
        reads: &[Result<Read<'_>, FeedError>],
    ) -> Result<Self, FeedError> {
        // One read per named place, in the places' order.
        let mut reads = reads.iter();
        let mut items: [Option<Result<T, FeedError>>; N] = std::array::from_fn(|_| None);
        for (item, address) in items.iter_mut().zip(&source.addresses) {
            if let Some(address) = address {
                let read = reads.next().expect("a read for every named place");
                *item = Some(<T as Feed>::decode(
                    &Source::at(*address),
                    std::slice::from_ref(read),
                ));
            }
        }
        Ok(Accounts { items })
    }
}

/// Up to `N` of a program's accounts that match a query, decoded as `T`, in
/// address order: the obligations of a lending market, say. What doesn't
/// fit or doesn't decode is counted, not dropped silently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scan<T: Decode + Copy, const N: usize> {
    pub found: Window<(Address, T), N>,
    /// Matching accounts that didn't decode as `T`.
    pub undecodable: u32,
}

#[cfg(kani)]
impl<T: Decode + Copy + kani::Arbitrary, const N: usize> kani::Arbitrary for Scan<T, N> {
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

impl<T: Decode + Copy, const N: usize> Feed for Scan<T, N> {
    type Source = ScanSource<T, N>;

    fn requests(source: &ScanSource<T, N>, visit: &mut dyn FnMut(Request)) {
        visit(Request::Program(source.query));
    }

    fn decode(
        _: &ScanSource<T, N>,
        reads: &[Result<Read<'_>, FeedError>],
    ) -> Result<Self, FeedError> {
        let accounts = match reads.first().expect("one read for a scan") {
            Err(error) => return Err(*error),
            Ok(Read::List(accounts)) => *accounts,
            Ok(_) => unreachable!("a scan is read as a list"),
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

/// What an owner holds of one mint, over all its token accounts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct Holdings {
    /// The total, saturating at `u64::MAX`.
    pub amount: TokenAtoms,
    /// How many token accounts hold it.
    pub accounts: u32,
}

/// Where [`Holdings`] are read from: an owner and a mint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoldingsSource {
    pub owner: Address,
    pub mint: Address,
}

impl Feed for Holdings {
    type Source = HoldingsSource;

    fn requests(source: &HoldingsSource, visit: &mut dyn FnMut(Request)) {
        visit(Request::TokenAccounts {
            owner: source.owner,
            mint: source.mint,
        });
    }

    fn decode(
        _: &HoldingsSource,
        reads: &[Result<Read<'_>, FeedError>],
    ) -> Result<Self, FeedError> {
        let accounts = match reads.first().expect("one read for holdings") {
            Err(error) => return Err(*error),
            Ok(Read::List(accounts)) => *accounts,
            Ok(_) => unreachable!("holdings are read as a list"),
        };
        let mut total: u64 = 0;
        for (_, account) in accounts {
            let balance = <TokenBalance as Decode>::decode(&account.owner, account.data)?;
            total = total.saturating_add(balance.amount.get());
        }
        Ok(Holdings {
            amount: TokenAtoms::new(total).expect("token atoms span every u64"),
            accounts: u32::try_from(accounts.len()).unwrap_or(u32::MAX),
        })
    }
}

/// A strategy's feeds: a struct [`feeds!`](crate::feeds) writes. `()` for
/// none.
pub trait Feeds: Sized {
    /// Where each feed comes from: a source per field.
    type Sources: Copy;

    /// Every source's request, in field order.
    fn requests(sources: &Self::Sources, visit: &mut dyn FnMut(Request));

    /// The feeds from the host's reads, in field order.
    fn read(sources: &Self::Sources, reads: &mut Reads<'_>) -> Self;
}

impl Feeds for () {
    type Sources = ();

    fn requests(_: &(), _: &mut dyn FnMut(Request)) {}

    fn read(_: &(), _: &mut Reads<'_>) {}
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

    /// The next feed, from `source`, decoded as `F`: each call takes the
    /// reads its source requested.
    pub fn take<F: Feed>(&mut self, source: &F::Source) -> Reading<F> {
        let mut count = 0;
        F::requests(source, &mut |_| count += 1);
        let (start, end) = (self.next, self.next + count);
        self.next = end;
        let value = match self.reads {
            None => Err(FeedError::Unavailable),
            Some(reads) => F::decode(
                source,
                reads
                    .get(start..end)
                    .expect("a read for every request, in order"),
            ),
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
/// bytes (at most [`RAW_BYTES_MAX`]), refused as
/// [`FeedError::Undecodable`] beyond. Held on the heap: a feed is read by
/// reference, and a pool's tick arrays are kilobytes each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawAccount<const N: usize> {
    pub owner: Address,
    bytes: Vec<u8>,
}

impl<const N: usize> RawAccount<N> {
    pub fn data(&self) -> &[u8] {
        &self.bytes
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
        Ok(RawAccount {
            owner: *owner,
            bytes: data.to_vec(),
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

        impl $crate::decide::Feeds for $name {
            type Sources = $sources;

            fn requests(sources: &$sources, visit: &mut dyn FnMut($crate::decide::Request)) {
                $(<$kind as $crate::decide::Feed>::requests(&sources.$field, visit);)*
            }

            fn read(sources: &$sources, reads: &mut $crate::decide::Reads<'_>) -> Self {
                $name { $($field: reads.take::<$kind>(&sources.$field),)* }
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
