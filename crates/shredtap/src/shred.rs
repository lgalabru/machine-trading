//! A data shred's headers, as Agave lays them out (`solana_ledger::shred`).
//!
//! Common header: signature (64), variant (1), slot (8), index (4), version
//! (2), FEC set index (4): 83 bytes. A data shred adds parent offset (2),
//! flags (1) and size (2): 88 bytes, then its data, up to `size`.

/// Bytes before a data shred's data.
pub const DATA_HEADERS_BYTES: usize = 88;
/// The largest shred a packet carries: Solana's 1,232-byte packet.
pub const SHRED_BYTES_MAX: usize = 1_232;
/// The data shred flag that ends a data set: the last shred of one batch of
/// the leader's entries.
pub const DATA_COMPLETE: u8 = 0x40;
/// Data shreds one slot holds at most (`MAX_DATA_SHREDS_PER_SLOT`).
pub const DATA_SHREDS_PER_SLOT_MAX: u32 = 32_768;

/// A data shred's headers and where its data is in the packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataShred {
    pub slot: u64,
    pub index: u32,
    /// Whether it ends a data set.
    pub completes_set: bool,
    /// Its data's range in the packet.
    pub data_start: usize,
    pub data_end: usize,
}

/// Why a packet isn't a data shred this module reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Shorter than a data shred's headers, or longer than a packet.
    Length,
    /// A coding shred: parity, no transactions.
    Coding,
    /// A variant byte no Agave version writes.
    Variant,
    /// A size field outside the packet, or an index past a slot's bound.
    Bounds,
}

/// The data shred in `packet`, if it is one.
pub fn parse(packet: &[u8]) -> Result<DataShred, Refusal> {
    if packet.len() < DATA_HEADERS_BYTES || packet.len() > SHRED_BYTES_MAX {
        return Err(Refusal::Length);
    }
    let variant = packet[64];
    match variant & 0xF0 {
        // Merkle data: plain (0x80), chained (0x90), chained and resigned (0xB0).
        0x80 | 0x90 | 0xB0 => {}
        // Merkle coding: plain (0x40), chained (0x60), chained and resigned (0x70).
        0x40 | 0x60 | 0x70 => return Err(Refusal::Coding),
        // Legacy data (0xA5) and coding (0x5A).
        _ if variant == 0xA5 => {}
        _ if variant == 0x5A => return Err(Refusal::Coding),
        _ => return Err(Refusal::Variant),
    }
    let slot = u64::from_le_bytes(packet[65..73].try_into().expect("8 bytes"));
    let index = u32::from_le_bytes(packet[73..77].try_into().expect("4 bytes"));
    let flags = packet[85];
    let size = usize::from(u16::from_le_bytes([packet[86], packet[87]]));
    if index >= DATA_SHREDS_PER_SLOT_MAX || size < DATA_HEADERS_BYTES || size > packet.len() {
        return Err(Refusal::Bounds);
    }
    Ok(DataShred {
        slot,
        index,
        completes_set: flags & DATA_COMPLETE != 0,
        data_start: DATA_HEADERS_BYTES,
        data_end: size,
    })
}

#[cfg(test)]
pub(crate) fn synthetic(slot: u64, index: u32, completes_set: bool, data: &[u8]) -> Vec<u8> {
    let mut packet = vec![0u8; DATA_HEADERS_BYTES];
    packet[64] = 0x90;
    packet[65..73].copy_from_slice(&slot.to_le_bytes());
    packet[73..77].copy_from_slice(&index.to_le_bytes());
    packet[85] = if completes_set { DATA_COMPLETE } else { 0 };
    let size = u16::try_from(DATA_HEADERS_BYTES + data.len()).expect("a packet's size");
    packet[86..88].copy_from_slice(&size.to_le_bytes());
    packet.extend_from_slice(data);
    packet
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_data_shred_reads_and_its_neighbours_are_refused() {
        let packet = synthetic(7, 3, true, &[1, 2, 3]);
        let shred = parse(&packet).unwrap();
        assert_eq!((shred.slot, shred.index, shred.completes_set), (7, 3, true));
        assert_eq!(&packet[shred.data_start..shred.data_end], &[1, 2, 3]);
        let mut coding = packet.clone();
        coding[64] = 0x60;
        assert_eq!(parse(&coding), Err(Refusal::Coding));
        let mut unknown = packet.clone();
        unknown[64] = 0x10;
        assert_eq!(parse(&unknown), Err(Refusal::Variant));
        let mut oversized = packet.clone();
        oversized[86..88].copy_from_slice(&2_000u16.to_le_bytes());
        assert_eq!(parse(&oversized), Err(Refusal::Bounds));
        assert_eq!(parse(&packet[..40]), Err(Refusal::Length));
    }
}
