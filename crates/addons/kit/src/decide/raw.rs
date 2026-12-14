//! Raw transactions: instructions a strategy writes itself, which the host
//! signs and sends after the step's orders, in a session that enables raw
//! sends. Every part has a fixed capacity, so a raw transaction is a plain
//! value like the rest of the intents; what became of it is in the next
//! step's [`Snapshot::sends`](super::Snapshot::sends), as a
//! [`SendSource::Raw`](super::SendSource::Raw).

use super::feeds::Address;
use crate::TxOptions;

/// The most raw transactions in one step's intents: the probes that use them send
/// one at a time; each is a few kilobytes.
pub const RAW_MAX: usize = 2;

/// The most instructions in one: a raw send is a small, specific action.
pub const RAW_INSTRUCTIONS_MAX: usize = 4;

/// The most accounts one instruction names: a v1 transaction names 64
/// accounts in all, and one instruction rarely names more than 24.
pub const RAW_ACCOUNTS_MAX: usize = 24;

/// The most data bytes one instruction carries: a v1 transaction is at most
/// 4,096 bytes on the wire (SIMD-0385).
pub const RAW_DATA_MAX: usize = 4_096;

/// The most derived addresses, seeds per address, seed bytes and lookup
/// tables: the host's own limits (`crate::raw`) or less.
pub const RAW_DERIVED_MAX: usize = 8;
pub const RAW_SEEDS_MAX: usize = 4;
pub const RAW_SEED_BYTES_MAX: usize = 32;
pub const RAW_LOOKUP_TABLES_MAX: usize = 4;

/// The most fresh signers: the host's limit (`crate::raw::MAX_FRESH_SIGNERS`).
pub const RAW_FRESH_SIGNERS_MAX: u8 = 8;

/// A raw part past its capacity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Full;

impl std::fmt::Display for Full {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("past a raw transaction's capacity")
    }
}

impl std::error::Error for Full {}

/// Up to `N` bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bytes<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> Bytes<N> {
    /// `data`, if it fits.
    pub fn of(data: &[u8]) -> Result<Self, Full> {
        if data.len() > N {
            return Err(Full);
        }
        let mut bytes = [0u8; N];
        bytes[..data.len()].copy_from_slice(data);
        Ok(Bytes {
            bytes,
            len: data.len(),
        })
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    /// The bytes as text, if they are UTF-8.
    pub fn as_str(&self) -> Option<&str> {
        std::str::from_utf8(self.as_slice()).ok()
    }

    /// The start of `text` that fits, cut at a character's boundary.
    pub fn of_text(text: &str) -> Self {
        let mut end = text.len().min(N);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        Self::of(&text.as_bytes()[..end]).expect("cut to fit")
    }
}

/// Up to `N` values, refusing more: a raw transaction is either what its
/// author wrote or nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct List<T: Copy, const N: usize> {
    items: [Option<T>; N],
    len: usize,
}

impl<T: Copy, const N: usize> Default for List<T, N> {
    fn default() -> Self {
        List {
            items: [None; N],
            len: 0,
        }
    }
}

impl<T: Copy, const N: usize> List<T, N> {
    pub fn push(&mut self, value: T) -> Result<(), Full> {
        if self.len == N {
            return Err(Full);
        }
        self.items[self.len] = Some(value);
        self.len += 1;
        Ok(())
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> + '_ {
        self.items[..self.len]
            .iter()
            .map(|item| item.as_ref().expect("items below len are set"))
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// An account of a raw transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawKey {
    Address(Address),
    /// The strategy's authority, which signs every raw transaction.
    Authority,
    /// One of the transaction's fresh signers, from 0.
    Fresh(u8),
    /// One of its derived addresses, from 0.
    Derived(u16),
}

/// One account of an instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawMeta {
    pub key: RawKey,
    pub signer: bool,
    pub writable: bool,
}

/// One instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawInstruction {
    pub program: RawKey,
    pub accounts: List<RawMeta, RAW_ACCOUNTS_MAX>,
    pub data: Bytes<RAW_DATA_MAX>,
}

/// One seed of a program-derived address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawSeed {
    Bytes(Bytes<RAW_SEED_BYTES_MAX>),
    /// A key's 32 bytes.
    Key(RawKey),
}

/// How a derived address is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawDerivation {
    /// The program's address from `seeds`, with the bump the host finds.
    Pda {
        program: RawKey,
        seeds: List<RawSeed, RAW_SEEDS_MAX>,
    },
    /// `owner`'s associated token account for `mint`.
    Ata {
        owner: RawKey,
        mint: RawKey,
        token_program: RawKey,
    },
}

/// A raw transaction.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RawTransaction {
    pub instructions: List<RawInstruction, RAW_INSTRUCTIONS_MAX>,
    /// Address lookup tables to compile it with.
    pub lookup_tables: List<Address, RAW_LOOKUP_TABLES_MAX>,
    /// How many fresh signers its instructions name.
    pub fresh_signers: u8,
    /// Its derived addresses, resolved in order.
    pub derived: List<RawDerivation, RAW_DERIVED_MAX>,
    pub tx: Option<TxOptions>,
}

impl RawTransaction {
    /// The host's form of it.
    pub(crate) fn host(&self) -> crate::RawTransaction {
        crate::RawTransaction {
            instructions: self
                .instructions
                .iter()
                .map(|instruction| crate::raw::RawInstruction {
                    program: host_program(&instruction.program),
                    accounts: instruction
                        .accounts
                        .iter()
                        .map(|meta| crate::raw::RawAccount {
                            key: host_key(&meta.key),
                            signer: meta.signer,
                            writable: meta.writable,
                        })
                        .collect(),
                    data: instruction.data.as_slice().to_vec(),
                })
                .collect(),
            lookup_tables: self.lookup_tables.iter().map(Address::to_base58).collect(),
            fresh_signers: self.fresh_signers,
            derived: self.derived.iter().map(host_derivation).collect(),
            tx: self.tx,
        }
    }
}

/// A program is named by its address; the host's form has no other kind.
fn host_program(key: &RawKey) -> String {
    match key {
        RawKey::Address(address) => address.to_base58(),
        // The host refuses a program that isn't an address (`RawTransaction::check`).
        RawKey::Authority | RawKey::Fresh(_) | RawKey::Derived(_) => String::new(),
    }
}

fn host_key(key: &RawKey) -> crate::raw::AccountKey {
    match key {
        RawKey::Address(address) => crate::raw::AccountKey::Address(address.to_base58()),
        RawKey::Authority => crate::raw::AccountKey::Authority,
        RawKey::Fresh(index) => crate::raw::AccountKey::Fresh(*index),
        RawKey::Derived(index) => crate::raw::AccountKey::Derived(*index),
    }
}

fn host_derivation(derivation: &RawDerivation) -> crate::raw::Derivation {
    match derivation {
        RawDerivation::Pda { program, seeds } => crate::raw::Derivation::Pda {
            program: host_key(program),
            seeds: seeds
                .iter()
                .map(|seed| match seed {
                    RawSeed::Bytes(bytes) => crate::raw::Seed::Bytes(bytes.as_slice().to_vec()),
                    RawSeed::Key(key) => crate::raw::Seed::Key(host_key(key)),
                })
                .collect(),
        },
        RawDerivation::Ata {
            owner,
            mint,
            token_program,
        } => crate::raw::Derivation::Ata {
            owner: host_key(owner),
            mint: host_key(mint),
            token_program: host_key(token_program),
        },
    }
}
