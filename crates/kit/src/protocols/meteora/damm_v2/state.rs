use solana_pubkey::Pubkey;

use super::{Error, POOL_BYTES, PROGRAM_ID, fee::Fees};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activation {
    Slot,
    Timestamp,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollectFee {
    Output,
    TokenB,
    Compounding,
}

/// Decoded fields are private so unsupported wire layouts cannot bypass validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pool {
    pub(crate) fees: Fees,
    pub(crate) mints: [Pubkey; 2],
    pub(crate) vaults: [Pubkey; 2],
    pub(crate) liquidity: u128,
    pub(crate) sqrt_min: u128,
    pub(crate) sqrt_max: u128,
    pub(crate) sqrt_price: u128,
    pub(crate) activation_point: u64,
    pub(crate) activation: Activation,
    pub(crate) enabled: bool,
    pub(crate) token_flags: [u8; 2],
    pub(crate) collect_fee: CollectFee,
    pub(crate) fee_version: u8,
    pub(crate) reserves: [u64; 2],
}
impl Pool {
    pub fn decode(owner: &Pubkey, data: &[u8]) -> Result<Self, Error> {
        if owner != &PROGRAM_ID
            || data.len() != POOL_BYTES
            || data[..8] != [241, 154, 109, 4, 17, 177, 109, 188]
        {
            return Err(Error::Account);
        }
        let b = &data[8..];
        let key =
            |at| Pubkey::new_from_array(b[at..at + 32].try_into().expect("bounded pool field"));
        let activation = match b[472] {
            0 => Activation::Slot,
            1 => Activation::Timestamp,
            _ => return Err(Error::Unsupported),
        };
        let collect_fee = match b[476] {
            0 => CollectFee::Output,
            1 => CollectFee::TokenB,
            2 => CollectFee::Compounding,
            _ => return Err(Error::Unsupported),
        };
        if b[473] > 1 || b[474] > 1 || b[475] > 1 || b[477] > 1 || b[478] > 1 || b[688] != 1 {
            return Err(Error::Unsupported);
        }
        let pool = Self {
            fees: Fees::decode(&b[..160])?,
            mints: [key(160), key(192)],
            vaults: [key(224), key(256)],
            liquidity: u128_at(b, 352),
            sqrt_min: u128_at(b, 416),
            sqrt_max: u128_at(b, 432),
            sqrt_price: u128_at(b, 448),
            activation_point: u64_at(b, 464),
            activation,
            enabled: b[473] == 0,
            token_flags: [b[474], b[475]],
            collect_fee,
            fee_version: b[478],
            reserves: [u64_at(b, 672), u64_at(b, 680)],
        };
        if pool.mints[0] == pool.mints[1] || pool.vaults[0] == pool.vaults[1] {
            return Err(Error::Account);
        }
        if pool.liquidity == 0 || pool.sqrt_price == 0 {
            return Err(Error::Liquidity);
        }
        if collect_fee != CollectFee::Compounding
            && (pool.sqrt_min == 0
                || pool.sqrt_min >= pool.sqrt_max
                || pool.sqrt_price < pool.sqrt_min
                || pool.sqrt_price > pool.sqrt_max)
        {
            return Err(Error::Liquidity);
        }
        assert_ne!(pool.mints[0], pool.mints[1]);
        assert!(pool.liquidity > 0);
        Ok(pool)
    }
    pub fn sqrt_price(&self) -> u128 {
        self.sqrt_price
    }
    pub fn liquidity(&self) -> u128 {
        self.liquidity
    }
    pub fn fee_numerator(&self, observation: super::Observation) -> Result<u64, Error> {
        let point = self.current_point(observation.slot, observation.timestamp_s)?;
        self.fees.numerator(self, point)
    }
    pub fn mints(&self) -> [Pubkey; 2] {
        self.mints
    }
    pub fn vaults(&self) -> [Pubkey; 2] {
        self.vaults
    }
    pub fn collect_fee(&self) -> CollectFee {
        self.collect_fee
    }
    pub(crate) fn current_point(&self, slot: u64, timestamp_s: u64) -> Result<u64, Error> {
        let point = match self.activation {
            Activation::Slot => slot,
            Activation::Timestamp => timestamp_s,
        };
        if !self.enabled || point < self.activation_point {
            return Err(Error::Inactive);
        }
        Ok(point)
    }
}
pub(super) fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().expect("bounded field"))
}
pub(super) fn u128_at(b: &[u8], at: usize) -> u128 {
    u128::from_le_bytes(b[at..at + 16].try_into().expect("bounded field"))
}
pub(super) fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(b[at..at + 2].try_into().expect("bounded field"))
}
pub(super) fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().expect("bounded field"))
}
