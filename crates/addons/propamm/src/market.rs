use solana_pubkey::Pubkey;

use super::{BISONFI_PROGRAM, Error, HUMIDIFI_PROGRAM};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Venue {
    BisonFi,
    HumidiFi,
}

/// Protocol-specific publication metadata, not a price or executable depth.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Publication {
    BisonFi {
        timestamp_ns: u64,
        rebuilt_slot: u64,
        is_halted: bool,
    },
    HumidiFi,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Market {
    pub venue: Venue,
    pub version: u64,
    /// Base, then quote. Addresses come from the market, never a local catalog.
    pub mints: [Pubkey; 2],
    pub vaults: [Pubkey; 2],
    pub publication_slot: u64,
    pub age_slots_max: u64,
    pub publication: Publication,
}

impl Market {
    pub fn decode(owner: &Pubkey, data: &[u8]) -> Result<Self, Error> {
        let market = if *owner == BISONFI_PROGRAM {
            bisonfi(data)?
        } else if *owner == HUMIDIFI_PROGRAM {
            humidifi(data)?
        } else {
            return Err(Error::Market);
        };
        let identities = [
            market.mints[0],
            market.mints[1],
            market.vaults[0],
            market.vaults[1],
        ];
        for (index, key) in identities.iter().enumerate() {
            if *key == Pubkey::default() || identities[..index].contains(key) {
                return Err(Error::Identity);
            }
        }
        assert_ne!(market.mints[0], market.mints[1]);
        assert_ne!(market.vaults[0], market.vaults[1]);
        Ok(market)
    }
}

fn bisonfi(data: &[u8]) -> Result<Market, Error> {
    // The v3 POOLSTAT allocation is exactly 2048 bytes, not an extensible prefix.
    if data.len() != 2048 || &data[..8] != b"POOLSTAT" {
        return Err(Error::Market);
    }
    let version = word(data, 8);
    if version != 3 {
        return Err(Error::UnsupportedVersion {
            venue: Venue::BisonFi,
            version,
        });
    }
    Ok(Market {
        venue: Venue::BisonFi,
        version,
        mints: [key(data, 184), key(data, 216)],
        vaults: [key(data, 120), key(data, 152)],
        publication_slot: word(data, 72),
        // Conservative observation limit, not a claim about the maker's stale-fill threshold.
        age_slots_max: 2,
        publication: Publication::BisonFi {
            timestamp_ns: word(data, 88),
            rebuilt_slot: word(data, 688),
            is_halted: data[824] != 0,
        },
    })
}

fn humidifi(data: &[u8]) -> Result<Market, Error> {
    // A matching size is insufficient: newer schemas reuse this allocation.
    if data.len() != 1728 || data[8..16] != [44, 90, 19, 124, 56, 111, 47, 150] {
        return Err(Error::Market);
    }
    let version = word(data, 1720);
    if !matches!(version, 8 | 9) {
        return Err(Error::UnsupportedVersion {
            venue: Venue::HumidiFi,
            version,
        });
    }
    const SLOT_MASK: u64 = 0x6e9d_e2b3_0b19_f1ea;
    Ok(Market {
        venue: Venue::HumidiFi,
        version,
        mints: [masked_key(data, 416), masked_key(data, 384)],
        vaults: [masked_key(data, 480), masked_key(data, 448)],
        publication_slot: word(data, 616) ^ SLOT_MASK,
        age_slots_max: word(data, 608) ^ SLOT_MASK,
        publication: Publication::HumidiFi,
    })
}

pub(super) fn word(data: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(
        data[offset..offset + 8]
            .try_into()
            .expect("validated fixed layout"),
    )
}

fn key(data: &[u8], offset: usize) -> Pubkey {
    Pubkey::new_from_array(
        data[offset..offset + 32]
            .try_into()
            .expect("validated fixed layout"),
    )
}

fn masked_key(data: &[u8], offset: usize) -> Pubkey {
    const MASKS: [u64; 4] = [
        0xfb5c_e87a_ae44_3c38,
        0x04a2_1784_51ba_c3c7,
        0x04a1_1787_51b9_c3c6,
        0x04a0_1786_51b8_c3c5,
    ];
    let mut bytes = [0; 32];
    for (index, mask) in MASKS.into_iter().enumerate() {
        bytes[index * 8..(index + 1) * 8]
            .copy_from_slice(&(word(data, offset + index * 8) ^ mask).to_le_bytes());
    }
    Pubkey::new_from_array(bytes)
}
