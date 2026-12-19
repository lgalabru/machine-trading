//! Address lookup tables, so a v0 transaction read from shreds carries every
//! key it uses.
//!
//! A v0 message names most of its accounts by index into address lookup
//! tables. The runtime matches a transaction to the pools it watches by its
//! keys and checks every instruction index against them, so a transaction
//! sent with its static keys only is either refused or never matched. The
//! tap resolves each lookup from [`Tables`], a bounded cache of table
//! contents, and sends the keys in the order Solana loads them: static, then
//! every table's writable keys, then every table's read-only keys.
//!
//! The capture loop never waits on the network. A table it doesn't hold, or
//! holds too short (tables only grow), is asked of the node's RPC by a
//! fetcher thread, and the transaction that needed it is dropped, counted:
//! the validator's own copy still comes, and the next transaction through
//! the same table, usually milliseconds later, finds it.

use std::{
    collections::HashMap,
    io::{Read, Write},
    net::TcpStream,
    sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel},
    time::{Duration, Instant},
};

use crate::wire::{Lookup, Transaction};

/// Tables held at most: aggregators reuse a few hundred, so this is many
/// days of them. Past it the cache starts again, like the tap's signatures.
pub const TABLES_MAX: usize = 8_192;
/// Bytes before a table's first address (`AddressLookupTable`'s metadata).
pub const TABLE_META_BYTES: usize = 56;
/// Addresses one table holds at most (`LOOKUP_TABLE_MAX_ADDRESSES`).
pub const TABLE_ADDRESSES_MAX: usize = 256;
/// The program that owns every address lookup table.
pub const TABLE_PROGRAM: &str = "AddressLookupTab1e1111111111111111111111111";
/// Tables waiting to be asked at most: a burst of new ones beyond it is
/// asked again by the transactions that meet them next.
const ASK_QUEUE_MAX: usize = 1_024;
/// Tables one `getMultipleAccounts` asks for: the method's own limit.
const FETCH_BATCH_MAX: usize = 100;
/// How long before a table already asked for is asked again: one the node
/// doesn't hold, or still growing, shouldn't be asked on every transaction.
const ASK_AGAIN_AFTER: Duration = Duration::from_secs(2);
/// Answers waiting for the capture loop at most.
const ANSWER_QUEUE_MAX: usize = 64;
/// A request to the node, connect and whole exchange: it is on localhost.
const RPC_TIMEOUT: Duration = Duration::from_secs(2);
/// Bytes of one RPC answer read at most: 100 full tables in base64 are
/// about 1.2 MB.
const RPC_ANSWER_BYTES_MAX: u64 = 8 << 20;

type Address = [u8; 32];

/// A fetched table: its addresses, or `None` when the node holds no such
/// table.
type Answer = (Address, Option<Vec<Address>>);

/// The cache, and the line to its fetcher.
pub struct Tables {
    known: HashMap<Address, Vec<Address>>,
    asked: HashMap<Address, Instant>,
    asks: SyncSender<Address>,
    answers: Receiver<Vec<Answer>>,
}

impl Tables {
    /// A cache filled from the JSON-RPC node at `rpc` (`http://host:port`),
    /// by a fetcher thread it starts.
    pub fn start(rpc: &str) -> Result<Self, String> {
        let endpoint = Endpoint::parse(rpc)?;
        let (asks, asked) = sync_channel(ASK_QUEUE_MAX);
        let (answered, answers) = sync_channel(ANSWER_QUEUE_MAX);
        std::thread::Builder::new()
            .name("mtx-shredtap-tables".into())
            .spawn(move || fetch_loop(&endpoint, &asked, &answered))
            .map_err(|e| e.to_string())?;
        Ok(Self::with(asks, answers))
    }

    fn with(asks: SyncSender<Address>, answers: Receiver<Vec<Answer>>) -> Self {
        Self {
            known: HashMap::new(),
            asked: HashMap::new(),
            asks,
            answers,
        }
    }

    /// The keys `transaction` uses, static then loaded, or `None` when a
    /// table it needs isn't held yet (it is asked for). Never waits.
    pub fn resolve(&mut self, transaction: &Transaction) -> Option<Vec<Address>> {
        self.absorb();
        let loaded: usize = transaction
            .lookups
            .iter()
            .map(|lookup| lookup.writable.len() + lookup.readonly.len())
            .sum();
        let mut keys = Vec::with_capacity(transaction.keys.len() + loaded);
        keys.extend_from_slice(&transaction.keys);
        let mut missing = false;
        for lookup in &transaction.lookups {
            missing |= !self.holds(lookup);
        }
        if missing {
            for lookup in &transaction.lookups {
                if !self.holds(lookup) {
                    self.ask(lookup.table);
                }
            }
            return None;
        }
        for side in [Side::Writable, Side::Readonly] {
            for lookup in &transaction.lookups {
                let table = &self.known[&lookup.table];
                keys.extend(
                    side.of(lookup)
                        .iter()
                        .map(|&index| table[usize::from(index)]),
                );
            }
        }
        assert_eq!(
            keys.len(),
            transaction.keys.len() + loaded,
            "a key per index"
        );
        Some(keys)
    }

    /// Tables held now.
    pub fn len(&self) -> usize {
        self.known.len()
    }

    /// Whether no table is held.
    pub fn is_empty(&self) -> bool {
        self.known.is_empty()
    }

    /// Whether the cache holds `lookup`'s table with every index it names.
    fn holds(&self, lookup: &Lookup) -> bool {
        self.known.get(&lookup.table).is_some_and(|table| {
            lookup
                .writable
                .iter()
                .chain(&lookup.readonly)
                .all(|&index| usize::from(index) < table.len())
        })
    }

    fn ask(&mut self, table: Address) {
        let now = Instant::now();
        if self
            .asked
            .get(&table)
            .is_some_and(|at| now.duration_since(*at) < ASK_AGAIN_AFTER)
        {
            return;
        }
        match self.asks.try_send(table) {
            Ok(()) => {
                if self.asked.len() == TABLES_MAX {
                    self.asked.clear();
                }
                self.asked.insert(table, now);
            }
            // Full: the next transaction through it asks again. Gone: the
            // fetcher stopped, and lookups stay unresolved, counted.
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {}
        }
    }

    /// Take what the fetcher has answered.
    fn absorb(&mut self) {
        while let Ok(batch) = self.answers.try_recv() {
            for (table, addresses) in batch {
                let Some(addresses) = addresses else {
                    continue;
                };
                if self.known.len() == TABLES_MAX && !self.known.contains_key(&table) {
                    self.known.clear();
                }
                self.known.insert(table, addresses);
            }
        }
        assert!(self.known.len() <= TABLES_MAX);
    }
}

#[derive(Clone, Copy)]
enum Side {
    Writable,
    Readonly,
}

impl Side {
    fn of(self, lookup: &Lookup) -> &[u8] {
        match self {
            Self::Writable => &lookup.writable,
            Self::Readonly => &lookup.readonly,
        }
    }
}

/// The addresses in a lookup table account's `data`, or `None` if it isn't
/// one.
pub fn table_addresses(data: &[u8]) -> Option<Vec<Address>> {
    let addresses = data.get(TABLE_META_BYTES..)?;
    if addresses.len() % 32 != 0 || addresses.len() / 32 > TABLE_ADDRESSES_MAX {
        return None;
    }
    Some(
        addresses
            .chunks_exact(32)
            .map(|key| key.try_into().expect("32 bytes"))
            .collect(),
    )
}

/// The fetcher: asks in batches, until the cache is dropped.
fn fetch_loop(endpoint: &Endpoint, asked: &Receiver<Address>, answered: &SyncSender<Vec<Answer>>) {
    while let Ok(first) = asked.recv() {
        let mut batch = vec![first];
        while batch.len() < FETCH_BATCH_MAX {
            match asked.try_recv() {
                Ok(table) if !batch.contains(&table) => batch.push(table),
                Ok(_) => {}
                Err(_) => break,
            }
        }
        match fetch(endpoint, &batch) {
            Ok(answers) => {
                if answered.send(answers).is_err() {
                    return;
                }
            }
            Err(error) => eprintln!("mtx-shredtap: lookup tables: {error}"),
        }
    }
}

/// `tables` from the node, in order.
fn fetch(endpoint: &Endpoint, tables: &[Address]) -> Result<Vec<Answer>, String> {
    assert!(!tables.is_empty() && tables.len() <= FETCH_BATCH_MAX);
    let names: Vec<String> = tables.iter().map(base58).collect();
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "getMultipleAccounts",
        "params": [names, { "encoding": "base64", "commitment": "processed" }],
    })
    .to_string();
    let answer: serde_json::Value =
        serde_json::from_slice(&endpoint.post(&body)?).map_err(|e| e.to_string())?;
    let values = answer["result"]["value"]
        .as_array()
        .ok_or_else(|| format!("no accounts in the answer: {}", answer["error"]))?;
    if values.len() != tables.len() {
        return Err("an answer for each table asked".into());
    }
    Ok(tables
        .iter()
        .zip(values)
        .map(|(table, value)| (*table, addresses_of(value)))
        .collect())
}

/// A `getMultipleAccounts` value as a table's addresses: `None` for an
/// absent account, or one the table program doesn't own.
fn addresses_of(value: &serde_json::Value) -> Option<Vec<Address>> {
    use base64::Engine as _;
    if value["owner"].as_str() != Some(TABLE_PROGRAM) {
        return None;
    }
    let data = value["data"][0].as_str()?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .ok()?;
    table_addresses(&bytes)
}

/// A JSON-RPC node over plain HTTP, as a validator serves it locally.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Endpoint {
    host: String,
    port: u16,
}

impl Endpoint {
    fn parse(url: &str) -> Result<Self, String> {
        let rest = url
            .strip_prefix("http://")
            .ok_or("--rpc must be an http:// URL: a local node")?;
        let authority = rest.trim_end_matches('/');
        let (host, port) = authority
            .rsplit_once(':')
            .ok_or("--rpc must name its port")?;
        if host.is_empty() || authority.contains('/') {
            return Err("--rpc must be http://host:port".into());
        }
        let port = port.parse::<u16>().map_err(|e| e.to_string())?;
        Ok(Self {
            host: host.to_string(),
            port,
        })
    }

    /// The body of the node's answer to `body`. HTTP/1.0, so the answer is
    /// whole when the node closes, never chunked.
    fn post(&self, body: &str) -> Result<Vec<u8>, String> {
        use std::net::ToSocketAddrs as _;
        let address = (self.host.as_str(), self.port)
            .to_socket_addrs()
            .map_err(|e| e.to_string())?
            .next()
            .ok_or("the RPC host resolves to nothing")?;
        let mut stream =
            TcpStream::connect_timeout(&address, RPC_TIMEOUT).map_err(|e| e.to_string())?;
        stream
            .set_read_timeout(Some(RPC_TIMEOUT))
            .map_err(|e| e.to_string())?;
        stream
            .set_write_timeout(Some(RPC_TIMEOUT))
            .map_err(|e| e.to_string())?;
        let request = format!(
            "POST / HTTP/1.0\r\nHost: {}:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            self.host,
            self.port,
            body.len(),
            body
        );
        stream
            .write_all(request.as_bytes())
            .map_err(|e| e.to_string())?;
        let mut response = Vec::new();
        stream
            .take(RPC_ANSWER_BYTES_MAX)
            .read_to_end(&mut response)
            .map_err(|e| e.to_string())?;
        let split = response
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .ok_or("an answer without headers")?;
        let status = response.split(|&b| b == b'\n').next().unwrap_or_default();
        if !status.windows(5).any(|window| window == b" 200 ") {
            return Err(format!(
                "the node answered {}",
                String::from_utf8_lossy(status).trim()
            ));
        }
        Ok(response.split_off(split + 4))
    }
}

/// Bitcoin's base58 alphabet, as Solana writes addresses.
const BASE58: &[u8; 58] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

fn base58(bytes: &[u8; 32]) -> String {
    let mut digits: Vec<u8> = Vec::with_capacity(44);
    for &byte in bytes {
        let mut carry = u32::from(byte);
        for digit in digits.iter_mut() {
            carry += u32::from(*digit) << 8;
            *digit = (carry % 58) as u8;
            carry /= 58;
        }
        while carry > 0 {
            digits.push((carry % 58) as u8);
            carry /= 58;
        }
    }
    let zeros = bytes.iter().take_while(|&&b| b == 0).count();
    let mut out = String::with_capacity(zeros + digits.len());
    out.extend(std::iter::repeat_n('1', zeros));
    out.extend(
        digits
            .iter()
            .rev()
            .map(|&d| char::from(BASE58[usize::from(d)])),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transaction(keys: Vec<Address>, lookups: Vec<Lookup>) -> Transaction {
        Transaction {
            signature: [1; 64],
            keys,
            lookups,
            instructions: Vec::new(),
            message: 0..0,
            start: 0,
            end: 0,
        }
    }

    /// A cache with no fetcher, its asks and answers in the test's hands.
    fn offline() -> (Tables, Receiver<Address>, SyncSender<Vec<Answer>>) {
        let (asks, asked) = sync_channel(ASK_QUEUE_MAX);
        let (answered, answers) = sync_channel(ANSWER_QUEUE_MAX);
        (Tables::with(asks, answers), asked, answered)
    }

    fn keys(first: u8, n: u8) -> Vec<Address> {
        (first..first + n).map(|k| [k; 32]).collect()
    }

    /// Solana's order: static keys, every table's writable keys in table
    /// order, then every table's read-only keys.
    #[test]
    fn keys_come_static_then_writable_then_readonly() {
        let (mut tables, asked, answered) = offline();
        let (a, b) = ([0xA; 32], [0xB; 32]);
        let tx = transaction(
            keys(1, 2),
            vec![
                Lookup {
                    table: a,
                    writable: vec![2],
                    readonly: vec![0],
                },
                Lookup {
                    table: b,
                    writable: vec![1],
                    readonly: vec![3, 0],
                },
            ],
        );
        assert_eq!(tables.resolve(&tx), None, "nothing held yet");
        let mut asks: Vec<Address> = asked.try_iter().collect();
        asks.sort_unstable();
        assert_eq!(asks, vec![a, b], "each missing table asked once");
        answered
            .send(vec![(a, Some(keys(10, 3))), (b, Some(keys(20, 4)))])
            .unwrap();
        let resolved = tables.resolve(&tx).expect("both held");
        let expected: Vec<Address> = [
            [1; 32], [2; 32], // static
            [12; 32], [21; 32], // writable: a[2], b[1]
            [10; 32], [23; 32], [20; 32], // read-only: a[0], b[3], b[0]
        ]
        .to_vec();
        assert_eq!(resolved, expected);
        assert_eq!(tables.len(), 2);
    }

    /// A table too short for an index, or one the node doesn't hold, leaves
    /// the transaction unresolved; a short one is asked again later, not on
    /// every transaction.
    #[test]
    fn a_missing_or_short_table_leaves_it_unresolved() {
        let (mut tables, asked, answered) = offline();
        let table = [0xC; 32];
        let tx = transaction(
            keys(1, 1),
            vec![Lookup {
                table,
                writable: vec![5],
                readonly: vec![],
            }],
        );
        assert_eq!(tables.resolve(&tx), None);
        assert_eq!(asked.try_iter().count(), 1);
        answered.send(vec![(table, Some(keys(30, 5)))]).unwrap();
        assert_eq!(tables.resolve(&tx), None, "index 5 of 5 addresses");
        assert_eq!(
            asked.try_iter().count(),
            0,
            "asked again only after a while"
        );
        let gone = [0xD; 32];
        answered.send(vec![(gone, None)]).unwrap();
        let tx = transaction(
            keys(1, 1),
            vec![Lookup {
                table: gone,
                writable: vec![],
                readonly: vec![0],
            }],
        );
        assert_eq!(tables.resolve(&tx), None, "the node holds no such table");
    }

    #[test]
    fn a_table_account_reads_its_addresses_after_the_metadata() {
        let mut data = vec![0u8; TABLE_META_BYTES];
        data.extend([7u8; 32]);
        data.extend([8u8; 32]);
        assert_eq!(table_addresses(&data), Some(vec![[7; 32], [8; 32]]));
        assert_eq!(
            table_addresses(&data[..TABLE_META_BYTES + 31]),
            None,
            "a partial address"
        );
        assert_eq!(
            table_addresses(&data[..10]),
            None,
            "shorter than its metadata"
        );
        let mut full = vec![0u8; TABLE_META_BYTES + 32 * (TABLE_ADDRESSES_MAX + 1)];
        assert_eq!(table_addresses(&full), None, "past the table limit");
        full.truncate(TABLE_META_BYTES + 32 * TABLE_ADDRESSES_MAX);
        assert_eq!(
            table_addresses(&full).map(|a| a.len()),
            Some(TABLE_ADDRESSES_MAX)
        );
    }

    #[test]
    fn an_answer_is_a_table_only_if_the_table_program_owns_it() {
        use base64::Engine as _;
        let mut data = vec![0u8; TABLE_META_BYTES];
        data.extend([9u8; 32]);
        let encoded = base64::engine::general_purpose::STANDARD.encode(&data);
        let value =
            |owner: &str| serde_json::json!({ "owner": owner, "data": [encoded, "base64"] });
        assert_eq!(addresses_of(&value(TABLE_PROGRAM)), Some(vec![[9; 32]]));
        assert_eq!(
            addresses_of(&value("11111111111111111111111111111111")),
            None
        );
        assert_eq!(
            addresses_of(&serde_json::Value::Null),
            None,
            "an absent account"
        );
    }

    /// The reverse of [`base58`], for the round trip.
    fn decoded(text: &str) -> Address {
        let mut bytes = [0u8; 32];
        for c in text.bytes() {
            let mut carry = BASE58.iter().position(|&a| a == c).unwrap() as u32;
            for byte in bytes.iter_mut().rev() {
                carry += u32::from(*byte) * 58;
                *byte = (carry & 0xFF) as u8;
                carry >>= 8;
            }
            assert_eq!(carry, 0, "fits 32 bytes");
        }
        bytes
    }

    #[test]
    fn base58_writes_addresses_as_solana_does() {
        assert_eq!(base58(&[0; 32]), "11111111111111111111111111111111");
        for text in ["TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA", TABLE_PROGRAM] {
            assert_eq!(base58(&decoded(text)), text);
        }
    }

    #[test]
    fn only_a_local_http_endpoint_is_taken() {
        assert_eq!(
            Endpoint::parse("http://127.0.0.1:8899").unwrap(),
            Endpoint {
                host: "127.0.0.1".into(),
                port: 8899
            }
        );
        assert!(Endpoint::parse("http://127.0.0.1:8899/").is_ok());
        assert!(Endpoint::parse("https://api.mainnet-beta.solana.com").is_err());
        assert!(Endpoint::parse("http://127.0.0.1").is_err(), "no port");
        assert!(
            Endpoint::parse("http://127.0.0.1:8899/rpc").is_err(),
            "a path"
        );
    }
}
