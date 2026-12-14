//! PumpSwap accounts: the pool, the program's global config, and the fee
//! schedule the Pump Fees program keeps for it.
//!
//! Layouts follow `idl/pump_amm.json` at
//! `pump-fun/pump-public-docs@e244b35ba70864c029411e81ed1bbd4dee4d2926`,
//! with the offsets checked against mainnet accounts (the global config
//! `ADyA8hdefvWN2dbGGWFotbzWxrAvLW83WG6QCVXvJKqw` and the pool
//! `GseMAnNDvntR5uFePZ51yZBXzNSn7GdFPkfHwfr6d77J`, 2026-12-10). Fields the
//! program appended after a pool was written read as zero when the account
//! is shorter, as the program itself treats them.

use mtx_addon_kit::solana::DecodeError;
use solana_pubkey::Pubkey;

/// Anchor's account discriminators, `sha256("account:<Name>")[..8]`, from
/// the IDL.
pub const POOL_DISCRIMINATOR: [u8; 8] = [241, 154, 109, 4, 17, 177, 109, 188];
pub const GLOBAL_CONFIG_DISCRIMINATOR: [u8; 8] = [149, 8, 156, 202, 160, 252, 176, 217];
pub const FEE_CONFIG_DISCRIMINATOR: [u8; 8] = [143, 52, 146, 187, 219, 123, 76, 155];

/// A pool's bytes up to and including `virtual_quote_reserves`, the last
/// field a quote cannot do without. Older pools stop here or later.
const POOL_BYTES_MIN: usize = 261;
/// The global config's bytes up to `creator_fee_configurable`, which
/// decides whether a pool's own creator rate applies.
const GLOBAL_CONFIG_BYTES_MIN: usize = 941;
/// Fee tiers one schedule may hold. The deployed schedules hold a handful
/// (mainnet, 2026-12-10); a larger count means a layout this decoder
/// doesn't know, so it refuses rather than walk an unbounded vector.
pub const FEE_TIERS_MAX: usize = 64;
/// Buyback fee recipients the global config lists (`[Pubkey; 8]`).
pub const BUYBACK_FEE_RECIPIENTS: usize = 8;

/// A PumpSwap pool: two vaults priced as a constant product, with the
/// quote side's reserve corrected by `virtual_quote_reserves`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pool {
    pub index: u16,
    /// Who created the pool. A pool Pump's migration created has the
    /// base mint's `pool-authority` PDA here, and pays the tiered fees.
    pub creator: Pubkey,
    pub base_mint: Pubkey,
    pub quote_mint: Pubkey,
    pub pool_base_token_account: Pubkey,
    pub pool_quote_token_account: Pubkey,
    /// Who receives the coin-creator fee; the default key for none.
    pub coin_creator: Pubkey,
    pub is_mayhem_mode: bool,
    pub is_cashback_coin: bool,
    /// Signed: boost reserves minus the fees waiting in the quote vault.
    pub virtual_quote_reserves: i128,
    /// The pool's own creator rate; 0 for the fee schedule's.
    pub creator_fee_bps: u64,
    /// Protocol and creator fees waiting in the quote vault to be swept.
    pub protocol_fees: u64,
    pub creator_fees: u64,
}

impl Pool {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let what = "PumpSwap pool";
        if data.len() < POOL_BYTES_MIN || data[..8] != POOL_DISCRIMINATOR {
            return Err(DecodeError::new(what, format!("{} bytes", data.len())));
        }
        let reader = Reader { data, what };
        Ok(Self {
            index: u16::from_le_bytes(reader.array(9)?),
            creator: reader.pubkey(11)?,
            base_mint: reader.pubkey(43)?,
            quote_mint: reader.pubkey(75)?,
            pool_base_token_account: reader.pubkey(139)?,
            pool_quote_token_account: reader.pubkey(171)?,
            coin_creator: reader.pubkey(211)?,
            is_mayhem_mode: reader.flag(243)?,
            is_cashback_coin: reader.flag(244)?,
            virtual_quote_reserves: i128::from_le_bytes(reader.array(245)?),
            creator_fee_bps: reader.u64_or_zero(261),
            protocol_fees: reader.u64_or_zero(271),
            creator_fees: reader.u64_or_zero(279),
        })
    }
}

/// What a swap reads of the program's global config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobalConfig {
    /// Bit 3 turns buys off, bit 4 sells (`DisableFlag`).
    pub disable_flags: u8,
    /// Where a v2 trade pays the buyback slice of the protocol fee.
    pub buyback_fee_recipients: [Pubkey; BUYBACK_FEE_RECIPIENTS],
    /// Whether a pool's own `creator_fee_bps` replaces the schedule's.
    pub creator_fee_configurable: bool,
}

impl GlobalConfig {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let what = "PumpSwap global config";
        if data.len() < GLOBAL_CONFIG_BYTES_MIN || data[..8] != GLOBAL_CONFIG_DISCRIMINATOR {
            return Err(DecodeError::new(what, format!("{} bytes", data.len())));
        }
        let reader = Reader { data, what };
        let mut buyback_fee_recipients = [Pubkey::default(); BUYBACK_FEE_RECIPIENTS];
        for (i, recipient) in buyback_fee_recipients.iter_mut().enumerate() {
            *recipient = reader.pubkey(643 + 32 * i)?;
        }
        Ok(Self {
            disable_flags: data[56],
            buyback_fee_recipients,
            creator_fee_configurable: reader.flag(940)?,
        })
    }

    pub fn buys_disabled(&self) -> bool {
        self.disable_flags & (1 << 3) != 0
    }

    pub fn sells_disabled(&self) -> bool {
        self.disable_flags & (1 << 4) != 0
    }
}

/// Basis points of one fee schedule entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Fees {
    pub lp_fee_bps: u64,
    pub protocol_fee_bps: u64,
    pub creator_fee_bps: u64,
}

impl Fees {
    fn is_unset(&self) -> bool {
        self.lp_fee_bps == 0 && self.protocol_fee_bps == 0 && self.creator_fee_bps == 0
    }
}

/// A fee schedule step: from this market cap up, these fees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeeTier {
    pub market_cap_lamports_threshold: u128,
    pub fees: Fees,
}

/// The Pump Fees program's schedule for PumpSwap (`FeeConfig`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeeConfig {
    pub flat_fees: Fees,
    pub fee_tiers: Vec<FeeTier>,
    pub stable_fee_tiers: Vec<FeeTier>,
    pub exotic_flat_fees: Fees,
}

impl FeeConfig {
    /// Borsh: discriminator, bump, admin, flat fees, two tier vectors, the
    /// exotic flat fees.
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let what = "Pump Fees config";
        if data.len() < 8 || data[..8] != FEE_CONFIG_DISCRIMINATOR {
            return Err(DecodeError::new(what, "discriminator"));
        }
        let mut cursor = Cursor {
            data,
            at: 8 + 1 + 32,
            what,
        };
        let flat_fees = cursor.fees()?;
        let fee_tiers = cursor.tiers()?;
        let stable_fee_tiers = cursor.tiers()?;
        let exotic_flat_fees = cursor.fees()?;
        Ok(Self {
            flat_fees,
            fee_tiers,
            stable_fee_tiers,
            exotic_flat_fees,
        })
    }

    /// The schedule a trade pays: a pool Pump's migration created pays the
    /// SOL tiers when quoted in SOL, the stable tiers in USDC, and the
    /// exotic flat fees otherwise (the flat fees while those are unset);
    /// any other pool pays the flat fees (`pump-fees-math`, as
    /// `pump-rust-client` 0.4.1 `fees_for_quote_mint` mirrors it).
    pub fn fees_for(
        &self,
        is_pump_pool: bool,
        market_cap: u128,
        quote_mint: &Pubkey,
    ) -> Option<Fees> {
        if !is_pump_pool {
            return Some(self.flat_fees);
        }
        if *quote_mint == super::WRAPPED_SOL_MINT || *quote_mint == Pubkey::default() {
            return tier(&self.fee_tiers, market_cap);
        }
        if *quote_mint == super::USDC_MINT {
            return tier(&self.stable_fee_tiers, market_cap);
        }
        Some(if self.exotic_flat_fees.is_unset() {
            self.flat_fees
        } else {
            self.exotic_flat_fees
        })
    }
}

/// The highest tier whose threshold the market cap reaches, else the
/// first; none for an empty table, which the program refuses
/// (`FeeTiersEmpty`).
fn tier(tiers: &[FeeTier], market_cap: u128) -> Option<Fees> {
    let first = tiers.first()?;
    Some(
        tiers
            .iter()
            .rev()
            .find(|tier| market_cap >= tier.market_cap_lamports_threshold)
            .unwrap_or(first)
            .fees,
    )
}

struct Reader<'a> {
    data: &'a [u8],
    what: &'static str,
}

impl Reader<'_> {
    fn array<const N: usize>(&self, at: usize) -> Result<[u8; N], DecodeError> {
        self.data
            .get(at..at + N)
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or_else(|| DecodeError::new(self.what, format!("short at {at}")))
    }

    fn pubkey(&self, at: usize) -> Result<Pubkey, DecodeError> {
        self.array::<32>(at).map(Pubkey::new_from_array)
    }

    fn flag(&self, at: usize) -> Result<bool, DecodeError> {
        match self.array::<1>(at)?[0] {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(DecodeError::new(self.what, format!("flag {other} at {at}"))),
        }
    }

    /// An appended `u64`: zero on an account written before it existed.
    fn u64_or_zero(&self, at: usize) -> u64 {
        self.array::<8>(at).map(u64::from_le_bytes).unwrap_or(0)
    }
}

struct Cursor<'a> {
    data: &'a [u8],
    at: usize,
    what: &'static str,
}

impl Cursor<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        let bytes = self
            .data
            .get(self.at..self.at + N)
            .and_then(|b| b.try_into().ok())
            .ok_or_else(|| DecodeError::new(self.what, format!("short at {}", self.at)))?;
        self.at += N;
        Ok(bytes)
    }

    fn u64(&mut self) -> Result<u64, DecodeError> {
        self.take::<8>().map(u64::from_le_bytes)
    }

    fn fees(&mut self) -> Result<Fees, DecodeError> {
        Ok(Fees {
            lp_fee_bps: self.u64()?,
            protocol_fee_bps: self.u64()?,
            creator_fee_bps: self.u64()?,
        })
    }

    fn tiers(&mut self) -> Result<Vec<FeeTier>, DecodeError> {
        let count = u32::from_le_bytes(self.take::<4>()?) as usize;
        if count > FEE_TIERS_MAX {
            return Err(DecodeError::new(self.what, format!("{count} tiers")));
        }
        let mut tiers = Vec::with_capacity(count);
        for _ in 0..count {
            let market_cap_lamports_threshold = u128::from_le_bytes(self.take::<16>()?);
            tiers.push(FeeTier {
                market_cap_lamports_threshold,
                fees: self.fees()?,
            });
        }
        Ok(tiers)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fees(lp: u64, protocol: u64, creator: u64) -> Fees {
        Fees {
            lp_fee_bps: lp,
            protocol_fee_bps: protocol,
            creator_fee_bps: creator,
        }
    }

    fn config(exotic: Fees) -> FeeConfig {
        let step = |threshold, f| FeeTier {
            market_cap_lamports_threshold: threshold,
            fees: f,
        };
        FeeConfig {
            flat_fees: fees(25, 5, 0),
            fee_tiers: vec![step(0, fees(1, 90, 30)), step(1_000, fees(2, 80, 20))],
            stable_fee_tiers: vec![step(0, fees(3, 70, 10)), step(1_000, fees(4, 60, 5))],
            exotic_flat_fees: exotic,
        }
    }

    #[test]
    fn a_schedule_is_chosen_by_origin_quote_and_market_cap() {
        let cfg = config(fees(5, 300, 25));
        let other = Pubkey::new_unique();
        assert_eq!(cfg.fees_for(false, 1_000, &other), Some(fees(25, 5, 0)));
        assert_eq!(
            cfg.fees_for(true, 999, &super::super::WRAPPED_SOL_MINT),
            Some(fees(1, 90, 30))
        );
        assert_eq!(
            cfg.fees_for(true, 1_000, &super::super::WRAPPED_SOL_MINT),
            Some(fees(2, 80, 20)),
            "a threshold reached is that tier's"
        );
        assert_eq!(
            cfg.fees_for(true, 1_000, &super::super::USDC_MINT),
            Some(fees(4, 60, 5))
        );
        assert_eq!(cfg.fees_for(true, 0, &other), Some(fees(5, 300, 25)));
        let unset = config(Fees::default());
        assert_eq!(
            unset.fees_for(true, 0, &other),
            Some(fees(25, 5, 0)),
            "unset exotic fees fall back to the flat fees"
        );
        let mut empty = config(Fees::default());
        empty.fee_tiers.clear();
        assert_eq!(
            empty.fees_for(true, 0, &super::super::WRAPPED_SOL_MINT),
            None
        );
    }

    #[test]
    fn short_or_foreign_accounts_are_refused() {
        assert!(Pool::decode(&[0; POOL_BYTES_MIN]).is_err());
        let mut short = POOL_DISCRIMINATOR.to_vec();
        short.resize(POOL_BYTES_MIN - 1, 0);
        assert!(Pool::decode(&short).is_err());
        let mut pool = POOL_DISCRIMINATOR.to_vec();
        pool.resize(POOL_BYTES_MIN, 0);
        let decoded = Pool::decode(&pool).expect("the shortest pool a quote can use");
        assert_eq!(
            (
                decoded.creator_fee_bps,
                decoded.protocol_fees,
                decoded.creator_fees
            ),
            (0, 0, 0),
            "appended fields read as zero"
        );
        pool[243] = 2;
        assert!(Pool::decode(&pool).is_err(), "a flag is 0 or 1");
        let mut tiers = FEE_CONFIG_DISCRIMINATOR.to_vec();
        tiers.resize(8 + 1 + 32 + 24, 0);
        tiers.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(FeeConfig::decode(&tiers).is_err(), "tier count is bounded");
    }
}
