//! A data set's entries, and the transactions in them, from their bytes.
//!
//! A data set is a bincode `Vec<Entry>`: a `u64` count, then per entry a
//! `u64` hash count, a 32-byte hash and a `Vec<VersionedTransaction>` (a
//! `u64` count, then each transaction in its wire format).
//!
//! A transaction's first byte says its format. Under 0x80 it is a legacy or
//! v0 transaction: that byte counts its signatures, which come first, then
//! its message (v0 when the message's first byte has its top bit set): 3
//! header bytes, short-vec account keys, the recent blockhash, short-vec
//! instructions and, for v0, short-vec address table lookups. 0x81 is a v1
//! transaction (SIMD-0385, `solana-message` `v1`): its message first, then
//! one signature for each the header requires. A v1 message: 3 header
//! bytes, a `u32` config mask, the lifetime blockhash, `u8` instruction and
//! address counts, the addresses, a value for each config bit set, 4-byte
//! instruction headers, then each instruction's accounts and data.

/// Entries one data set may hold: a leader batch is a few hundred at most.
pub const ENTRIES_MAX: u64 = 1 << 16;
/// Transactions one entry may hold: an entry of a full block's worth.
pub const TRANSACTIONS_PER_ENTRY_MAX: u64 = 1 << 16;
/// Instructions preallocated for at most: a packet holds fewer.
const INSTRUCTIONS_MAX: usize = 256;
/// Address table lookups one v0 message may carry: a 1,232-byte message
/// holds far fewer (each costs at least 35 bytes).
pub const LOOKUPS_MAX: usize = 32;
/// Keys one transaction may load from its tables: Solana's account limit.
pub const LOADED_KEYS_MAX: usize = 256;

/// One transaction of a data set: its first signature, its static account
/// keys, and where its bytes end in the data set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transaction {
    pub signature: [u8; 64],
    /// The keys written in the message; keys loaded from lookup tables
    /// aren't here.
    pub keys: Vec<[u8; 32]>,
    /// The address tables it loads keys from (v0 only), in message order.
    pub lookups: Vec<Lookup>,
    /// Its instructions, by index into its keys (loaded keys after the
    /// written ones).
    pub instructions: Vec<Instruction>,
    /// The bytes its signatures sign, in the bytes it was read from.
    pub message: std::ops::Range<usize>,
    /// Its first byte, in the bytes it was read from.
    pub start: usize,
    /// The byte after its last, in the data set's bytes.
    pub end: usize,
}

/// One address table lookup of a v0 message: the table, and the indexes of
/// the keys it loads as writable and as read-only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lookup {
    pub table: [u8; 32],
    pub writable: Vec<u8>,
    pub readonly: Vec<u8>,
}

impl Transaction {
    /// Whether it loads keys from address lookup tables.
    pub fn uses_lookup_tables(&self) -> bool {
        !self.lookups.is_empty()
    }
}

/// One instruction: its program and accounts by key index, and its data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instruction {
    pub program: u8,
    pub accounts: Vec<u8>,
    pub data: Vec<u8>,
}

/// Why a data set's bytes don't read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Malformed {
    /// The bytes end inside a field.
    Truncated,
    /// A count past its bound.
    Count,
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], Malformed> {
        let end = self.at.checked_add(n).ok_or(Malformed::Truncated)?;
        let taken = self.bytes.get(self.at..end).ok_or(Malformed::Truncated)?;
        self.at = end;
        Ok(taken)
    }

    fn u8(&mut self) -> Result<u8, Malformed> {
        Ok(self.take(1)?[0])
    }

    fn u64(&mut self) -> Result<u64, Malformed> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().expect("8 bytes"),
        ))
    }

    /// Solana's compact `u16`: seven bits a byte, at most three bytes.
    fn short_vec_len(&mut self) -> Result<usize, Malformed> {
        let mut value = 0usize;
        for byte_index in 0..3 {
            let byte = self.u8()?;
            value |= usize::from(byte & 0x7F) << (7 * byte_index);
            if byte & 0x80 == 0 {
                return if value <= usize::from(u16::MAX) {
                    Ok(value)
                } else {
                    Err(Malformed::Count)
                };
            }
        }
        Err(Malformed::Count)
    }
}

/// The transactions of a whole data set, in order, each with its end.
pub fn transactions(bytes: &[u8]) -> Result<Vec<Transaction>, Malformed> {
    let mut reader = Reader { bytes, at: 0 };
    let entries = reader.u64()?;
    if entries > ENTRIES_MAX {
        return Err(Malformed::Count);
    }
    let mut found = Vec::new();
    for _ in 0..entries {
        reader.u64()?; // hash count
        reader.take(32)?; // hash
        let count = reader.u64()?;
        if count > TRANSACTIONS_PER_ENTRY_MAX {
            return Err(Malformed::Count);
        }
        for _ in 0..count {
            found.push(transaction(&mut reader)?);
        }
    }
    assert!(reader.at <= bytes.len(), "the reader stays in its bytes");
    Ok(found)
}

/// The one transaction starting at `start` in `bytes`, its end relative to
/// `bytes`: for reading a transaction found inside a shred, without its
/// data set's earlier bytes.
pub fn transaction_at(bytes: &[u8], start: usize) -> Result<Transaction, Malformed> {
    let mut reader = Reader { bytes, at: start };
    transaction(&mut reader)
}

/// The v1 transaction's first byte.
const V1_PREFIX: u8 = 0x81;
/// A v1 config mask's known bits: priority fee (bits 0-1, together), compute
/// unit limit, loaded accounts data size and heap size.
const V1_CONFIG_BITS: u32 = 0b1_1111;

fn transaction(reader: &mut Reader<'_>) -> Result<Transaction, Malformed> {
    let start = reader.at;
    let mut found = transaction_from(reader)?;
    found.start = start;
    Ok(found)
}

fn transaction_from(reader: &mut Reader<'_>) -> Result<Transaction, Malformed> {
    let first = *reader.bytes.get(reader.at).ok_or(Malformed::Truncated)?;
    if first == V1_PREFIX {
        return transaction_v1(reader);
    }
    if first & 0x80 != 0 {
        return Err(Malformed::Count);
    }
    let signatures = reader.short_vec_len()?;
    if signatures == 0 {
        return Err(Malformed::Count);
    }
    let signature: [u8; 64] = reader.take(64)?.try_into().expect("64 bytes");
    reader.take((signatures - 1) * 64)?;
    let message_start = reader.at;
    let first = reader.u8()?;
    let versioned = first & 0x80 != 0;
    // v0's prefix byte is followed by the 3 header bytes; legacy's first
    // byte is the header's first.
    reader.take(if versioned { 3 } else { 2 })?;
    let key_count = reader.short_vec_len()?;
    let keys = reader
        .take(key_count * 32)?
        .chunks_exact(32)
        .map(|key| key.try_into().expect("32 bytes"))
        .collect();
    reader.take(32)?; // recent blockhash
    let count = reader.short_vec_len()?;
    let mut instructions = Vec::with_capacity(count.min(INSTRUCTIONS_MAX));
    for _ in 0..count {
        let program = reader.u8()?;
        let accounts = reader.short_vec_len()?;
        let accounts = reader.take(accounts)?.to_vec();
        let data = reader.short_vec_len()?;
        let data = reader.take(data)?.to_vec();
        instructions.push(Instruction {
            program,
            accounts,
            data,
        });
    }
    let mut lookups = Vec::new();
    if versioned {
        let count = reader.short_vec_len()?;
        if count > LOOKUPS_MAX {
            return Err(Malformed::Count);
        }
        let mut loaded = 0usize;
        for _ in 0..count {
            let table: [u8; 32] = reader.take(32)?.try_into().expect("32 bytes");
            let writable = reader.short_vec_len()?;
            let writable = reader.take(writable)?.to_vec();
            let readonly = reader.short_vec_len()?;
            let readonly = reader.take(readonly)?.to_vec();
            loaded += writable.len() + readonly.len();
            if loaded > LOADED_KEYS_MAX {
                return Err(Malformed::Count);
            }
            lookups.push(Lookup {
                table,
                writable,
                readonly,
            });
        }
    }
    Ok(Transaction {
        signature,
        keys,
        lookups,
        instructions,
        message: message_start..reader.at,
        start: 0,
        end: reader.at,
    })
}

fn transaction_v1(reader: &mut Reader<'_>) -> Result<Transaction, Malformed> {
    let message_start = reader.at;
    reader.u8()?; // version
    let required_signatures = usize::from(reader.u8()?);
    reader.take(2)?; // the rest of the header
    let mask = u32::from_le_bytes(reader.take(4)?.try_into().expect("4 bytes"));
    if mask & !V1_CONFIG_BITS != 0 || (mask & 0b11 != 0 && mask & 0b11 != 0b11) {
        return Err(Malformed::Count);
    }
    reader.take(32)?; // lifetime blockhash
    let instructions = usize::from(reader.u8()?);
    let addresses = usize::from(reader.u8()?);
    let keys = reader
        .take(addresses * 32)?
        .chunks_exact(32)
        .map(|key| key.try_into().expect("32 bytes"))
        .collect();
    // The priority fee is 8 bytes; each other value is 4.
    let config_bytes = if mask & 0b11 != 0 { 8 } else { 0 } + 4 * (mask >> 2).count_ones() as usize;
    reader.take(config_bytes)?;
    let headers = reader.take(instructions * 4)?;
    let mut parsed = Vec::with_capacity(instructions);
    for header in headers.chunks_exact(4) {
        let accounts = usize::from(header[1]);
        let data = usize::from(u16::from_le_bytes([header[2], header[3]]));
        parsed.push(Instruction {
            program: header[0],
            accounts: reader.take(accounts)?.to_vec(),
            data: reader.take(data)?.to_vec(),
        });
    }
    if required_signatures == 0 {
        return Err(Malformed::Count);
    }
    let message = message_start..reader.at;
    let signature: [u8; 64] = reader.take(64)?.try_into().expect("64 bytes");
    reader.take((required_signatures - 1) * 64)?;
    Ok(Transaction {
        signature,
        keys,
        lookups: Vec::new(),
        instructions: parsed,
        message,
        start: 0,
        end: reader.at,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn short_vec(n: usize) -> Vec<u8> {
        let mut out = Vec::new();
        let mut value = n;
        loop {
            let byte = (value & 0x7F) as u8;
            value >>= 7;
            if value == 0 {
                out.push(byte);
                return out;
            }
            out.push(byte | 0x80);
        }
    }

    /// A v0 transaction signed `tag`, with `keys` and one lookup when asked.
    pub(crate) fn transaction_bytes(tag: u8, keys: &[[u8; 32]], lookup: bool) -> Vec<u8> {
        let mut out = short_vec(1);
        out.extend([tag; 64]);
        out.extend([0x80, 1, 0, 1]);
        out.extend(short_vec(keys.len()));
        for key in keys {
            out.extend(key);
        }
        out.extend([9u8; 32]);
        out.extend(short_vec(1));
        out.push(0);
        out.extend(short_vec(2));
        out.extend([0, 1]);
        out.extend(short_vec(200)); // a two-byte short-vec length
        out.extend(vec![5u8; 200]);
        out.extend(short_vec(usize::from(lookup)));
        if lookup {
            out.extend([3u8; 32]);
            out.extend(short_vec(1));
            out.push(0);
            out.extend(short_vec(0));
        }
        out
    }

    pub(crate) fn data_set(transactions: &[Vec<u8>]) -> Vec<u8> {
        let mut out = 1u64.to_le_bytes().to_vec();
        out.extend(7u64.to_le_bytes());
        out.extend([1u8; 32]);
        out.extend((transactions.len() as u64).to_le_bytes());
        for transaction in transactions {
            out.extend(transaction);
        }
        out
    }

    #[test]
    fn transactions_read_with_their_keys_and_ends() {
        let first = transaction_bytes(1, &[[4; 32], [5; 32]], false);
        let second = transaction_bytes(2, &[[6; 32]], true);
        let bytes = data_set(&[first.clone(), second.clone()]);
        let found = transactions(&bytes).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].signature, [1; 64]);
        assert_eq!(found[0].keys, vec![[4; 32], [5; 32]]);
        assert!(!found[0].uses_lookup_tables() && found[1].uses_lookup_tables());
        assert_eq!(
            found[1].lookups,
            vec![Lookup {
                table: [3; 32],
                writable: vec![0],
                readonly: vec![],
            }],
            "the lookup's table and indexes are kept, not skipped"
        );
        assert_eq!(found[1].end, bytes.len(), "the last ends with the set");
        assert_eq!(found[0].end + second.len(), found[1].end);
    }

    /// A v1 transaction signed `tag`: one signer, a compute unit limit and a
    /// priority fee configured, `keys` and one instruction.
    pub(crate) fn transaction_v1_bytes(tag: u8, keys: &[[u8; 32]]) -> Vec<u8> {
        let mut out = vec![0x81, 1, 0, 1];
        out.extend(0b111u32.to_le_bytes());
        out.extend([9u8; 32]);
        out.extend([1u8, keys.len() as u8]);
        for key in keys {
            out.extend(key);
        }
        out.extend(5_000u64.to_le_bytes());
        out.extend(200_000u32.to_le_bytes());
        out.extend([0u8, 2, 3, 0]); // program 0, 2 accounts, 3 data bytes
        out.extend([0u8, 1, 7, 7, 7]);
        out.extend([tag; 64]);
        out
    }

    #[test]
    fn a_v1_transaction_reads_between_older_ones() {
        let v1 = transaction_v1_bytes(3, &[[8; 32], [9; 32]]);
        let bytes = data_set(&[
            transaction_bytes(1, &[[4; 32]], false),
            v1.clone(),
            transaction_bytes(2, &[[5; 32]], true),
        ]);
        let found = transactions(&bytes).unwrap();
        assert_eq!(found.len(), 3);
        assert_eq!(
            found[1].signature, [3; 64],
            "a v1 signature comes after its message"
        );
        assert_eq!(found[1].keys, vec![[8; 32], [9; 32]]);
        assert!(!found[1].uses_lookup_tables());
        assert_eq!(found[2].signature, [2; 64]);
        let mut unknown = v1.clone();
        unknown[4] = 0b10_0000;
        assert!(
            transactions(&data_set(&[unknown])).is_err(),
            "an unknown config bit"
        );
        let mut half_fee = v1;
        half_fee[4] = 0b01;
        assert!(
            transactions(&data_set(&[half_fee])).is_err(),
            "half a priority fee"
        );
    }

    #[test]
    fn truncated_or_absurd_bytes_are_refused() {
        let bytes = data_set(&[transaction_bytes(1, &[[4; 32]], false)]);
        for cut in 0..bytes.len() {
            assert!(transactions(&bytes[..cut]).is_err(), "cut at {cut}");
        }
        let mut huge = bytes.clone();
        huge[..8].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(transactions(&huge), Err(Malformed::Count));
    }
}
