//! The kit's general feeds: an account decoded, many accounts by place,
//! a program scan, an owner's holdings, an address's recent transactions
//! and their signers, the chain's clock. A venue's own watches (a pool, a
//! lending reserve) live with the venue.

use std::marker::PhantomData;

use super::{
    Address, Decode, FILTERS_MAX, Feed, FeedError, Filter, ProgramQuery, RAW_BYTES_MAX, Reader,
    SignatureInfo,
};
use crate::decide::{units::TokenAmount, window::Window};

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
    pub amount: TokenAmount,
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
            amount: TokenAmount::new(amount).expect("token atoms span every u64"),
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

/// Up to `N` accounts in one field, each decoded as `T`, by place.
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccountsSource<const N: usize> {
    addresses: [Option<Address>; N],
}

impl<const N: usize> Default for AccountsSource<N> {
    fn default() -> Self {
        AccountsSource {
            addresses: [None; N],
        }
    }
}

impl<const N: usize> AccountsSource<N> {
    /// Name, or clear, the account at `index`.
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
    type Source = AccountsSource<N>;

    fn prefetch(source: &AccountsSource<N>, visit: &mut dyn FnMut(Address)) {
        source
            .addresses
            .iter()
            .flatten()
            .for_each(|address| visit(*address));
    }

    fn read(source: &AccountsSource<N>, reader: &mut Reader<'_>) -> Result<Self, FeedError> {
        let named: Vec<Address> = source.addresses.iter().flatten().copied().collect();
        let mut found = reader.accounts(&named)?.into_iter();
        let mut items: [Option<Result<T, FeedError>>; N] = std::array::from_fn(|_| None);
        for (item, address) in items.iter_mut().zip(&source.addresses) {
            if address.is_some() {
                let account = found.next().expect("an account for every named place");
                *item = Some(match account {
                    None => Err(FeedError::Missing),
                    Some(account) => T::decode(&account.owner, &account.data),
                });
            }
        }
        Ok(Accounts { items })
    }
}

/// Up to `N` of a program's accounts that match a query, decoded as `T`, in
/// address order. What doesn't fit or doesn't decode is counted.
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

    pub fn query(&self) -> &ProgramQuery {
        &self.query
    }
}

impl<T: Decode + Copy, const N: usize> Feed for Scan<T, N> {
    type Source = ScanSource<T, N>;

    fn read(source: &ScanSource<T, N>, reader: &mut Reader<'_>) -> Result<Self, FeedError> {
        let mut scan = Scan {
            found: Window::new(),
            undecodable: 0,
        };
        for (address, account) in reader.program_accounts(&source.query)? {
            match T::decode(&account.owner, &account.data) {
                Ok(value) => scan.found.push((address, value)),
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
    pub amount: TokenAmount,
    /// How many token accounts hold it.
    pub accounts: u32,
}

/// Where [`Holdings`] are read from: a mint, held by `owner` or, `None`, by
/// the session's authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoldingsSource {
    pub owner: Option<Address>,
    pub mint: Address,
}

impl Feed for Holdings {
    type Source = HoldingsSource;

    fn read(source: &HoldingsSource, reader: &mut Reader<'_>) -> Result<Self, FeedError> {
        let owner = source
            .owner
            .or(reader.session().authority)
            .ok_or(FeedError::Missing)?;
        let found = reader.token_accounts(&owner, &source.mint)?;
        let mut total: u64 = 0;
        for (_, account) in &found {
            let balance = <TokenBalance as Decode>::decode(&account.owner, &account.data)?;
            total = total.saturating_add(balance.amount.get());
        }
        Ok(Holdings {
            amount: TokenAmount::new(total).expect("token atoms span every u64"),
            accounts: u32::try_from(found.len()).unwrap_or(u32::MAX),
        })
    }
}

/// An address's newest transactions, up to `N`, newest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Signatures<const N: usize> {
    pub list: Window<SignatureInfo, N>,
}

/// Where [`Signatures`] and [`Signers`] are read from: an address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddressSource {
    pub address: Address,
}

impl<const N: usize> Feed for Signatures<N> {
    type Source = AddressSource;

    fn read(source: &AddressSource, reader: &mut Reader<'_>) -> Result<Self, FeedError> {
        let limit = u16::try_from(N).unwrap_or(u16::MAX);
        Ok(Signatures {
            list: Window::of(reader.signatures(&source.address, limit)?),
        })
    }
}

/// Who traded on an address lately: its newest successful transactions'
/// fee payers, up to `N`, newest first, each with the slot it first
/// appears at among them. The kit reads the signatures, then each
/// transaction; a strategy only names the address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Signers<const N: usize> {
    pub list: Window<(Address, u64), N>,
}

impl<const N: usize> Feed for Signers<N> {
    type Source = AddressSource;

    fn read(source: &AddressSource, reader: &mut Reader<'_>) -> Result<Self, FeedError> {
        let limit = u16::try_from(N).unwrap_or(u16::MAX);
        let mut signers: Vec<(Address, u64)> = Vec::with_capacity(N);
        for info in reader.signatures(&source.address, limit)? {
            if info.failed {
                continue;
            }
            let Some(transaction) = reader.transaction(&info.signature)? else {
                continue;
            };
            let Some(payer) = transaction.payer() else {
                continue;
            };
            match signers.iter_mut().find(|(known, _)| *known == payer) {
                // Newest first: an older appearance moves its first slot back.
                Some((_, slot)) => *slot = (*slot).min(transaction.slot),
                None => signers.push((payer, transaction.slot)),
            }
        }
        Ok(Signers {
            list: Window::of(signers),
        })
    }
}
