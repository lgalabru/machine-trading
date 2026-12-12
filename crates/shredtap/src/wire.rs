//! A data set's entries, and the transactions in them, from their bytes.
//!
//! A data set is a bincode `Vec<Entry>`: a `u64` count, then per entry a
//! `u64` hash count, a 32-byte hash and a `Vec<VersionedTransaction>` (a
//! `u64` count, then each transaction in its wire format). A transaction's
//! wire format: short-vec signatures, then its message (legacy, or v0 when
//! the first byte has its top bit set): 3 header bytes, short-vec account
//! keys, the recent blockhash, short-vec instructions and, for v0, short-vec
//! address table lookups.

/// Entries one data set may hold: a leader batch is a few hundred at most.
pub const ENTRIES_MAX: u64 = 1 << 16;
/// Transactions one entry may hold: an entry of a full block's worth.
pub const TRANSACTIONS_PER_ENTRY_MAX: u64 = 1 << 16;

/// One transaction of a data set: its first signature, its static account
/// keys, and where its bytes end in the data set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transaction {
    pub signature: [u8; 64],
    /// The keys written in the message; keys loaded from lookup tables
    /// aren't here.
    pub keys: Vec<[u8; 32]>,
    /// Whether it loads keys from address lookup tables.
    pub uses_lookup_tables: bool,
    /// The byte after its last, in the data set's bytes.
    pub end: usize,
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

    /// Skip a short-vec of `width`-byte items.
    fn skip_short_vec(&mut self, width: usize) -> Result<(), Malformed> {
        let n = self.short_vec_len()?;
        self.take(n.checked_mul(width).ok_or(Malformed::Count)?)?;
        Ok(())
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

fn transaction(reader: &mut Reader<'_>) -> Result<Transaction, Malformed> {
    let signatures = reader.short_vec_len()?;
    if signatures == 0 {
        return Err(Malformed::Count);
    }
    let signature: [u8; 64] = reader.take(64)?.try_into().expect("64 bytes");
    reader.take((signatures - 1) * 64)?;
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
    let instructions = reader.short_vec_len()?;
    for _ in 0..instructions {
        reader.u8()?; // program id index
        reader.skip_short_vec(1)?; // account indexes
        reader.skip_short_vec(1)?; // data
    }
    let mut uses_lookup_tables = false;
    if versioned {
        let lookups = reader.short_vec_len()?;
        uses_lookup_tables = lookups > 0;
        for _ in 0..lookups {
            reader.take(32)?;
            reader.skip_short_vec(1)?;
            reader.skip_short_vec(1)?;
        }
    }
    Ok(Transaction {
        signature,
        keys,
        uses_lookup_tables,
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
        assert!(!found[0].uses_lookup_tables && found[1].uses_lookup_tables);
        assert_eq!(found[1].end, bytes.len(), "the last ends with the set");
        assert_eq!(found[0].end + second.len(), found[1].end);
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
