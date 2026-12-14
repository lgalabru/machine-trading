//! Meteora DLMM accounts: the pair (`LbPair`), its bin arrays and its bin
//! array bitmap extension.
//!
//! Layouts follow the program's published IDL (`idls/dlmm.json`, program
//! version 0.12.0, at `MeteoraAg/dlmm-sdk@1532e540db41ac405dbf4c5bb2ddfceaa1f98ff1`):
//! all three are zero-copy accounts, laid out field by field with the IDL's
//! explicit padding. Sizes and offsets were checked against mainnet
//! accounts on 2026-12-10 (a pair is 904 bytes, a bin array 10,136).

use mtx_addon_kit::solana::DecodeError;
use solana_pubkey::Pubkey;

pub const LB_PAIR_DISCRIMINATOR: [u8; 8] = [33, 11, 49, 98, 181, 101, 177, 13];
pub const BIN_ARRAY_DISCRIMINATOR: [u8; 8] = [92, 142, 92, 220, 5, 148, 70, 181];
pub const BITMAP_EXTENSION_DISCRIMINATOR: [u8; 8] = [80, 111, 124, 113, 55, 237, 18, 5];

/// A pair account's size: discriminator and the IDL's `LbPair`.
pub const LB_PAIR_BYTES: usize = 904;
/// Bins one bin array holds (`MAX_BIN_PER_ARRAY`).
pub const BINS_PER_ARRAY: usize = 70;
/// One bin's size in the IDL's `Bin`.
const BIN_BYTES: usize = 144;
/// Where a bin array's bins start: discriminator, index, version, padding
/// and the pair.
const BINS_OFFSET: usize = 56;
pub const BIN_ARRAY_BYTES: usize = BINS_OFFSET + BINS_PER_ARRAY * BIN_BYTES;
/// Bitmap words a pair holds itself: bin arrays -512 to 511.
pub const BITMAP_WORDS: usize = 16;
/// The extension's bitmaps each side: 12 words of 512 bits.
pub const EXTENSION_BITMAPS: usize = 12;
const EXTENSION_BYTES: usize = 8 + 32 + 2 * EXTENSION_BITMAPS * 64;

/// The pair's fee and range parameters (`StaticParameters`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StaticParameters {
    pub base_factor: u16,
    pub filter_period: u16,
    pub decay_period: u16,
    pub reduction_factor: u16,
    pub variable_fee_control: u32,
    pub max_volatility_accumulator: u32,
    pub min_bin_id: i32,
    pub max_bin_id: i32,
    pub protocol_share: u16,
    pub base_fee_power_factor: u8,
    pub function_type: u8,
    pub collect_fee_mode: u8,
}

/// The pair's volatility state (`VariableParameters`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VariableParameters {
    pub volatility_accumulator: u32,
    pub volatility_reference: u32,
    pub index_reference: i32,
    pub last_update_timestamp: i64,
}

/// What a swap reads of a pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LbPair {
    pub parameters: StaticParameters,
    pub v_parameters: VariableParameters,
    pub active_id: i32,
    pub bin_step: u16,
    pub status: u8,
    pub activation_type: u8,
    pub token_x_mint: Pubkey,
    pub token_y_mint: Pubkey,
    pub reserve_x: Pubkey,
    pub reserve_y: Pubkey,
    pub oracle: Pubkey,
    pub bin_array_bitmap: [u64; BITMAP_WORDS],
    pub activation_point: u64,
    pub token_mint_x_program_flag: u8,
    pub token_mint_y_program_flag: u8,
}

impl LbPair {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let what = "Meteora DLMM pair";
        if data.len() != LB_PAIR_BYTES || data[..8] != LB_PAIR_DISCRIMINATOR {
            return Err(DecodeError::new(what, format!("{} bytes", data.len())));
        }
        let r = Bytes(data);
        let mut bin_array_bitmap = [0u64; BITMAP_WORDS];
        for (i, word) in bin_array_bitmap.iter_mut().enumerate() {
            *word = r.u64(584 + 8 * i);
        }
        Ok(Self {
            parameters: StaticParameters {
                base_factor: r.u16(8),
                filter_period: r.u16(10),
                decay_period: r.u16(12),
                reduction_factor: r.u16(14),
                variable_fee_control: r.u32(16),
                max_volatility_accumulator: r.u32(20),
                min_bin_id: r.i32(24),
                max_bin_id: r.i32(28),
                protocol_share: r.u16(32),
                base_fee_power_factor: data[34],
                function_type: data[35],
                collect_fee_mode: data[36],
            },
            v_parameters: VariableParameters {
                volatility_accumulator: r.u32(40),
                volatility_reference: r.u32(44),
                index_reference: r.i32(48),
                last_update_timestamp: r.i64(56),
            },
            active_id: r.i32(76),
            bin_step: r.u16(80),
            status: data[82],
            activation_type: data[86],
            token_x_mint: r.pubkey(88),
            token_y_mint: r.pubkey(120),
            reserve_x: r.pubkey(152),
            reserve_y: r.pubkey(184),
            oracle: r.pubkey(552),
            bin_array_bitmap,
            activation_point: r.u64(816),
            token_mint_x_program_flag: data[880],
            token_mint_y_program_flag: data[881],
        })
    }
}

/// One bin: its market-making liquidity, its price, and the limit-order
/// amounts the program's 0.12 added.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Bin {
    pub amount_x: u64,
    pub amount_y: u64,
    /// Q64.64 price of one atom of X in atoms of Y.
    pub price: u128,
    pub open_order_amount: u64,
    pub total_processing_order_amount: u64,
    pub processed_order_remaining_amount: u64,
}

impl Bin {
    /// Whether limit orders rest in or are being filled through this bin.
    pub fn has_limit_orders(&self) -> bool {
        self.open_order_amount != 0
            || self.total_processing_order_amount != 0
            || self.processed_order_remaining_amount != 0
    }
}

/// Seventy consecutive bins: `index * 70` to `index * 70 + 69`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinArray {
    pub index: i64,
    pub lb_pair: Pubkey,
    pub bins: Vec<Bin>,
}

impl BinArray {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let what = "Meteora DLMM bin array";
        if data.len() != BIN_ARRAY_BYTES || data[..8] != BIN_ARRAY_DISCRIMINATOR {
            return Err(DecodeError::new(what, format!("{} bytes", data.len())));
        }
        let r = Bytes(data);
        let bins = (0..BINS_PER_ARRAY)
            .map(|i| {
                let at = BINS_OFFSET + BIN_BYTES * i;
                Bin {
                    amount_x: r.u64(at),
                    amount_y: r.u64(at + 8),
                    price: r.u128(at + 16),
                    open_order_amount: r.u64(at + 112),
                    total_processing_order_amount: r.u64(at + 120),
                    processed_order_remaining_amount: r.u64(at + 128),
                }
            })
            .collect();
        Ok(Self {
            index: r.i64(8),
            lb_pair: r.pubkey(24),
            bins,
        })
    }

    /// An array the chain holds no account for: every bin empty.
    pub fn empty(lb_pair: Pubkey, index: i64) -> Self {
        Self {
            index,
            lb_pair,
            bins: vec![Bin::default(); BINS_PER_ARRAY],
        }
    }
}

/// The bin array index a bin falls in: `floor(bin_id / 70)`.
pub fn bin_array_index(bin_id: i32) -> i64 {
    i64::from(bin_id).div_euclid(BINS_PER_ARRAY as i64)
}

/// The bitmaps for bin arrays past the pair's own -512 to 511.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BitmapExtension {
    pub positive: [[u64; 8]; EXTENSION_BITMAPS],
    pub negative: [[u64; 8]; EXTENSION_BITMAPS],
}

impl BitmapExtension {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let what = "Meteora DLMM bitmap extension";
        if data.len() != EXTENSION_BYTES || data[..8] != BITMAP_EXTENSION_DISCRIMINATOR {
            return Err(DecodeError::new(what, format!("{} bytes", data.len())));
        }
        let r = Bytes(data);
        let side = |start: usize| {
            let mut words = [[0u64; 8]; EXTENSION_BITMAPS];
            for (i, bitmap) in words.iter_mut().enumerate() {
                for (j, word) in bitmap.iter_mut().enumerate() {
                    *word = r.u64(start + 64 * i + 8 * j);
                }
            }
            words
        };
        Ok(Self {
            positive: side(40),
            negative: side(40 + EXTENSION_BITMAPS * 64),
        })
    }
}

struct Bytes<'a>(&'a [u8]);

impl Bytes<'_> {
    fn array<const N: usize>(&self, at: usize) -> [u8; N] {
        self.0[at..at + N]
            .try_into()
            .expect("sized by the caller's length check")
    }
    fn u16(&self, at: usize) -> u16 {
        u16::from_le_bytes(self.array(at))
    }
    fn u32(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.array(at))
    }
    fn i32(&self, at: usize) -> i32 {
        i32::from_le_bytes(self.array(at))
    }
    fn u64(&self, at: usize) -> u64 {
        u64::from_le_bytes(self.array(at))
    }
    fn i64(&self, at: usize) -> i64 {
        i64::from_le_bytes(self.array(at))
    }
    fn u128(&self, at: usize) -> u128 {
        u128::from_le_bytes(self.array(at))
    }
    fn pubkey(&self, at: usize) -> Pubkey {
        Pubkey::new_from_array(self.array(at))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bin_arrays_are_floored_seventies() {
        assert_eq!(bin_array_index(0), 0);
        assert_eq!(bin_array_index(69), 0);
        assert_eq!(bin_array_index(70), 1);
        assert_eq!(bin_array_index(-1), -1);
        assert_eq!(bin_array_index(-70), -1);
        assert_eq!(bin_array_index(-71), -2);
    }

    #[test]
    fn wrong_sizes_and_discriminators_are_refused() {
        assert!(LbPair::decode(&[0; LB_PAIR_BYTES]).is_err());
        assert!(BinArray::decode(&[0; BIN_ARRAY_BYTES]).is_err());
        let mut short = BIN_ARRAY_DISCRIMINATOR.to_vec();
        short.resize(BIN_ARRAY_BYTES - 1, 0);
        assert!(BinArray::decode(&short).is_err());
        assert!(BitmapExtension::decode(&[0; 10]).is_err());
    }
}
