//! What a chain tells a host as it happens: account writes, slots and
//! blocks, in the order the chain produced them. A geyser plugin sends
//! these from inside a validator, and a test sends recorded ones; the host
//! that trades on them (`mtx-runtime`'s `live`) sees no difference.
//!
//! Keys are raw bytes: this crate holds no chain code.

/// An account's or a program's address.
pub type Address = [u8; 32];

/// One thing the chain did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedEvent {
    /// An account was written in `slot`.
    Account(AccountWrite),
    /// A slot reached `status`.
    Slot {
        slot: u64,
        parent: Option<u64>,
        status: SlotStatus,
    },
    /// A block was produced: its hash is what the next transactions name.
    Block {
        slot: u64,
        blockhash: String,
        block_time_unix: Option<i64>,
        block_height: Option<u64>,
    },
}

/// A transaction the validator rebuilt from a slot's shreds, before it ran
/// it: what the slot is about to do, not what it did. Its keys are static
/// then loaded (writable, then read-only), as the transaction indexes them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeshredTransaction {
    pub slot: u64,
    pub signature: [u8; 64],
    pub account_keys: Vec<Address>,
    pub instructions: Vec<CompiledInstruction>,
    /// The completed data set that carried it: `[first, end)` shred
    /// indexes, when the host reports them.
    pub shreds: Option<(u32, u32)>,
    /// When a shred reader outside the validator saw it at each point, if
    /// one found it ([`ShredStamps`]).
    pub stamps: Option<ShredStamps>,
}

/// When a transaction a shred reader found reached each point on its way
/// to a runtime on the same host, in nanoseconds of the wall clock
/// (`CLOCK_REALTIME`): the kernel stamps a packet's arrival with it, and two
/// processes share it. A reader converts them to its monotonic clock once,
/// with one paired sample of both. 0 is a point not reached.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ShredStamps {
    /// The kernel took in the shred that made it readable whole.
    pub arrived_ns: u64,
    /// The reader received that shred from the kernel.
    pub taken_ns: u64,
    /// The reader sent it.
    pub sent_ns: u64,
    /// The runtime received it.
    pub received_ns: u64,
    /// The runtime decoded it.
    pub decoded_ns: u64,
    /// The runtime learned its signature checks: 0 while it doesn't know, a
    /// reader having sent it before checking ([`datagram::Kind::Candidate`]).
    pub verified_ns: u64,
}

impl DeshredTransaction {
    /// Whether its signature is known to check: the validator's copies
    /// always are; a reader's candidate isn't until its verdict comes. Only
    /// a verified transaction may be acted on past deciding: nothing is
    /// signed on an unverified one.
    pub fn is_verified(&self) -> bool {
        self.stamps.is_none_or(|stamps| stamps.verified_ns > 0)
    }
}

impl ShredStamps {
    /// Now, on the clock the stamps use.
    pub fn now_ns() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| {
                u64::try_from(since.as_nanos()).unwrap_or(u64::MAX)
            })
    }
}

/// One instruction of a transaction, by index into its account keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledInstruction {
    pub program: u8,
    pub accounts: Vec<u8>,
    pub data: Vec<u8>,
}

/// An account as a write left it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountWrite {
    pub slot: u64,
    pub address: Address,
    pub owner: Address,
    pub lamports: u64,
    pub data: Vec<u8>,
    /// Orders the writes of one account within a slot: the higher is later.
    pub write_version: u64,
}

/// How far along a slot is, as a validator reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SlotStatus {
    /// The first shred of the slot arrived: its leader has started.
    FirstShredReceived,
    /// Every shred of the slot arrived.
    Completed,
    /// The validator made a bank for the slot.
    CreatedBank,
    /// The slot was replayed: the highest slot of the heaviest fork.
    Processed,
    /// A supermajority voted on the slot.
    Confirmed,
    /// The slot is finalized.
    Rooted,
    /// The slot's fork was abandoned.
    Dead,
}

impl SlotStatus {
    /// The name a journal writes it under.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FirstShredReceived => "first_shred_received",
            Self::Completed => "completed",
            Self::CreatedBank => "created_bank",
            Self::Processed => "processed",
            Self::Confirmed => "confirmed",
            Self::Rooted => "rooted",
            Self::Dead => "dead",
        }
    }
}

/// A [`DeshredTransaction`] as one datagram, for a process outside the
/// validator that reads shreds itself (`mtx-shredtap`) to hand the runtime:
/// a 4-byte tag, a version and a [`datagram::Kind`], the slot and
/// signature, the reader's three [`super::ShredStamps`] (arrived, taken,
/// sent), the keys, then the instructions, every length little-endian. Bounded so one datagram is at
/// most [`DESHRED_DATAGRAM_BYTES_MAX`].
pub mod datagram {
    use super::{Address, CompiledInstruction, DeshredTransaction, ShredStamps};

    /// What a datagram says of its transaction's signature.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Kind {
        /// Checked by the reader before it was sent.
        Verified,
        /// Sent before its signature was checked, so a reader can start on
        /// it: its verdict follows as another datagram of the same
        /// transaction, [`Kind::Verified`] or [`Kind::Forged`].
        Candidate,
        /// The candidate of this signature failed its check.
        Forged,
    }

    impl Kind {
        fn byte(self) -> u8 {
            match self {
                Kind::Verified => 0,
                Kind::Candidate => 1,
                Kind::Forged => 2,
            }
        }

        fn of(byte: u8) -> Option<Self> {
            match byte {
                0 => Some(Kind::Verified),
                1 => Some(Kind::Candidate),
                2 => Some(Kind::Forged),
                _ => None,
            }
        }
    }

    /// Where the kind byte sits: after the tag and the version. A reader
    /// that checked a candidate rewrites it in place to send the verdict.
    pub const KIND_AT: usize = 5;

    /// The first bytes of every datagram: "MTXD".
    pub const TAG: [u8; 4] = *b"MTXD";
    /// The encoding's version: 2 carried the reader's stamps, 3 adds the
    /// [`Kind`]. A datagram of another version is refused whole, so a reader
    /// and a runtime built apart never misread each other.
    pub const VERSION: u8 = 3;
    /// Keys one transaction may carry: Solana's 128 locks plus 256 loaded.
    pub const KEYS_MAX: usize = 384;
    /// Instructions one transaction may carry: a 4 KB transaction holds
    /// fewer.
    pub const INSTRUCTIONS_MAX: usize = 256;
    /// A datagram's size at most: keys and instruction data of the largest
    /// transaction, with room.
    pub const DESHRED_DATAGRAM_BYTES_MAX: usize = 32 * 1024;

    /// Rewrite an encoded datagram's kind in place: a reader that sent a
    /// candidate sends its verdict as the same bytes. `false`, untouched,
    /// for bytes that aren't a datagram of this version.
    pub fn set_kind(bytes: &mut [u8], kind: Kind) -> bool {
        let is_ours = bytes.len() > KIND_AT
            && bytes[..TAG.len()] == TAG
            && bytes[TAG.len()] == VERSION
            && Kind::of(bytes[KIND_AT]).is_some();
        if !is_ours {
            return false;
        }
        bytes[KIND_AT] = kind.byte();
        true
    }

    /// The datagram for `transaction` of `kind`, or `None` past the bounds
    /// or with an index past its keys: what [`decode`] would refuse is never
    /// sent (a reader's candidate, sent before its signature is checked, may
    /// be bytes misread as a transaction).
    pub fn encode(transaction: &DeshredTransaction, kind: Kind) -> Option<Vec<u8>> {
        if transaction.account_keys.len() > KEYS_MAX
            || transaction.instructions.len() > INSTRUCTIONS_MAX
        {
            return None;
        }
        let keys = transaction.account_keys.len();
        let is_past_keys = transaction.instructions.iter().any(|instruction| {
            usize::from(instruction.program) >= keys
                || instruction.accounts.iter().any(|a| usize::from(*a) >= keys)
        });
        if is_past_keys {
            return None;
        }
        let mut out = Vec::with_capacity(512);
        out.extend_from_slice(&TAG);
        out.push(VERSION);
        out.push(kind.byte());
        assert_eq!(out.len(), KIND_AT + 1, "the kind where it is rewritten");
        out.extend_from_slice(&transaction.slot.to_le_bytes());
        out.extend_from_slice(&transaction.signature);
        let stamps = transaction.stamps.unwrap_or_default();
        for stamp in [stamps.arrived_ns, stamps.taken_ns, stamps.sent_ns] {
            out.extend_from_slice(&stamp.to_le_bytes());
        }
        out.extend_from_slice(&(transaction.account_keys.len() as u16).to_le_bytes());
        for key in &transaction.account_keys {
            out.extend_from_slice(key);
        }
        out.extend_from_slice(&(transaction.instructions.len() as u16).to_le_bytes());
        for instruction in &transaction.instructions {
            let accounts = u16::try_from(instruction.accounts.len()).ok()?;
            let data = u16::try_from(instruction.data.len()).ok()?;
            out.push(instruction.program);
            out.extend_from_slice(&accounts.to_le_bytes());
            out.extend_from_slice(&instruction.accounts);
            out.extend_from_slice(&data.to_le_bytes());
            out.extend_from_slice(&instruction.data);
        }
        (out.len() <= DESHRED_DATAGRAM_BYTES_MAX).then_some(out)
    }

    /// The transaction in `bytes`, or why not. Every index is checked against
    /// the keys, so a reader never indexes past them.
    pub fn decode(bytes: &[u8]) -> Result<(DeshredTransaction, Kind), &'static str> {
        let mut at = 0usize;
        let mut take = |n: usize| -> Result<&[u8], &'static str> {
            let end = at.checked_add(n).ok_or("a length overflows")?;
            let taken = bytes.get(at..end).ok_or("truncated")?;
            at = end;
            Ok(taken)
        };
        if bytes.len() > DESHRED_DATAGRAM_BYTES_MAX || take(4)? != TAG || take(1)?[0] != VERSION {
            return Err("not a deshred datagram of this version");
        }
        let kind = Kind::of(take(1)?[0]).ok_or("an unknown kind")?;
        let slot = u64::from_le_bytes(take(8)?.try_into().expect("8 bytes"));
        let signature: [u8; 64] = take(64)?.try_into().expect("64 bytes");
        let mut stamp = || -> Result<u64, &'static str> {
            Ok(u64::from_le_bytes(take(8)?.try_into().expect("8 bytes")))
        };
        let (arrived_ns, taken_ns, sent_ns) = (stamp()?, stamp()?, stamp()?);
        let keys = usize::from(u16::from_le_bytes(take(2)?.try_into().expect("2 bytes")));
        if keys == 0 || keys > KEYS_MAX {
            return Err("key count out of bounds");
        }
        let account_keys: Vec<Address> = take(keys * 32)?
            .chunks_exact(32)
            .map(|key| key.try_into().expect("32 bytes"))
            .collect();
        let count = usize::from(u16::from_le_bytes(take(2)?.try_into().expect("2 bytes")));
        if count > INSTRUCTIONS_MAX {
            return Err("instruction count out of bounds");
        }
        let mut instructions = Vec::with_capacity(count);
        for _ in 0..count {
            let program = take(1)?[0];
            let accounts = usize::from(u16::from_le_bytes(take(2)?.try_into().expect("2 bytes")));
            let accounts = take(accounts)?.to_vec();
            let data = usize::from(u16::from_le_bytes(take(2)?.try_into().expect("2 bytes")));
            let data = take(data)?.to_vec();
            if usize::from(program) >= keys || accounts.iter().any(|a| usize::from(*a) >= keys) {
                return Err("an index past the keys");
            }
            instructions.push(CompiledInstruction {
                program,
                accounts,
                data,
            });
        }
        if at != bytes.len() {
            return Err("bytes after the transaction");
        }
        let transaction = DeshredTransaction {
            slot,
            signature,
            account_keys,
            instructions,
            shreds: None,
            // The receiving side stamps its own points.
            stamps: Some(ShredStamps {
                arrived_ns,
                taken_ns,
                sent_ns,
                received_ns: 0,
                decoded_ns: 0,
                verified_ns: 0,
            }),
        };
        Ok((transaction, kind))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_transaction_round_trips_and_bad_datagrams_are_refused() {
            let transaction = DeshredTransaction {
                slot: 480_000_000,
                signature: [7; 64],
                account_keys: vec![[1; 32], [2; 32], [3; 32]],
                instructions: vec![CompiledInstruction {
                    program: 2,
                    accounts: vec![0, 1],
                    data: vec![9; 300],
                }],
                shreds: None,
                stamps: Some(ShredStamps {
                    arrived_ns: 1_000,
                    taken_ns: 2_000,
                    sent_ns: 3_000,
                    received_ns: 0,
                    decoded_ns: 0,
                    verified_ns: 0,
                }),
            };
            let bytes = encode(&transaction, Kind::Candidate).unwrap();
            assert_eq!(
                decode(&bytes).unwrap(),
                (transaction.clone(), Kind::Candidate)
            );
            // A verdict is the candidate's bytes with its kind rewritten.
            for verdict in [Kind::Verified, Kind::Forged] {
                let mut rewritten = bytes.clone();
                assert!(set_kind(&mut rewritten, verdict));
                assert_eq!(decode(&rewritten).unwrap(), (transaction.clone(), verdict));
            }
            let mut unknown = bytes.clone();
            unknown[KIND_AT] = 9;
            assert_eq!(decode(&unknown), Err("an unknown kind"));
            assert!(
                !set_kind(&mut unknown, Kind::Verified),
                "not ours: untouched"
            );
            assert!(!set_kind(&mut [0u8; 3], Kind::Verified));
            // Another version is refused whole: a reader and a runtime
            // built apart never misread each other.
            let mut older = bytes.clone();
            older[4] = VERSION - 1;
            assert_eq!(
                decode(&older),
                Err("not a deshred datagram of this version")
            );
            for cut in 0..bytes.len() {
                assert!(decode(&bytes[..cut]).is_err(), "cut at {cut}");
            }
            // An index past the keys is never encoded, and refused if sent:
            // the bytes of one with a key more, that key cut out.
            let mut past = transaction.clone();
            let keys = past.account_keys.len();
            past.instructions[0].accounts = vec![u8::try_from(keys).unwrap()];
            assert_eq!(encode(&past, Kind::Verified), None);
            past.account_keys.push([0xAB; 32]);
            let mut cut = encode(&past, Kind::Verified).unwrap();
            let count_at = KIND_AT + 1 + 8 + 64 + 3 * 8;
            assert_eq!(cut[count_at..count_at + 2], (keys as u16 + 1).to_le_bytes());
            cut[count_at..count_at + 2].copy_from_slice(&(keys as u16).to_le_bytes());
            let last_key = count_at + 2 + 32 * keys;
            assert_eq!(cut[last_key..last_key + 32], [0xAB; 32]);
            cut.drain(last_key..last_key + 32);
            assert_eq!(decode(&cut), Err("an index past the keys"));
            let mut trailing = bytes.clone();
            trailing.push(0);
            assert!(decode(&trailing).is_err());
            let mut tag = bytes;
            tag[0] = b'X';
            assert!(decode(&tag).is_err());
        }
    }
}
