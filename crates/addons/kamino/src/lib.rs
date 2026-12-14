//! Kamino Lend, as a liquidator or a borrower watches it: a reserve, its
//! lending market's liquidation rules, the market's obligations, and the
//! Scope prices a reserve is priced from.
//!
//! A strategy names a reserve by its venue; each watch finds the reserve's
//! address in the session, and the accounts it leads to (its market, its
//! Scope prices, their mappings) in the accounts themselves, so nothing is
//! read from metadata and a step reads each account once.
//!
//! Amounts are in [`Scale::POOL`] lots: a billionth of a token, exact for a
//! reserve's mint (at most nine decimals). What Kamino keeps in 2^60ths
//! (prices, borrowed amounts, fees) is kept as it is, raw, beside the exact
//! conversions, so a strategy that values in Kamino's own arithmetic loses
//! nothing.
//!
//! [`Scale::POOL`]: mtx_addon_kit::decide::Scale::POOL

use mtx_addon_kit::decide::{
    Address, Bps, Bytes, ChainAccount, FILTER_BYTES_MAX, FILTERS_MAX, Feed, FeedError, Filter,
    Price, ProgramQuery, Reader, ReserveId, Size, VenueId, VenueKind, Watched, Window,
    units::BPS_MAX,
};

/// Kamino Lend, `KLend2g3cP87fffoy8q1mQqGKjrxjC8boSyAYavgmjD`.
pub const KLEND: Address = Address([
    4, 178, 172, 177, 18, 88, 204, 227, 104, 44, 65, 139, 168, 114, 255, 61, 249, 17, 2, 113, 47,
    21, 175, 18, 182, 190, 105, 179, 67, 91, 0, 8,
]);

/// Scope, `HFn8GnPADiny6XqUoWE8uRPPxb29ikn4yTuPa9MF2fWJ`.
pub const SCOPE: Address = Address([
    241, 132, 37, 68, 185, 143, 22, 221, 129, 231, 167, 12, 131, 77, 133, 134, 12, 88, 187, 200,
    219, 82, 194, 31, 226, 188, 76, 223, 202, 47, 94, 3,
]);

/// Kamino's fixed-point scale: its amounts and prices are in 2^60ths.
pub const SF_BITS: u32 = 60;

/// A Scope chain entry that names nothing.
pub const NO_ENTRY: u16 = u16::MAX;

/// Scope's price entries in one prices account.
pub const SCOPE_ENTRIES: usize = 512;

/// The most decimals a reserve's mint may have for its amounts to be whole
/// lots: the pools' units are billionths.
const LOT_DECIMALS: u32 = 9;

/// A reserve's parts (klend's `Reserve`): its lending market, its mint, its
/// liquidity's numbers, its collateral's supply, its liquidation terms, its
/// borrow factor, and its Scope configuration.
mod reserve_at {
    pub const MARKET: usize = 32;
    pub const MINT: usize = 128;
    pub const AVAILABLE: usize = 224;
    pub const BORROWED_SF: usize = 232;
    pub const PRICE_SF: usize = 248;
    pub const DECIMALS: usize = 272;
    pub const PROTOCOL_FEES_SF: usize = 344;
    pub const REFERRER_FEES_SF: usize = 360;
    pub const PENDING_REFERRER_FEES_SF: usize = 376;
    pub const COLLATERAL_SUPPLY: usize = 2592;
    pub const PROTOCOL_LIQUIDATION_FEE_PCT: usize = 4871;
    pub const LIQUIDATION_THRESHOLD_PCT: usize = 4873;
    pub const MIN_LIQUIDATION_BONUS_BPS: usize = 4874;
    pub const BORROW_FACTOR_PCT: usize = 5008;
    pub const SCOPE_PRICES: usize = 5112;
    pub const PRICE_CHAIN: usize = 5144;
    /// The last byte read, past the price chain's four entries.
    pub const END: usize = PRICE_CHAIN + 8;
}

/// A lending market's liquidation rules and its elevation groups.
mod market_at {
    pub const CLOSE_FACTOR_PCT: usize = 126;
    pub const MIN_FULL_LIQUIDATION_USD: usize = 128;
    pub const MAX_LIQUIDATABLE_USD_AT_ONCE: usize = 136;
    pub const ELEVATION_GROUPS: usize = 200;
    pub const ELEVATION_GROUP_LEN: usize = 72;
    pub const GROUP_ID: usize = 2;
    pub const GROUP_THRESHOLD_PCT: usize = 4;
    pub const END: usize = ELEVATION_GROUPS + ELEVATION_GROUP_LEN * super::ELEVATION_GROUPS_MAX;
}

/// An obligation's account and its parts (klend's `Obligation`).
mod obligation_at {
    pub const LEN: usize = 3344;
    pub const MARKET: usize = 32;
    pub const OWNER: usize = 64;
    pub const DEPOSITS: usize = 96;
    pub const DEPOSIT_LEN: usize = 136;
    pub const BORROWS: usize = 1208;
    pub const BORROW_LEN: usize = 200;
    pub const BORROWED_SF: usize = 88;
    pub const ELEVATION_GROUP: usize = 2285;
}

/// Scope's accounts: a prices account names its mappings and holds 512
/// dated prices; the mappings hold each entry's `FixedPrice` in
/// `OracleMappings::generic`, 20 bytes per entry, after a discriminator,
/// 512 keys, types, two-byte tolerances, TWAP masks and two-byte reference
/// prices (Scope `a09283d`).
mod scope_at {
    pub const PRICES_MAPPINGS: usize = 8;
    pub const PRICES_ENTRIES: usize = 8 + 32;
    pub const PRICE_LEN: usize = 56;
    pub const MAPPINGS_GENERIC: usize = 8 + 512 * 32 + 512 + 512 * 2 + 512 + 512 * 2;
    pub const GENERIC_LEN: usize = 20;
}

/// The most elevation groups a lending market has.
pub const ELEVATION_GROUPS_MAX: usize = 32;

/// The most deposits and borrows an obligation holds.
pub const DEPOSITS_MAX: usize = 8;
pub const BORROWS_MAX: usize = 5;

/// A Kamino reserve, as its venue names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reserve {
    pub venue: ReserveId,
    pub address: Address,
    pub market: Address,
    pub mint: Address,
    pub decimals: u8,
    /// USD per whole token, as the reserve last refreshed it, in 2^60ths.
    pub price_sf: u128,
    /// The liquidity it holds, in atoms, and what is borrowed and owed in
    /// fees, in 2^60ths of atoms.
    pub available_atoms: u64,
    pub borrowed_sf: u128,
    pub protocol_fees_sf: u128,
    pub referrer_fees_sf: u128,
    pub pending_referrer_fees_sf: u128,
    /// Collateral tokens minted against its liquidity.
    pub collateral_supply: u64,
    pub liquidation_threshold: Bps,
    /// Debt counts at this share of its value: can be past a whole.
    pub borrow_factor_pct: u64,
    pub min_liquidation_bonus: Bps,
    /// The protocol's share of a liquidation's bonus, where it says one.
    pub protocol_liquidation_fee: Option<Bps>,
    /// The Scope prices account and the entries it is priced from.
    pub scope: Option<ScopeChain>,
}

/// Where a reserve's price comes from in Scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopeChain {
    pub prices: Address,
    /// The entries multiplied together; [`NO_ENTRY`] past the last.
    pub chain: [u16; 4],
}

impl ScopeChain {
    /// The chain's first entry: the one a pushed price is written to.
    pub fn head(&self) -> Option<u16> {
        Some(self.chain[0])
            .filter(|entry| *entry != NO_ENTRY && usize::from(*entry) < SCOPE_ENTRIES)
    }
}

/// Lending intents are placed on a reserve read this step as on its id:
/// `intents.on(&reserve)`.
impl Watched for Reserve {
    type Id = ReserveId;

    fn market_id(&self) -> ReserveId {
        self.venue
    }
}

impl Reserve {
    /// `atoms` of the reserve's mint in lots, exactly.
    pub fn lots(&self, atoms: u64) -> Result<Size, FeedError> {
        let factor = 10u64.pow(LOT_DECIMALS - u32::from(self.decimals));
        let lots = atoms.checked_mul(factor).ok_or(FeedError::Undecodable)?;
        Size::new(lots).map_err(|_| FeedError::Undecodable)
    }

    /// Its price in the pools' ticks (a billionth of a dollar), rounded
    /// down: what a liquidator values collateral at, never above the
    /// reserve's own.
    pub fn price_ticks_floor(&self) -> Option<Price> {
        let ticks = self.price_sf.checked_mul(1_000_000_000)? >> SF_BITS;
        Price::new(u64::try_from(ticks).ok()?).ok()
    }

    /// The liquidity the collateral is a claim on, in 2^60ths of atoms: what
    /// it holds and lends, less the fees it owes.
    pub fn liquidity_supply_sf(&self) -> u128 {
        let held = (u128::from(self.available_atoms) << SF_BITS).saturating_add(self.borrowed_sf);
        held.saturating_sub(self.protocol_fees_sf)
            .saturating_sub(self.referrer_fees_sf)
            .saturating_sub(self.pending_referrer_fees_sf)
    }

    /// `collateral` tokens' worth of the reserve's liquidity, in atoms,
    /// rounded down: what a deposit counts for, never more. One for one
    /// before anything is minted.
    pub fn collateral_to_atoms_floor(&self, collateral: u64) -> u64 {
        if self.collateral_supply == 0 {
            return collateral;
        }
        let supply = self.liquidity_supply_sf() >> SF_BITS;
        let atoms =
            u128::from(collateral).saturating_mul(supply) / u128::from(self.collateral_supply);
        u64::try_from(atoms).unwrap_or(u64::MAX)
    }

    /// The reserve at `address` from its account.
    pub fn decode(
        venue: ReserveId,
        address: Address,
        account: &ChainAccount,
    ) -> Result<Reserve, FeedError> {
        if account.owner != KLEND {
            return Err(FeedError::WrongOwner);
        }
        let data = &account.data;
        if data.len() < reserve_at::END {
            return Err(FeedError::Undecodable);
        }
        let decimals =
            u8::try_from(u64_at(data, reserve_at::DECIMALS)).map_err(|_| FeedError::Undecodable)?;
        if u32::from(decimals) > LOT_DECIMALS {
            return Err(FeedError::Undecodable);
        }
        let pct =
            |at: usize| Bps::new(u16::from(data[at]) * 100).map_err(|_| FeedError::Undecodable);
        let protocol_pct = data[reserve_at::PROTOCOL_LIQUIDATION_FEE_PCT];
        let bonus = u16::from_le_bytes([
            data[reserve_at::MIN_LIQUIDATION_BONUS_BPS],
            data[reserve_at::MIN_LIQUIDATION_BONUS_BPS + 1],
        ]);
        Ok(Reserve {
            venue,
            address,
            market: key(data, reserve_at::MARKET),
            mint: key(data, reserve_at::MINT),
            decimals,
            price_sf: u128_at(data, reserve_at::PRICE_SF),
            available_atoms: u64_at(data, reserve_at::AVAILABLE),
            borrowed_sf: u128_at(data, reserve_at::BORROWED_SF),
            protocol_fees_sf: u128_at(data, reserve_at::PROTOCOL_FEES_SF),
            referrer_fees_sf: u128_at(data, reserve_at::REFERRER_FEES_SF),
            pending_referrer_fees_sf: u128_at(data, reserve_at::PENDING_REFERRER_FEES_SF),
            collateral_supply: u64_at(data, reserve_at::COLLATERAL_SUPPLY),
            liquidation_threshold: pct(reserve_at::LIQUIDATION_THRESHOLD_PCT)?,
            borrow_factor_pct: u64_at(data, reserve_at::BORROW_FACTOR_PCT),
            min_liquidation_bonus: Bps::new(bonus.min(BPS_MAX))
                .map_err(|_| FeedError::Undecodable)?,
            protocol_liquidation_fee: (protocol_pct <= 100)
                .then(|| pct(reserve_at::PROTOCOL_LIQUIDATION_FEE_PCT))
                .transpose()?,
            scope: scope_chain(data),
        })
    }
}

/// The reserve's Scope prices account and chain, if it names one.
fn scope_chain(data: &[u8]) -> Option<ScopeChain> {
    let prices = key(data, reserve_at::SCOPE_PRICES);
    if prices == Address::default() {
        return None;
    }
    let mut chain = [NO_ENTRY; 4];
    for (index, entry) in chain.iter_mut().enumerate() {
        let at = reserve_at::PRICE_CHAIN + 2 * index;
        *entry = u16::from_le_bytes([data[at], data[at + 1]]);
    }
    Some(ScopeChain { prices, chain })
}

/// A lending venue's reserve address, from the session.
fn reserve_address(venue: VenueId, reader: &Reader<'_>) -> Result<Address, FeedError> {
    let info = reader
        .session()
        .venues
        .get(venue.index())
        .ok_or(FeedError::Missing)?;
    if info.kind != VenueKind::Lending {
        return Err(FeedError::WrongOwner);
    }
    info.address.ok_or(FeedError::Missing)
}

impl Feed for Reserve {
    type Source = ReserveId;

    fn read(venue: &ReserveId, reader: &mut Reader<'_>) -> Result<Self, FeedError> {
        let address = reserve_address(venue.venue(), reader)?;
        let account = reader.account(address)?.ok_or(FeedError::Missing)?;
        Reserve::decode(*venue, address, &account)
    }

    fn prefetch(_: &ReserveId, _: &mut dyn FnMut(Address)) {
        // The address is the session's: `read` finds it, and the reader
        // caches the account for every watch of the reserve.
    }
}

/// A lending market's liquidation rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LendingMarket {
    pub address: Address,
    /// The share of an obligation's debt one liquidation may repay.
    pub close_factor: Bps,
    /// Debt under this many dollars is liquidated in full.
    pub min_full_liquidation_usd: u64,
    /// The most dollars liquidated at once; zero for no limit.
    pub max_liquidatable_usd_at_once: u64,
    /// Each elevation group's liquidation threshold, at its id less one
    /// (id 0 is no group).
    pub elevation_groups: [Option<Bps>; ELEVATION_GROUPS_MAX],
}

impl LendingMarket {
    /// An elevation group's liquidation threshold, for an obligation's
    /// group id: `None` for no group or one the market doesn't define.
    pub fn group_threshold(&self, id: u8) -> Option<Bps> {
        let index = usize::from(id).checked_sub(1)?;
        self.elevation_groups.get(index).copied().flatten()
    }

    fn decode(address: Address, account: &ChainAccount) -> Result<LendingMarket, FeedError> {
        if account.owner != KLEND {
            return Err(FeedError::WrongOwner);
        }
        let data = &account.data;
        if data.len() < market_at::END {
            return Err(FeedError::Undecodable);
        }
        let mut elevation_groups = [None; ELEVATION_GROUPS_MAX];
        for index in 0..ELEVATION_GROUPS_MAX {
            let at = market_at::ELEVATION_GROUPS + market_at::ELEVATION_GROUP_LEN * index;
            let id = usize::from(data[at + market_at::GROUP_ID]);
            let threshold = data[at + market_at::GROUP_THRESHOLD_PCT];
            if id > 0 && id <= ELEVATION_GROUPS_MAX && threshold > 0 && threshold <= 100 {
                elevation_groups[id - 1] =
                    Some(Bps::new(u16::from(threshold) * 100).expect("a share is at most a whole"));
            }
        }
        let close_pct = data[market_at::CLOSE_FACTOR_PCT].min(100);
        Ok(LendingMarket {
            address,
            close_factor: Bps::new(u16::from(close_pct) * 100).expect("a share is at most a whole"),
            min_full_liquidation_usd: u64_at(data, market_at::MIN_FULL_LIQUIDATION_USD),
            max_liquidatable_usd_at_once: u64_at(data, market_at::MAX_LIQUIDATABLE_USD_AT_ONCE),
            elevation_groups,
        })
    }
}

/// The lending market of a reserve's venue, or at an address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarketSource {
    /// The market the reserve at this venue belongs to.
    Of(ReserveId),
    At(Address),
}

impl MarketSource {
    fn address(&self, reader: &mut Reader<'_>) -> Result<Address, FeedError> {
        match self {
            MarketSource::Of(venue) => Ok(Reserve::read(venue, reader)?.market),
            MarketSource::At(address) => Ok(*address),
        }
    }
}

impl Feed for LendingMarket {
    type Source = MarketSource;

    fn read(source: &MarketSource, reader: &mut Reader<'_>) -> Result<Self, FeedError> {
        let address = source.address(reader)?;
        let account = reader.account(address)?.ok_or(FeedError::Missing)?;
        LendingMarket::decode(address, &account)
    }
}

/// One of an obligation's deposits: collateral tokens of a reserve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Deposit {
    pub reserve: Address,
    pub collateral: u64,
}

/// One of an obligation's borrows: atoms of a reserve, in 2^60ths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Borrow {
    pub reserve: Address,
    pub borrowed_sf: u128,
}

/// A Kamino obligation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Obligation {
    pub address: Address,
    pub owner: Address,
    /// Its elevation group's id; zero for none.
    pub elevation_group: u8,
    pub deposits: [Option<Deposit>; DEPOSITS_MAX],
    pub borrows: [Option<Borrow>; BORROWS_MAX],
}

impl Obligation {
    fn decode(address: Address, account: &ChainAccount) -> Result<Obligation, FeedError> {
        if account.owner != KLEND {
            return Err(FeedError::WrongOwner);
        }
        let data = &account.data;
        if data.len() != obligation_at::LEN {
            return Err(FeedError::Undecodable);
        }
        let empty = Address::default();
        let mut deposits = [None; DEPOSITS_MAX];
        for (index, slot) in deposits.iter_mut().enumerate() {
            let at = obligation_at::DEPOSITS + index * obligation_at::DEPOSIT_LEN;
            let reserve = key(data, at);
            if reserve != empty {
                *slot = Some(Deposit {
                    reserve,
                    collateral: u64_at(data, at + 32),
                });
            }
        }
        let mut borrows = [None; BORROWS_MAX];
        for (index, slot) in borrows.iter_mut().enumerate() {
            let at = obligation_at::BORROWS + index * obligation_at::BORROW_LEN;
            let reserve = key(data, at);
            if reserve != empty {
                *slot = Some(Borrow {
                    reserve,
                    borrowed_sf: u128_at(data, at + obligation_at::BORROWED_SF),
                });
            }
        }
        Ok(Obligation {
            address,
            owner: key(data, obligation_at::OWNER),
            elevation_group: data[obligation_at::ELEVATION_GROUP],
            deposits,
            borrows,
        })
    }
}

/// Up to `N` of a lending market's obligations, in address order. What
/// doesn't fit is counted in the window, what doesn't decode here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Obligations<const N: usize> {
    pub found: Window<Obligation, N>,
    pub undecodable: u32,
}

impl<const N: usize> Feed for Obligations<N> {
    type Source = MarketSource;

    fn read(source: &MarketSource, reader: &mut Reader<'_>) -> Result<Self, FeedError> {
        let market = source.address(reader)?;
        let mut obligations = Obligations {
            found: Window::new(),
            undecodable: 0,
        };
        for (address, account) in reader.program_accounts(&obligations_query(market))? {
            match Obligation::decode(address, &account) {
                Ok(obligation) => obligations.found.push(obligation),
                Err(_) => obligations.undecodable = obligations.undecodable.saturating_add(1),
            }
        }
        Ok(obligations)
    }
}

/// Every obligation of `market`: Kamino's accounts of an obligation's size
/// that name it.
pub fn obligations_query(market: Address) -> ProgramQuery {
    let mut filters = [None; FILTERS_MAX];
    filters[0] = Some(Filter::DataSize(obligation_at::LEN as u64));
    filters[1] = Some(Filter::Memcmp {
        offset: obligation_at::MARKET as u32,
        bytes: Bytes::<FILTER_BYTES_MAX>::of(&market.0).expect("an address fits a filter"),
    });
    ProgramQuery {
        program: KLEND,
        filters,
    }
}

/// A price as Scope writes it: `value / 10^exponent` dollars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopeValue {
    pub value: u64,
    pub exponent: u64,
}

impl ScopeValue {
    /// In the pools' ticks (a billionth of a dollar), rounded down; `None`
    /// past their range or for an exponent no price has.
    pub fn ticks_floor(&self) -> Option<Price> {
        let exponent = u32::try_from(self.exponent).ok().filter(|e| *e <= 38)?;
        let scaled =
            u128::from(self.value).checked_mul(1_000_000_000)? / 10u128.checked_pow(exponent)?;
        Price::new(u64::try_from(scaled).ok()?).ok()
    }
}

/// The dated price a reserve's Scope chain head holds: what Kamino reads
/// when the reserve is refreshed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopePrice {
    pub entry: u16,
    pub price: ScopeValue,
    pub slot: u64,
    pub unix_timestamp: u64,
}

impl Feed for ScopePrice {
    /// The reserve priced from it.
    type Source = ReserveId;

    fn read(venue: &ReserveId, reader: &mut Reader<'_>) -> Result<Self, FeedError> {
        let (chain, entry) = scope_head(venue, reader)?;
        let prices = scope_account(chain.prices, reader)?;
        let at = scope_at::PRICES_ENTRIES + usize::from(entry) * scope_at::PRICE_LEN;
        let dated = prices.data.get(at..at + 32).ok_or(FeedError::Undecodable)?;
        Ok(ScopePrice {
            entry,
            price: ScopeValue {
                value: u64_at(dated, 0),
                exponent: u64_at(dated, 8),
            },
            slot: u64_at(dated, 16),
            unix_timestamp: u64_at(dated, 24),
        })
    }
}

/// The `FixedPrice` a reserve's Scope chain head holds in Scope's
/// mappings: where a pushed feed keeps its upstream, ahead of the price
/// Kamino reads until someone pushes it. Zero where the entry isn't pushed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopeFixedPrice {
    pub entry: u16,
    pub mappings: Address,
    pub price: ScopeValue,
}

impl Feed for ScopeFixedPrice {
    /// The reserve priced from it.
    type Source = ReserveId;

    fn read(venue: &ReserveId, reader: &mut Reader<'_>) -> Result<Self, FeedError> {
        let (chain, entry) = scope_head(venue, reader)?;
        let prices = scope_account(chain.prices, reader)?;
        let named = prices
            .data
            .get(scope_at::PRICES_MAPPINGS..scope_at::PRICES_MAPPINGS + 32)
            .ok_or(FeedError::Undecodable)?;
        let mappings = Address(named.try_into().expect("32 bytes"));
        let account = scope_account(mappings, reader)?;
        let at = scope_at::MAPPINGS_GENERIC + usize::from(entry) * scope_at::GENERIC_LEN;
        let fixed = account
            .data
            .get(at..at + 16)
            .ok_or(FeedError::Undecodable)?;
        Ok(ScopeFixedPrice {
            entry,
            mappings,
            price: ScopeValue {
                value: u64_at(fixed, 0),
                exponent: u64_at(fixed, 8),
            },
        })
    }
}

/// A reserve's Scope chain and its head entry.
fn scope_head(venue: &ReserveId, reader: &mut Reader<'_>) -> Result<(ScopeChain, u16), FeedError> {
    let chain = Reserve::read(venue, reader)?
        .scope
        .ok_or(FeedError::Missing)?;
    let entry = chain.head().ok_or(FeedError::Missing)?;
    Ok((chain, entry))
}

/// One of Scope's accounts.
fn scope_account(address: Address, reader: &mut Reader<'_>) -> Result<ChainAccount, FeedError> {
    let account = reader.account(address)?.ok_or(FeedError::Missing)?;
    if account.owner != SCOPE {
        return Err(FeedError::WrongOwner);
    }
    Ok(account)
}

fn u64_at(data: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(data[at..at + 8].try_into().expect("8 bytes"))
}

fn u128_at(data: &[u8], at: usize) -> u128 {
    u128::from_le_bytes(data[at..at + 16].try_into().expect("16 bytes"))
}

fn key(data: &[u8], at: usize) -> Address {
    Address(data[at..at + 32].try_into().expect("32 bytes"))
}

/// Kamino and Scope accounts for a [`FakeHost`](mtx_addon_kit::decide::FakeHost):
/// what a strategy's tests, and the kit's own, build a lending session
/// from. Each builder writes only the bytes the watches read.
pub mod fake {
    use super::{
        Address, ChainAccount, KLEND, SCOPE, ScopeValue, market_at, obligation_at, reserve_at,
        scope_at,
    };

    /// A reserve's terms, as a test sets them.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct ReserveSpec {
        pub market: Address,
        pub mint: Address,
        pub decimals: u8,
        /// USD per whole token, in 2^60ths.
        pub price_sf: u128,
        pub available_atoms: u64,
        pub borrowed_sf: u128,
        pub collateral_supply: u64,
        pub liquidation_threshold_pct: u8,
        pub borrow_factor_pct: u64,
        pub min_liquidation_bonus_bps: u16,
        pub protocol_liquidation_fee_pct: u8,
        /// The Scope prices account and the chain head, if it is priced by
        /// Scope.
        pub scope: Option<(Address, u16)>,
    }

    /// A reserve account.
    pub fn reserve(spec: &ReserveSpec) -> ChainAccount {
        let mut data = vec![0u8; reserve_at::END];
        put(&mut data, reserve_at::MARKET, &spec.market.0);
        put(&mut data, reserve_at::MINT, &spec.mint.0);
        put(
            &mut data,
            reserve_at::AVAILABLE,
            &spec.available_atoms.to_le_bytes(),
        );
        put(
            &mut data,
            reserve_at::BORROWED_SF,
            &spec.borrowed_sf.to_le_bytes(),
        );
        put(
            &mut data,
            reserve_at::PRICE_SF,
            &spec.price_sf.to_le_bytes(),
        );
        put(
            &mut data,
            reserve_at::DECIMALS,
            &u64::from(spec.decimals).to_le_bytes(),
        );
        put(
            &mut data,
            reserve_at::COLLATERAL_SUPPLY,
            &spec.collateral_supply.to_le_bytes(),
        );
        data[reserve_at::PROTOCOL_LIQUIDATION_FEE_PCT] = spec.protocol_liquidation_fee_pct;
        data[reserve_at::LIQUIDATION_THRESHOLD_PCT] = spec.liquidation_threshold_pct;
        put(
            &mut data,
            reserve_at::MIN_LIQUIDATION_BONUS_BPS,
            &spec.min_liquidation_bonus_bps.to_le_bytes(),
        );
        put(
            &mut data,
            reserve_at::BORROW_FACTOR_PCT,
            &spec.borrow_factor_pct.to_le_bytes(),
        );
        let mut chain = [super::NO_ENTRY; 4];
        if let Some((prices, head)) = spec.scope {
            put(&mut data, reserve_at::SCOPE_PRICES, &prices.0);
            chain[0] = head;
        }
        for (index, entry) in chain.iter().enumerate() {
            put(
                &mut data,
                reserve_at::PRICE_CHAIN + 2 * index,
                &entry.to_le_bytes(),
            );
        }
        ChainAccount { owner: KLEND, data }
    }

    /// A lending market account: its close factor, liquidation limits and
    /// elevation groups as `(id, threshold %)`.
    pub fn market(
        close_factor_pct: u8,
        min_full_usd: u64,
        max_at_once_usd: u64,
        groups: &[(u8, u8)],
    ) -> ChainAccount {
        let mut data = vec![0u8; market_at::END];
        data[market_at::CLOSE_FACTOR_PCT] = close_factor_pct;
        put(
            &mut data,
            market_at::MIN_FULL_LIQUIDATION_USD,
            &min_full_usd.to_le_bytes(),
        );
        put(
            &mut data,
            market_at::MAX_LIQUIDATABLE_USD_AT_ONCE,
            &max_at_once_usd.to_le_bytes(),
        );
        for (index, (id, threshold)) in groups.iter().enumerate() {
            let at = market_at::ELEVATION_GROUPS + market_at::ELEVATION_GROUP_LEN * index;
            data[at + market_at::GROUP_ID] = *id;
            data[at + market_at::GROUP_THRESHOLD_PCT] = *threshold;
        }
        ChainAccount { owner: KLEND, data }
    }

    /// An obligation account: its market, owner, elevation group, deposits
    /// as `(reserve, collateral)` and borrows as `(reserve, 2^60ths of
    /// atoms)`.
    pub fn obligation(
        market: Address,
        owner: Address,
        group: u8,
        deposits: &[(Address, u64)],
        borrows: &[(Address, u128)],
    ) -> ChainAccount {
        let mut data = vec![0u8; obligation_at::LEN];
        put(&mut data, obligation_at::MARKET, &market.0);
        put(&mut data, obligation_at::OWNER, &owner.0);
        data[obligation_at::ELEVATION_GROUP] = group;
        for (index, (reserve, collateral)) in deposits.iter().enumerate() {
            let at = obligation_at::DEPOSITS + index * obligation_at::DEPOSIT_LEN;
            put(&mut data, at, &reserve.0);
            put(&mut data, at + 32, &collateral.to_le_bytes());
        }
        for (index, (reserve, borrowed_sf)) in borrows.iter().enumerate() {
            let at = obligation_at::BORROWS + index * obligation_at::BORROW_LEN;
            put(&mut data, at, &reserve.0);
            put(
                &mut data,
                at + obligation_at::BORROWED_SF,
                &borrowed_sf.to_le_bytes(),
            );
        }
        ChainAccount { owner: KLEND, data }
    }

    /// A Scope prices account naming `mappings`, with `entries` dated as
    /// `(entry, price, slot)`.
    pub fn scope_prices(mappings: Address, entries: &[(u16, ScopeValue, u64)]) -> ChainAccount {
        let mut data =
            vec![0u8; scope_at::PRICES_ENTRIES + super::SCOPE_ENTRIES * scope_at::PRICE_LEN];
        put(&mut data, scope_at::PRICES_MAPPINGS, &mappings.0);
        for (entry, price, slot) in entries {
            let at = scope_at::PRICES_ENTRIES + usize::from(*entry) * scope_at::PRICE_LEN;
            put(&mut data, at, &price.value.to_le_bytes());
            put(&mut data, at + 8, &price.exponent.to_le_bytes());
            put(&mut data, at + 16, &slot.to_le_bytes());
        }
        ChainAccount { owner: SCOPE, data }
    }

    /// A Scope mappings account with `fixed` entries' `FixedPrice`s.
    pub fn scope_mappings(fixed: &[(u16, ScopeValue)]) -> ChainAccount {
        let mut data =
            vec![0u8; scope_at::MAPPINGS_GENERIC + super::SCOPE_ENTRIES * scope_at::GENERIC_LEN];
        for (entry, price) in fixed {
            let at = scope_at::MAPPINGS_GENERIC + usize::from(*entry) * scope_at::GENERIC_LEN;
            put(&mut data, at, &price.value.to_le_bytes());
            put(&mut data, at + 8, &price.exponent.to_le_bytes());
        }
        ChainAccount { owner: SCOPE, data }
    }

    /// A session of `venues` with nothing else set: what a watch resolves
    /// its venues against.
    pub fn session(
        venues: Vec<mtx_addon_kit::decide::VenueInfo>,
        authority: Option<Address>,
    ) -> mtx_addon_kit::decide::Session {
        mtx_addon_kit::decide::Session {
            steps: 1,
            slots_per_step: 1,
            start_slot: 0,
            end_slot: 1,
            reports: mtx_addon_kit::Reports::default(),
            drawdown_max: mtx_addon_kit::decide::Money::MAX,
            seed: 0,
            venues,
            mandate: mtx_addon_kit::Mandate::perp("phoenix", "SOL", 1.0, 1.0),
            authority,
            metadata: String::new(),
            vars: Vec::new(),
            applies_tx_options: false,
        }
    }

    fn put(data: &mut [u8], at: usize, bytes: &[u8]) {
        data[at..at + bytes.len()].copy_from_slice(bytes);
    }
}

#[cfg(test)]
mod tests {
    use mtx_addon_kit::decide::{FakeHost, Reader, Reading, Scale, Session, VenueInfo};

    use super::{fake::*, *};

    const MARKET: Address = Address([30; 32]);
    const SOL_RESERVE: Address = Address([31; 32]);
    const USDC_RESERVE: Address = Address([32; 32]);
    const PRICES: Address = Address([33; 32]);
    const MAPPINGS: Address = Address([34; 32]);
    const SOL_MINT: Address = Address([35; 32]);
    const SOL: VenueId = match VenueId::new(1) {
        Some(id) => id,
        None => panic!("a venue"),
    };
    const USDC: VenueId = match VenueId::new(2) {
        Some(id) => id,
        None => panic!("a venue"),
    };

    fn venue(id: VenueId, name: &str, kind: VenueKind, address: Option<Address>) -> VenueInfo {
        VenueInfo {
            id,
            name: name.into(),
            kind,
            symbol: name.split(':').nth(2).unwrap_or_default().into(),
            address,
            tradable: true,
            scale: Scale::POOL,
            cap: Size::MAX,
            start_mark: None,
            start_oracle: None,
        }
    }

    fn session() -> Session {
        fake::session(
            vec![
                venue(VenueId::OWN, "phoenix:perp:SOL", VenueKind::Perp, None),
                venue(
                    SOL,
                    "kamino:money-market:SOL",
                    VenueKind::Lending,
                    Some(SOL_RESERVE),
                ),
                venue(
                    USDC,
                    "kamino:money-market:USDC",
                    VenueKind::Lending,
                    Some(USDC_RESERVE),
                ),
            ],
            None,
        )
    }

    fn sol_spec() -> ReserveSpec {
        ReserveSpec {
            market: MARKET,
            mint: SOL_MINT,
            decimals: 9,
            // $70.25 a SOL.
            price_sf: (7025u128 << SF_BITS) / 100,
            available_atoms: 1_000_000_000_000,
            borrowed_sf: 500_000_000_000u128 << SF_BITS,
            collateral_supply: 1_200_000_000_000,
            liquidation_threshold_pct: 75,
            borrow_factor_pct: 100,
            min_liquidation_bonus_bps: 200,
            protocol_liquidation_fee_pct: 50,
            scope: Some((PRICES, 7)),
        }
    }

    fn host() -> FakeHost {
        let mut host = FakeHost {
            slot: 100,
            ..FakeHost::default()
        };
        host.accounts.insert(SOL_RESERVE, reserve(&sol_spec()));
        let usdc = ReserveSpec {
            mint: Address([36; 32]),
            decimals: 6,
            price_sf: 1u128 << SF_BITS,
            scope: None,
            ..sol_spec()
        };
        host.accounts.insert(USDC_RESERVE, reserve(&usdc));
        host.accounts
            .insert(MARKET, market(20, 2, 500_000, &[(1, 90)]));
        let scope = ScopeValue {
            value: 7_000_000_000,
            exponent: 8,
        };
        host.accounts
            .insert(PRICES, scope_prices(MAPPINGS, &[(7, scope, 95)]));
        host.accounts.insert(
            MAPPINGS,
            scope_mappings(&[(
                7,
                ScopeValue {
                    value: 6_500_000_000,
                    exponent: 8,
                },
            )]),
        );
        let mine = obligation(
            MARKET,
            Address([40; 32]),
            0,
            &[(SOL_RESERVE, 10)],
            &[(USDC_RESERVE, 5u128 << SF_BITS)],
        );
        let other = obligation(MARKET, Address([41; 32]), 1, &[(SOL_RESERVE, 20)], &[]);
        let junk = ChainAccount {
            owner: KLEND,
            data: vec![0; 3],
        };
        host.programs.push((
            obligations_query(MARKET),
            vec![
                (Address([52; 32]), other),
                (Address([51; 32]), mine),
                (Address([53; 32]), junk),
            ],
        ));
        host
    }

    fn read<F: Feed>(source: &F::Source, host: &mut FakeHost) -> Reading<F> {
        let session = session();
        let mut reader = Reader::new(host, &session, 100);
        reader.reading::<F>(source)
    }

    #[test]
    fn a_reserve_is_read_from_its_venue_in_exact_units() {
        let mut host = host();
        let reserve = read::<Reserve>(&ReserveId::unchecked(SOL), &mut host)
            .value
            .unwrap();
        assert_eq!(
            (reserve.address, reserve.market, reserve.mint),
            (SOL_RESERVE, MARKET, SOL_MINT)
        );
        assert_eq!(
            reserve.lots(1_500_000_000).unwrap().get(),
            1_500_000_000,
            "a lamport is a lot"
        );
        assert_eq!(
            reserve.price_ticks_floor().unwrap().get(),
            70_250_000_000,
            "$70.25 in billionths"
        );
        assert_eq!(reserve.liquidation_threshold, Bps::of(7_500));
        assert_eq!(reserve.min_liquidation_bonus, Bps::of(200));
        assert_eq!(reserve.protocol_liquidation_fee, Some(Bps::of(5_000)));
        assert_eq!(reserve.scope.unwrap().head(), Some(7));
        // 1,500 SOL of liquidity against 1,200 collateral tokens: 1.25 each, rounded down.
        assert_eq!(reserve.collateral_to_atoms_floor(3), 3);
        assert_eq!(reserve.collateral_to_atoms_floor(1_000), 1_250);
        let usdc = read::<Reserve>(&ReserveId::unchecked(USDC), &mut host)
            .value
            .unwrap();
        assert_eq!(
            usdc.lots(1_000_000).unwrap().get(),
            1_000_000_000,
            "a dollar is a billion lots"
        );
        assert_eq!(usdc.scope, None);
    }

    #[test]
    fn a_reserve_refuses_what_isnt_one() {
        let mut host = host();
        assert_eq!(
            read::<Reserve>(&ReserveId::unchecked(VenueId::OWN), &mut host).value,
            Err(FeedError::WrongOwner),
            "a perp isn't a reserve"
        );
        assert_eq!(
            read::<Reserve>(&ReserveId::unchecked(VenueId::new(9).unwrap()), &mut host).value,
            Err(FeedError::Missing)
        );
        host.accounts.insert(
            SOL_RESERVE,
            ChainAccount {
                owner: SCOPE,
                data: vec![0; reserve_at::END],
            },
        );
        assert_eq!(
            read::<Reserve>(&ReserveId::unchecked(SOL), &mut host).value,
            Err(FeedError::WrongOwner)
        );
        host.accounts.insert(
            SOL_RESERVE,
            ChainAccount {
                owner: KLEND,
                data: vec![0; 10],
            },
        );
        assert_eq!(
            read::<Reserve>(&ReserveId::unchecked(SOL), &mut host).value,
            Err(FeedError::Undecodable)
        );
        let twelve = ReserveSpec {
            decimals: 12,
            ..sol_spec()
        };
        host.accounts.insert(SOL_RESERVE, reserve(&twelve));
        assert_eq!(
            read::<Reserve>(&ReserveId::unchecked(SOL), &mut host).value,
            Err(FeedError::Undecodable),
            "past billionths"
        );
    }

    #[test]
    fn a_market_is_its_reserves_and_reads_its_rules() {
        let mut host = host();
        let market = read::<LendingMarket>(&MarketSource::Of(ReserveId::unchecked(SOL)), &mut host)
            .value
            .unwrap();
        assert_eq!(market.address, MARKET);
        assert_eq!(market.close_factor, Bps::of(2_000));
        assert_eq!(
            (
                market.min_full_liquidation_usd,
                market.max_liquidatable_usd_at_once
            ),
            (2, 500_000)
        );
        assert_eq!(market.group_threshold(1), Some(Bps::of(9_000)));
        assert_eq!(market.group_threshold(0), None);
        assert_eq!(market.group_threshold(2), None);
        let calls = host.calls;
        let again = read::<LendingMarket>(&MarketSource::At(MARKET), &mut host)
            .value
            .unwrap();
        assert_eq!(again, market);
        assert_eq!(
            host.calls,
            calls + 1,
            "named by address, the market is one read"
        );
    }

    #[test]
    fn obligations_are_scanned_decoded_and_ordered() {
        let mut host = host();
        let found =
            read::<Obligations<8>>(&MarketSource::Of(ReserveId::unchecked(USDC)), &mut host)
                .value
                .unwrap();
        let addresses: Vec<Address> = found.found.iter().map(|o| o.address).collect();
        assert_eq!(
            addresses,
            vec![Address([51; 32]), Address([52; 32])],
            "address order"
        );
        assert_eq!(found.undecodable, 1);
        let mine = found.found.iter().next().unwrap();
        assert_eq!(mine.owner, Address([40; 32]));
        assert_eq!(
            mine.deposits[0],
            Some(Deposit {
                reserve: SOL_RESERVE,
                collateral: 10
            })
        );
        assert_eq!(mine.deposits[1], None);
        assert_eq!(
            mine.borrows[0],
            Some(Borrow {
                reserve: USDC_RESERVE,
                borrowed_sf: 5u128 << SF_BITS
            })
        );
        assert_eq!(found.found.get(1).unwrap().elevation_group, 1);
        let one = read::<Obligations<1>>(&MarketSource::At(MARKET), &mut host)
            .value
            .unwrap();
        assert_eq!(
            (one.found.len(), one.found.dropped()),
            (1, 1),
            "what doesn't fit is counted"
        );
    }

    #[test]
    fn scope_prices_follow_the_reserve_to_its_entry() {
        let mut host = host();
        let dated = read::<ScopePrice>(&ReserveId::unchecked(SOL), &mut host);
        let price = dated.value.unwrap();
        assert_eq!((price.entry, price.slot), (7, 95));
        assert_eq!(price.price.ticks_floor().unwrap().get(), 70_000_000_000);
        let fixed = read::<ScopeFixedPrice>(&ReserveId::unchecked(SOL), &mut host)
            .value
            .unwrap();
        assert_eq!((fixed.entry, fixed.mappings), (7, MAPPINGS));
        assert_eq!(
            fixed.price.ticks_floor().unwrap().get(),
            65_000_000_000,
            "the upstream, ahead of Scope"
        );
        assert_eq!(
            read::<ScopeFixedPrice>(&ReserveId::unchecked(USDC), &mut host).value,
            Err(FeedError::Missing),
            "not priced by Scope"
        );
        host.accounts.insert(
            MAPPINGS,
            ChainAccount {
                owner: KLEND,
                data: vec![0; 8],
            },
        );
        assert_eq!(
            read::<ScopeFixedPrice>(&ReserveId::unchecked(SOL), &mut host).value,
            Err(FeedError::WrongOwner)
        );
    }

    #[test]
    fn a_step_reads_each_account_once() {
        let mut host = host();
        let session = session();
        let mut reader = Reader::new(&mut host, &session, 100);
        let _ = reader.reading::<Reserve>(&ReserveId::unchecked(SOL));
        let _ = reader.reading::<ScopePrice>(&ReserveId::unchecked(SOL));
        let _ = reader.reading::<ScopeFixedPrice>(&ReserveId::unchecked(SOL));
        let _ = reader.reading::<LendingMarket>(&MarketSource::Of(ReserveId::unchecked(SOL)));
        drop(reader);
        // The reserve, the prices, the mappings and the market: four reads.
        assert_eq!(host.calls, 4);
    }

    #[test]
    fn scope_values_convert_down_and_refuse_what_cant() {
        let value = |value, exponent| ScopeValue { value, exponent };
        assert_eq!(
            value(123_456_789_123, 11).ticks_floor().unwrap().get(),
            1_234_567_891
        );
        assert_eq!(value(1, 99).ticks_floor(), None);
        assert_eq!(
            value(u64::MAX, 0).ticks_floor(),
            None,
            "past the ticks' range"
        );
    }
}
