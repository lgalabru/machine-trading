//! The host of a strategy built as a WebAssembly component
//! (`docs/adr/0003-strategy-lifecycle.md`): a `bot.wasm` is a component of the
//! `mtx:strategy` world (`crates/addons/kit/wit`), which a host calls instead of
//! starting a process. The grader is one host; the runtime that trades on
//! mainnet (`docs/adr/0003-strategy-lifecycle.md`) is the other.
//!
//! The component gets no files, no environment and no network. Its WASI
//! clocks are fixed and its randomness is seeded, so a step's result depends
//! only on what the host hands it and what `rpc` reads ([`Reads`]): in a
//! grade, the paused chain. Each call runs on a fuel budget, and the session on another:
//! a strategy that runs out of either traps, and Wasmtime won't enter it
//! again, so it plays no more of the session. Its memory is capped. A
//! component that doesn't load plays the session without trading.
//!
//! A component is built on `mtx:strategy@0.6.0` (`wit/strategy.wit`), or on
//! 0.5.0 (`wit/0.5.0/strategy.wit`), 0.4.0 (`wit/0.4.0/strategy.wit`), 0.3.0
//! (`wit/0.3.0/strategy.wit`), 0.2.0 or 0.1.0 (`wit/0.2.0/strategy.wit`,
//! `wit/0.1.0/strategy.wit`). All
//! play the same way: the grader reads the market into `mtx_kit::Market`,
//! hands each version its own view of it, and plans every version's sheet
//! with `mtx_kit::plan_sheet`. A 0.2.0 sheet is a 0.3.0 sheet without atomic
//! groups, flash loans or price pushes; a 0.1.0 sheet is one whose lines say
//! nothing beyond their intent.

use std::{
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use mtx_kit::{Intent, LineOptions};
use rand::SeedableRng;
use wasmtime::{
    Config, Engine, ResourceLimiter, Store, StoreLimits, StoreLimitsBuilder,
    component::{Component, HasSelf, Linker, ResourceTable},
};
use wasmtime_wasi::{
    HostMonotonicClock, HostWallClock, WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView,
};

use crate::Error;

/// `mtx:strategy@0.6.0`, the kit's.
pub mod v6 {
    wasmtime::component::bindgen!({
        world: "strategy",
        path: "../addons/kit/wit/strategy.wit",
        imports: { default: async },
        exports: { default: async },
    });
}

/// `mtx:strategy@0.5.0`, before account reads as bytes.
pub mod v5 {
    wasmtime::component::bindgen!({
        world: "strategy",
        path: "../addons/kit/wit/0.5.0/strategy.wit",
        imports: { default: async },
        exports: { default: async },
    });
}

/// `mtx:strategy@0.4.0`, before pending intents.
pub mod v4 {
    wasmtime::component::bindgen!({
        world: "strategy",
        path: "../addons/kit/wit/0.4.0/strategy.wit",
        imports: { default: async },
        exports: { default: async },
    });
}

/// `mtx:strategy@0.3.0`, before routed cycle intents.
pub mod v3 {
    wasmtime::component::bindgen!({
        world: "strategy",
        path: "../addons/kit/wit/0.3.0/strategy.wit",
        imports: { default: async },
        exports: { default: async },
    });
}

/// `mtx:strategy@0.2.0`, which the tasks released before 0.3.0 build on.
pub mod v2 {
    wasmtime::component::bindgen!({
        world: "strategy",
        path: "../addons/kit/wit/0.2.0/strategy.wit",
        imports: { default: async },
        exports: { default: async },
    });
}

/// `mtx:strategy@0.1.0`, which the tasks released before 0.2.0 build on.
pub mod v1 {
    wasmtime::component::bindgen!({
        world: "strategy",
        path: "../addons/kit/wit/0.1.0/strategy.wit",
        imports: { default: async },
        exports: { default: async },
    });
}

/// The file a bot directory holds when its bot is a component.
pub const BOT_WASM: &str = "bot.wasm";

/// Fuel for one call to `start`, `step` or `end`: Wasmtime spends about one
/// unit per instruction.
pub const FUEL_PER_CALL: u64 = 10_000_000_000;

/// Fuel for a session, per step: a session may spend `steps + 2` times this
/// in all, whatever it spends in each call. About 0.1 s of strategy a step
/// on an M-series core (20 billion units a second), against the 75 million
/// the funding-carry reference spends, the most of the references.
pub const FUEL_PER_STEP: u64 = 2_000_000_000;

/// The most linear memory a strategy may grow to, in bytes, all of its
/// memories together.
pub const MEMORY_BYTES: usize = 1 << 30;

/// The most linear memories, and core instances, one component may hold. A
/// component built from Rust has one memory and about four instances (the
/// module, the WASI adapter and the glue between them); this leaves room
/// for a few more modules, not for a swarm.
const MEMORIES: usize = 8;
const INSTANCES: usize = 32;

/// The most tables, and table elements in all, a component may hold.
const TABLES: usize = 16;
const TABLE_ELEMENTS: usize = 1 << 20;

/// Limits on what a strategy's store may hold: `MEMORY_BYTES` across all of
/// its memories (Wasmtime's own limit is per memory), and a count of each
/// kind of thing that takes space.
struct Limits {
    inner: StoreLimits,
    memory: usize,
}

impl Limits {
    fn new() -> Self {
        Self {
            inner: StoreLimitsBuilder::new()
                .memory_size(MEMORY_BYTES)
                .memories(MEMORIES)
                .instances(INSTANCES)
                .tables(TABLES)
                .table_elements(TABLE_ELEMENTS)
                .trap_on_grow_failure(true)
                .build(),
            memory: 0,
        }
    }
}

impl ResourceLimiter for Limits {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        let total = self.memory.saturating_add(desired.saturating_sub(current));
        if total > MEMORY_BYTES || !self.inner.memory_growing(current, desired, maximum)? {
            return Ok(false);
        }
        self.memory = total;
        Ok(true)
    }

    fn memory_grow_failed(&mut self, error: wasmtime::Error) -> wasmtime::Result<()> {
        self.inner.memory_grow_failed(error)
    }

    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        self.inner.table_growing(current, desired, maximum)
    }

    fn table_grow_failed(&mut self, error: wasmtime::Error) -> wasmtime::Result<()> {
        self.inner.table_grow_failed(error)
    }

    fn instances(&self) -> usize {
        self.inner.instances()
    }

    fn tables(&self) -> usize {
        self.inner.tables()
    }

    fn memories(&self) -> usize {
        self.inner.memories()
    }
}

/// The most `rpc` calls one step may make, and the most `send` calls.
const RPC_CALLS_PER_STEP: u32 = 256;

/// How many of a step's raw transactions the host keeps to show.
const RAW_SENDS_KEPT: usize = 4;

/// RPC methods a strategy may call: the kit's list, which `mtx_kit::rpc`
/// checks on its side too.
use mtx_kit::RPC_METHODS;

/// The bot directory's component, if it has one.
pub fn component_in(bot_dir: &Path) -> Option<PathBuf> {
    let path = bot_dir.join(BOT_WASM);
    path.is_file().then_some(path)
}

/// The most a strategy may print in one call, in bytes: past it, output is
/// dropped (and a note says so), so printing can't exhaust memory or fail.
pub const PRINTED_BYTES_PER_CALL: usize = 1 << 20;

/// What a strategy writes during a call, in order: its standard output and
/// error (`println!`, `eprintln!`) and `mtx_kit::log`'s lines. The host
/// drains it after each call into the session's log.
#[derive(Clone, Default)]
struct Printed(std::sync::Arc<std::sync::Mutex<PrintedBuffer>>);

#[derive(Default)]
struct PrintedBuffer {
    bytes: Vec<u8>,
    dropped: bool,
}

impl Printed {
    fn write(&self, bytes: &[u8]) {
        let mut buffer = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let room = PRINTED_BYTES_PER_CALL.saturating_sub(buffer.bytes.len());
        if bytes.len() > room {
            buffer.dropped = true;
        }
        buffer
            .bytes
            .extend_from_slice(&bytes[..bytes.len().min(room)]);
    }

    /// The lines written since the last call, and a note if some were dropped.
    fn take(&self) -> Vec<String> {
        let mut buffer = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let text = String::from_utf8_lossy(&buffer.bytes).into_owned();
        let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
        if std::mem::take(&mut buffer.dropped) {
            lines.push(format!(
                "(output past {PRINTED_BYTES_PER_CALL} bytes in one call was dropped)"
            ));
        }
        buffer.bytes.clear();
        lines
    }
}

impl wasmtime_wasi::cli::IsTerminal for Printed {
    fn is_terminal(&self) -> bool {
        false
    }
}

impl wasmtime_wasi::cli::StdoutStream for Printed {
    fn async_stream(&self) -> Box<dyn tokio::io::AsyncWrite + Send + Sync> {
        Box::new(self.clone())
    }
}

impl tokio::io::AsyncWrite for Printed {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        self.write(buf);
        std::task::Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

/// What answers a strategy's `rpc` import: a read-only JSON-RPC call
/// against the chain the strategy trades on. The host has already checked
/// `method` against [`RPC_METHODS`] and counted the call.
#[async_trait::async_trait]
pub trait Reads: Send {
    /// The call's `result`, or the node's error as text.
    async fn rpc(
        &mut self,
        method: &str,
        params: serde_json::Value,
    ) -> std::result::Result<serde_json::Value, String>;

    /// What answers a strategy's `accounts` import: the accounts at `keys`
    /// (1 to [`mtx_kit::ACCOUNT_READS_MAX`]), all from one bank at
    /// `processed`, none older than `min_context_slot` (0: any), in order.
    /// `read_at[i]` is the bank the strategy last read `keys[i]` at (0:
    /// never); an account not written since may be answered
    /// [`mtx_kit::AccountRead::Unchanged`]. The host has already checked the
    /// bounds and counted the call.
    ///
    /// A source that can't tell when an account was last written answers
    /// each whole: this default reads them through [`Reads::rpc`] as
    /// `getMultipleAccounts`, and never answers `Unchanged`.
    async fn accounts(
        &mut self,
        keys: &[solana_pubkey::Pubkey],
        _read_at: &[u64],
        min_context_slot: u64,
    ) -> std::result::Result<mtx_kit::AccountReads, String> {
        assert!(
            !keys.is_empty() && keys.len() <= mtx_kit::ACCOUNT_READS_MAX,
            "the host bounds an account read"
        );
        let names: Vec<String> = keys.iter().map(ToString::to_string).collect();
        let mut config = serde_json::json!({ "encoding": "base64", "commitment": "processed" });
        if min_context_slot > 0 {
            config["minContextSlot"] = serde_json::json!(min_context_slot);
        }
        let answer = self
            .rpc("getMultipleAccounts", serde_json::json!([names, config]))
            .await?;
        mtx_kit::account_reads_of(&answer, keys.len())
    }
}

/// [`Reads`] from a JSON-RPC endpoint over HTTP: a grade's guarded surfnet.
pub struct HttpReads {
    url: String,
    http: reqwest::Client,
}

impl HttpReads {
    pub fn new(url: &str) -> Self {
        Self {
            url: url.to_string(),
            http: reqwest::Client::new(),
        }
    }

    pub fn boxed(url: &str) -> Box<dyn Reads> {
        Box::new(Self::new(url))
    }
}

#[async_trait::async_trait]
impl Reads for HttpReads {
    async fn rpc(
        &mut self,
        method: &str,
        params: serde_json::Value,
    ) -> std::result::Result<serde_json::Value, String> {
        if matches!(
            method,
            "mtxInventoryPosition" | "mtxStrategyContext" | "mtxRoundtripCost"
        ) {
            return Err("inventory position reads require a scoped live inventory host".into());
        }
        let body =
            serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let response = self
            .http
            .post(&self.url)
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .map_err(|e| e.to_string())?
            .text()
            .await
            .map_err(|e| e.to_string())?;
        let mut answer: serde_json::Value = serde_json::from_str(&response)
            .map_err(|e| format!("the node's answer is not JSON: {e}"))?;
        match answer.get("error") {
            Some(error) if !error.is_null() => Err(error.to_string()),
            _ => Ok(answer["result"].take()),
        }
    }
}

/// What takes a strategy's `send` import: a raw transaction the host audits
/// and signs. The host has already counted the call and checked that the
/// transaction is well formed ([`mtx_kit::RawTransaction::check`]).
pub trait RawSend: Send + 'static {
    fn take(
        &mut self,
        tx: mtx_kit::RawTransaction,
    ) -> impl Future<Output = std::result::Result<mtx_kit::RawReceipt, String>> + Send;
}

/// The raw sender of a host that takes no raw sends: no value of it exists,
/// so every `send` is refused as off.
pub enum NoRawSends {}

impl RawSend for NoRawSends {
    async fn take(
        &mut self,
        _tx: mtx_kit::RawTransaction,
    ) -> std::result::Result<mtx_kit::RawReceipt, String> {
        match *self {}
    }
}

/// What the strategy's host side holds.
struct Host<R: RawSend> {
    wasi: WasiCtx,
    table: ResourceTable,
    log: Box<dyn Write + Send>,
    printed: Printed,
    reads: Box<dyn Reads>,
    rpc_calls: u32,
    /// The step's `send` calls, and the first few transactions they asked
    /// for, as the kit has them: what a test or the debug view shows.
    raw_calls: u32,
    raw_sends: Vec<mtx_kit::RawTransaction>,
    /// What takes the raw sends, in a session that enables them.
    raw: Option<R>,
    limits: Limits,
}

impl<R: RawSend> WasiView for Host<R> {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl<R: RawSend> Host<R> {
    fn log(&mut self, line: String) {
        self.printed.write(format!("{line}\n").as_bytes());
    }

    async fn rpc(&mut self, method: String, params: String) -> std::result::Result<String, String> {
        if !RPC_METHODS.contains(&method.as_str()) {
            return Err(format!("{method} is not a read a strategy may make"));
        }
        self.rpc_calls += 1;
        if self.rpc_calls > RPC_CALLS_PER_STEP {
            return Err(format!(
                "more than {RPC_CALLS_PER_STEP} rpc calls this step"
            ));
        }
        let params: serde_json::Value =
            serde_json::from_str(&params).map_err(|e| format!("params are not JSON: {e}"))?;
        let result = self.reads.rpc(&method, params).await?;
        Ok(result.to_string())
    }

    /// An `accounts` call (`mtx:strategy@0.6.0`): counted as an `rpc` call,
    /// bounded, and answered by [`Reads::accounts`].
    async fn accounts(
        &mut self,
        addresses: Vec<Vec<u8>>,
        read_at: Vec<u64>,
    ) -> std::result::Result<mtx_kit::AccountReads, String> {
        self.rpc_calls += 1;
        if self.rpc_calls > RPC_CALLS_PER_STEP {
            return Err(format!(
                "more than {RPC_CALLS_PER_STEP} rpc calls this step"
            ));
        }
        if addresses.is_empty() || addresses.len() > mtx_kit::ACCOUNT_READS_MAX {
            return Err(format!(
                "an account read names 1 to {} accounts",
                mtx_kit::ACCOUNT_READS_MAX
            ));
        }
        if read_at.len() != addresses.len() {
            return Err("an account read has one read slot an address".into());
        }
        let keys = addresses
            .iter()
            .map(|address| {
                <[u8; 32]>::try_from(address.as_slice()).map(solana_pubkey::Pubkey::new_from_array)
            })
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|_| "an account address is 32 bytes")?;
        let reads = self.reads.accounts(&keys, &read_at, 0).await?;
        reads.check(&read_at)?;
        assert_eq!(reads.accounts.len(), keys.len(), "one answer an address");
        Ok(reads)
    }
}

impl<R: RawSend> Host<R> {
    /// A raw send ([`RawSend`]), as the kit has it: a malformed transaction
    /// is refused for what is wrong with it; any other, in a session
    /// without raw sends, because they are off.
    async fn send(
        &mut self,
        tx: mtx_kit::RawTransaction,
    ) -> std::result::Result<mtx_kit::RawReceipt, String> {
        self.raw_calls += 1;
        if self.raw_calls > RPC_CALLS_PER_STEP {
            return Err(format!("more than {RPC_CALLS_PER_STEP} sends this step"));
        }
        let checked = tx.check();
        if self.raw_sends.len() < RAW_SENDS_KEPT {
            self.raw_sends.push(tx.clone());
        }
        checked?;
        let Some(raw) = self.raw.as_mut() else {
            return Err("raw sends aren't enabled in this session".into());
        };
        raw.take(tx).await
    }
}

impl<R: RawSend> v6::mtx::strategy::types::Host for Host<R> {}

impl<R: RawSend> v6::StrategyImports for Host<R> {
    async fn log(&mut self, line: String) {
        Host::log(self, line)
    }

    async fn rpc(&mut self, method: String, params: String) -> std::result::Result<String, String> {
        Host::rpc(self, method, params).await
    }

    async fn accounts(
        &mut self,
        addresses: Vec<Vec<u8>>,
        read_at: Vec<u64>,
    ) -> std::result::Result<v6::mtx::strategy::types::AccountSnapshot, String> {
        let reads = Host::accounts(self, addresses, read_at).await?;
        Ok(wit6::account_snapshot(reads))
    }

    async fn send(
        &mut self,
        tx: v6::mtx::strategy::types::RawTransaction,
    ) -> std::result::Result<v6::mtx::strategy::types::RawReceipt, String> {
        let receipt = Host::send(self, wit6::raw_transaction(tx)).await?;
        Ok(v6::mtx::strategy::types::RawReceipt {
            id: receipt.id,
            fresh_signers: receipt.fresh_signers,
        })
    }
}

impl<R: RawSend> v5::mtx::strategy::types::Host for Host<R> {}

impl<R: RawSend> v5::StrategyImports for Host<R> {
    async fn log(&mut self, line: String) {
        Host::log(self, line)
    }

    async fn rpc(&mut self, method: String, params: String) -> std::result::Result<String, String> {
        Host::rpc(self, method, params).await
    }

    async fn send(
        &mut self,
        tx: v5::mtx::strategy::types::RawTransaction,
    ) -> std::result::Result<v5::mtx::strategy::types::RawReceipt, String> {
        let receipt = Host::send(self, wit5::raw_transaction(tx)).await?;
        Ok(v5::mtx::strategy::types::RawReceipt {
            id: receipt.id,
            fresh_signers: receipt.fresh_signers,
        })
    }
}

impl<R: RawSend> v4::mtx::strategy::types::Host for Host<R> {}

impl<R: RawSend> v4::StrategyImports for Host<R> {
    async fn log(&mut self, line: String) {
        Host::log(self, line)
    }

    async fn rpc(&mut self, method: String, params: String) -> std::result::Result<String, String> {
        Host::rpc(self, method, params).await
    }

    async fn send(
        &mut self,
        tx: v4::mtx::strategy::types::RawTransaction,
    ) -> std::result::Result<v4::mtx::strategy::types::RawReceipt, String> {
        let receipt = Host::send(self, wit4::raw_transaction(tx)).await?;
        Ok(v4::mtx::strategy::types::RawReceipt {
            id: receipt.id,
            fresh_signers: receipt.fresh_signers,
        })
    }
}

impl<R: RawSend> v3::mtx::strategy::types::Host for Host<R> {}

impl<R: RawSend> v3::StrategyImports for Host<R> {
    async fn log(&mut self, line: String) {
        Host::log(self, line)
    }

    async fn rpc(&mut self, method: String, params: String) -> std::result::Result<String, String> {
        Host::rpc(self, method, params).await
    }

    async fn send(
        &mut self,
        tx: v3::mtx::strategy::types::RawTransaction,
    ) -> std::result::Result<v3::mtx::strategy::types::RawReceipt, String> {
        let receipt = Host::send(self, wit3::raw_transaction(tx)).await?;
        Ok(v3::mtx::strategy::types::RawReceipt {
            id: receipt.id,
            fresh_signers: receipt.fresh_signers,
        })
    }
}

impl<R: RawSend> v2::mtx::strategy::types::Host for Host<R> {}

impl<R: RawSend> v2::StrategyImports for Host<R> {
    async fn log(&mut self, line: String) {
        Host::log(self, line)
    }

    async fn rpc(&mut self, method: String, params: String) -> std::result::Result<String, String> {
        Host::rpc(self, method, params).await
    }

    async fn send(
        &mut self,
        tx: v2::mtx::strategy::types::RawTransaction,
    ) -> std::result::Result<v2::mtx::strategy::types::RawReceipt, String> {
        let receipt = Host::send(self, wit2::raw_transaction(tx)).await?;
        Ok(v2::mtx::strategy::types::RawReceipt {
            id: receipt.id,
            fresh_signers: receipt.fresh_signers,
        })
    }
}

impl<R: RawSend> v1::mtx::strategy::types::Host for Host<R> {}

impl<R: RawSend> v1::StrategyImports for Host<R> {
    async fn log(&mut self, line: String) {
        Host::log(self, line)
    }

    async fn rpc(&mut self, method: String, params: String) -> std::result::Result<String, String> {
        Host::rpc(self, method, params).await
    }
}

/// A clock that never moves: a strategy can't measure time, so its result
/// can't depend on how fast the machine is.
struct Stopped;

impl HostWallClock for Stopped {
    fn resolution(&self) -> Duration {
        Duration::from_secs(1)
    }

    fn now(&self) -> Duration {
        Duration::ZERO
    }
}

impl HostMonotonicClock for Stopped {
    fn resolution(&self) -> u64 {
        1_000_000_000
    }

    fn now(&self) -> u64 {
        0
    }
}

/// What one call to the strategy came to.
#[derive(Debug)]
pub enum Outcome<T> {
    /// It returned.
    Done(T),
    /// It returned an error of its own.
    Failed(String),
    /// It trapped: a panic, or out of fuel.
    Trapped(String),
}

/// The world a component was built on, and its instance.
enum Bindings {
    V6(v6::Strategy),
    V5(v5::Strategy),
    V4(v4::Strategy),
    V3(v3::Strategy),
    V2(v2::Strategy),
    V1(v1::Strategy),
}

/// A component checked against a world, not yet instantiated.
enum Pre<R: RawSend> {
    V6(v6::StrategyPre<Host<R>>),
    V5(v5::StrategyPre<Host<R>>),
    V4(v4::StrategyPre<Host<R>>),
    V3(v3::StrategyPre<Host<R>>),
    V2(v2::StrategyPre<Host<R>>),
    V1(v1::StrategyPre<Host<R>>),
}

impl<R: RawSend> Pre<R> {
    /// Which world `component` was built on: the newest whose imports and
    /// exports type-check, before any of its code runs. A component that
    /// fits none is refused with the newest world's reason.
    fn of(engine: &Engine, component: &Component) -> wasmtime::Result<Self> {
        let linker = |add: fn(&mut Linker<Host<R>>) -> wasmtime::Result<()>| {
            let mut linker: Linker<Host<R>> = Linker::new(engine);
            wasmtime_wasi::p2::add_to_linker_async(&mut linker)?;
            add(&mut linker)?;
            Ok::<_, wasmtime::Error>(linker)
        };
        let newest = linker(|l| v6::Strategy::add_to_linker::<_, HasSelf<_>>(l, |host| host))?
            .instantiate_pre(component)
            .and_then(v6::StrategyPre::new);
        // 0.6.0 adds an import and no type: a 0.5.0 component fits its
        // world too. One that doesn't import `accounts` is hosted as 0.5.0,
        // which is the same to it, and says what it was built on.
        let imports_accounts = component
            .component_type()
            .imports(engine)
            .any(|(name, _)| name == "accounts");
        let newest_error = match newest {
            Ok(v6) if imports_accounts => return Ok(Pre::V6(v6)),
            Ok(_) => wasmtime::Error::msg("no `accounts` import: not a 0.6.0 component"),
            Err(error) => error,
        };
        let v5 = linker(|l| v5::Strategy::add_to_linker::<_, HasSelf<_>>(l, |host| host))?
            .instantiate_pre(component)
            .and_then(v5::StrategyPre::new);
        if let Ok(v5) = v5 {
            return Ok(Pre::V5(v5));
        }
        let v4 = linker(|l| v4::Strategy::add_to_linker::<_, HasSelf<_>>(l, |host| host))?
            .instantiate_pre(component)
            .and_then(v4::StrategyPre::new);
        if let Ok(v4) = v4 {
            return Ok(Pre::V4(v4));
        }
        let v3 = linker(|l| v3::Strategy::add_to_linker::<_, HasSelf<_>>(l, |host| host))?
            .instantiate_pre(component)
            .and_then(v3::StrategyPre::new);
        if let Ok(v3) = v3 {
            return Ok(Pre::V3(v3));
        }
        let v2 = linker(|l| v2::Strategy::add_to_linker::<_, HasSelf<_>>(l, |host| host))?
            .instantiate_pre(component)
            .and_then(v2::StrategyPre::new);
        if let Ok(v2) = v2 {
            return Ok(Pre::V2(v2));
        }
        let v1 = linker(|l| v1::Strategy::add_to_linker::<_, HasSelf<_>>(l, |host| host))?
            .instantiate_pre(component)
            .and_then(v1::StrategyPre::new);
        match v1 {
            Ok(v1) => Ok(Pre::V1(v1)),
            Err(_) => Err(newest_error),
        }
    }
}

/// A strategy component, instantiated for one session.
pub struct WasmStrategy<R: RawSend = NoRawSends> {
    store: Store<Host<R>>,
    strategy: Bindings,
    /// A wall deadline for each call, and the engine whose epoch a timer
    /// moves past it ([`WasmStrategy::load`]'s `deadline`).
    deadline: Option<(std::time::Duration, Engine)>,
    /// The session's fuel left, what the call in progress was given, what
    /// the session has spent, and the most one call spent.
    fuel_left: u64,
    fuel_given: u64,
    pub fuel_used: u64,
    pub fuel_max_call: u64,
    last_call_fuel: u64,
    last_printed: Vec<String>,
}

impl<R: RawSend> WasmStrategy<R> {
    /// Instantiates the component at `path`, of either world. `reads`
    /// answers its `rpc` calls, its log lines go to `log`, `seed` seeds its
    /// randomness, and `session_fuel` is all it may spend.
    pub async fn load(
        path: &Path,
        reads: Box<dyn Reads>,
        log: Box<dyn Write + Send>,
        seed: u64,
        session_fuel: u64,
        deadline: Option<std::time::Duration>,
    ) -> crate::Result<Self> {
        let wasm_error = |e: wasmtime::Error| Error::Wasm(format!("{}: {e:#}", path.display()));
        let mut config = Config::new();
        config.consume_fuel(true);
        // A wall deadline interrupts a call at its next loop or function
        // entry once a timer moves the engine's epoch: fuel bounds the work,
        // the deadline bounds the time, for a host where a slow step costs
        // the market (the live runtime). Off, nothing changes.
        config.epoch_interruption(deadline.is_some());
        config.wasm_multi_memory(false);
        // Code for speed: a component compiles once and steps thousands of
        // times.
        config.cranelift_opt_level(wasmtime::OptLevel::Speed);
        // Compiled code is kept on disk, keyed by these settings and the
        // component's bytes: a strategy restarted, re-added or given a new
        // mandate loads in milliseconds rather than compiling again. Each
        // load has its own engine (a deadline moves its engine's epoch),
        // so the cache is shared across engines.
        config.cache(code_cache());
        let engine = Engine::new(&config).map_err(wasm_error)?;
        let compiling = std::time::Instant::now();
        let component = Component::from_file(&engine, path).map_err(wasm_error)?;
        tracing::info!(
            component = %path.display(),
            ms = compiling.elapsed().as_millis() as u64,
            "a strategy component compiled, or loaded from the code cache"
        );
        let pre = Pre::of(&engine, &component).map_err(wasm_error)?;
        let printed = Printed::default();
        let wasi = WasiCtxBuilder::new()
            .stdout(printed.clone())
            .stderr(printed.clone())
            .wall_clock(Stopped)
            .monotonic_clock(Stopped)
            .secure_random(rand::rngs::StdRng::seed_from_u64(seed))
            .insecure_random(rand::rngs::StdRng::seed_from_u64(seed.rotate_left(32)))
            .insecure_random_seed(u128::from(seed))
            .allow_tcp(false)
            .allow_udp(false)
            .allow_ip_name_lookup(false)
            .build();
        let host = Host {
            wasi,
            table: ResourceTable::new(),
            log,
            printed,
            reads,
            rpc_calls: 0,
            raw_calls: 0,
            raw_sends: Vec::new(),
            raw: None,
            limits: Limits::new(),
        };
        let mut store = Store::new(&engine, host);
        store.limiter(|host| &mut host.limits);
        if deadline.is_some() {
            // Instantiating runs under no deadline: one epoch never passes
            // until a call's timer moves it.
            store.set_epoch_deadline(1);
            store.epoch_deadline_trap();
        }
        // Instantiating runs no strategy code worth metering apart: it comes
        // out of the session's fuel like a call.
        let mut this_fuel = session_fuel.min(FUEL_PER_CALL);
        store.set_fuel(this_fuel).map_err(wasm_error)?;
        let strategy = match pre {
            Pre::V6(v6) => {
                Bindings::V6(v6.instantiate_async(&mut store).await.map_err(wasm_error)?)
            }
            Pre::V5(v5) => {
                Bindings::V5(v5.instantiate_async(&mut store).await.map_err(wasm_error)?)
            }
            Pre::V4(v4) => {
                Bindings::V4(v4.instantiate_async(&mut store).await.map_err(wasm_error)?)
            }
            Pre::V3(v3) => {
                Bindings::V3(v3.instantiate_async(&mut store).await.map_err(wasm_error)?)
            }
            Pre::V2(v2) => {
                Bindings::V2(v2.instantiate_async(&mut store).await.map_err(wasm_error)?)
            }
            Pre::V1(v1) => {
                Bindings::V1(v1.instantiate_async(&mut store).await.map_err(wasm_error)?)
            }
        };
        let used = this_fuel - store.get_fuel().unwrap_or(0);
        this_fuel = session_fuel.saturating_sub(used);
        Ok(Self {
            deadline: deadline.map(|deadline| (deadline, store.engine().clone())),
            store,
            strategy,
            fuel_left: this_fuel,
            fuel_given: 0,
            fuel_used: used,
            fuel_max_call: used,
            last_call_fuel: used,
            last_printed: Vec::new(),
        })
    }

    /// The world the component was built on, from `0.1.0` through `0.6.0`.
    pub fn interface(&self) -> &'static str {
        match self.strategy {
            Bindings::V6(_) => "0.6.0",
            Bindings::V5(_) => "0.5.0",
            Bindings::V4(_) => "0.4.0",
            Bindings::V3(_) => "0.3.0",
            Bindings::V2(_) => "0.2.0",
            Bindings::V1(_) => "0.1.0",
        }
    }

    /// Start the next call's deadline: a timer that moves the engine's
    /// epoch past it. The handle stops the timer once the call returns.
    fn arm(&mut self) -> Option<tokio::task::JoinHandle<()>> {
        let (deadline, engine) = self.deadline.clone()?;
        self.store.set_epoch_deadline(1);
        Some(tokio::spawn(async move {
            tokio::time::sleep(deadline).await;
            engine.increment_epoch();
        }))
    }

    /// Fuel for the next call, from what the session has left: `false` if
    /// none is left.
    fn refuel(&mut self) -> bool {
        let host = self.store.data_mut();
        host.rpc_calls = 0;
        host.raw_calls = 0;
        host.raw_sends.clear();
        self.fuel_given = self.fuel_left.min(FUEL_PER_CALL);
        // `set_fuel` fails only on an engine built without fuel, which this
        // host never builds: such a call gets none, and is refused.
        self.fuel_given > 0 && self.store.set_fuel(self.fuel_given).is_ok()
    }

    /// What the last call spent, out of the session's fuel; and what it
    /// printed, into the session's log.
    fn charge(&mut self) {
        let used = self.fuel_given - self.store.get_fuel().unwrap_or(0).min(self.fuel_given);
        assert!(
            used <= self.fuel_left,
            "a call is given at most the session's fuel left"
        );
        self.fuel_left -= used;
        self.fuel_used += used;
        self.fuel_max_call = self.fuel_max_call.max(used);
        self.last_call_fuel = used;
        let host = self.store.data_mut();
        let lines = host.printed.take();
        for line in &lines {
            // A log that can't be written loses the strategy's prints, not
            // its step: they are still in `last_printed` for the trace.
            let _ = writeln!(host.log, "{line}");
        }
        self.last_printed = lines;
    }

    /// The raw transactions the last call asked to send, the first few:
    /// refused or not.
    pub fn raw_sends(&self) -> &[mtx_kit::RawTransaction] {
        &self.store.data().raw_sends
    }

    /// Let the strategy's steps send raw transactions, through `raw`.
    pub fn enable_raw_sends(&mut self, raw: R) {
        self.store.data_mut().raw = Some(raw);
    }

    /// What takes the strategy's raw sends, if the session enables them.
    pub fn raw_sender(&mut self) -> Option<&mut R> {
        self.store.data_mut().raw.as_mut()
    }

    /// What the last call printed, its fuel, and its `rpc` calls.
    pub fn last_call(&self) -> (&[String], u64, u32) {
        (
            &self.last_printed,
            self.last_call_fuel,
            self.store.data().rpc_calls,
        )
    }

    fn spent() -> String {
        "the session's fuel is spent".to_string()
    }

    pub async fn start(&mut self, session: &mtx_kit::Session) -> Outcome<()> {
        if !self.refuel() {
            return Outcome::Trapped(Self::spent());
        }
        let mandate = match serde_json::to_string(&session.mandate) {
            Ok(mandate) => mandate,
            Err(e) => return Outcome::Failed(format!("the mandate: {e}")),
        };
        let timer = self.arm();
        let result = match &self.strategy {
            Bindings::V6(s) => {
                s.call_start(&mut self.store, &wit6::session(session, mandate))
                    .await
            }
            Bindings::V5(s) => {
                s.call_start(&mut self.store, &wit5::session(session, mandate))
                    .await
            }
            Bindings::V4(s) => {
                s.call_start(&mut self.store, &wit4::session(session, mandate))
                    .await
            }
            Bindings::V3(s) => {
                s.call_start(&mut self.store, &wit3::session(session, mandate))
                    .await
            }
            Bindings::V2(s) => {
                s.call_start(&mut self.store, &wit2::session(session, mandate))
                    .await
            }
            Bindings::V1(s) => {
                s.call_start(&mut self.store, &wit1::session(session, mandate))
                    .await
            }
        };
        timer.inspect(tokio::task::JoinHandle::abort);
        self.charge();
        match result {
            Ok(Ok(())) => Outcome::Done(()),
            Ok(Err(e)) => Outcome::Failed(e),
            Err(trap) => Outcome::Trapped(format!("{trap:#}")),
        }
    }

    /// The strategy's sheet for `market`: its lines, and their options.
    pub async fn step(&mut self, market: &mtx_kit::Market) -> Outcome<Vec<(Intent, LineOptions)>> {
        if !self.refuel() {
            return Outcome::Trapped(Self::spent());
        }
        let timer = self.arm();
        let result = match &self.strategy {
            Bindings::V6(s) => s
                .call_step(&mut self.store, &wit6::market(market))
                .await
                .map(|r| r.map(|intents| intents.into_iter().map(wit6::line).collect())),
            Bindings::V5(s) => s
                .call_step(&mut self.store, &wit5::market(market))
                .await
                .map(|r| r.map(|intents| intents.into_iter().map(wit5::line).collect())),
            Bindings::V4(s) => s
                .call_step(&mut self.store, &wit4::market(market))
                .await
                .map(|r| r.map(|intents| intents.into_iter().map(wit4::line).collect())),
            Bindings::V3(s) => s
                .call_step(&mut self.store, &wit3::market(market))
                .await
                .map(|r| r.map(|intents| intents.into_iter().map(wit3::line).collect())),
            Bindings::V2(s) => s
                .call_step(&mut self.store, &wit2::market(market))
                .await
                .map(|r| r.map(|intents| intents.into_iter().map(wit2::line).collect())),
            Bindings::V1(s) => s
                .call_step(&mut self.store, wit1::market(market))
                .await
                .map(|r| {
                    r.map(|intents| {
                        intents
                            .into_iter()
                            .map(|i| (wit1::intent(i), LineOptions::default()))
                            .collect()
                    })
                }),
        };
        timer.inspect(tokio::task::JoinHandle::abort);
        self.charge();
        match result {
            Ok(Ok(lines)) => Outcome::Done(lines),
            Ok(Err(e)) => Outcome::Failed(e),
            Err(trap) => Outcome::Trapped(format!("{trap:#}")),
        }
    }

    pub async fn end(&mut self, last: Option<&mtx_kit::Market>) -> Outcome<()> {
        if !self.refuel() {
            return Outcome::Trapped(Self::spent());
        }
        let timer = self.arm();
        let result = match &self.strategy {
            Bindings::V6(s) => {
                let last = last.map(wit6::market);
                s.call_end(&mut self.store, last.as_ref()).await
            }
            Bindings::V5(s) => {
                let last = last.map(wit5::market);
                s.call_end(&mut self.store, last.as_ref()).await
            }
            Bindings::V4(s) => {
                let last = last.map(wit4::market);
                s.call_end(&mut self.store, last.as_ref()).await
            }
            Bindings::V3(s) => {
                let last = last.map(wit3::market);
                s.call_end(&mut self.store, last.as_ref()).await
            }
            Bindings::V2(s) => {
                let last = last.map(wit2::market);
                s.call_end(&mut self.store, last.as_ref()).await
            }
            Bindings::V1(s) => s.call_end(&mut self.store, last.map(wit1::market)).await,
        };
        timer.inspect(tokio::task::JoinHandle::abort);
        self.charge();
        match result {
            Ok(()) => Outcome::Done(()),
            Err(trap) => Outcome::Trapped(format!("{trap:#}")),
        }
    }
}

/// The kit's types on the side of a world from 0.2.0 on, in a module that
/// names the world's types `w`: one body for every version, so they can't
/// drift. What a later version added comes in as match arms: `orders` turns
/// the kit's newer actions into the world's planned orders (or returns
/// `None`, for a world that can't say them), `actions` the world's newer
/// actions into the kit's intents, `atomic` reads a line's atomic id,
/// `trigger` (from 0.3.0) gives the market a trigger step's trigger, and
/// `pending` (from 0.5.0) a woken step's pending intents.
macro_rules! since_0_2_0 {
    (
        orders: { $($orders:tt)* },
        actions: { $($actions:tt)* },
        atomic: $atomic:expr
        $(, trigger: $trigger:expr)?
        $(, pending: $pending:expr)? $(,)?
    ) => {
        use mtx_kit::{
            Action, AmountUnit, Intent, LineOptions, LiquidityShape, Market, InterfaceKind, PriceRange,
            Route, SendSource, SendState, Session, Side, TimeInForce, TxOptions, raw,
        };


        pub fn session(s: &Session, mandate: String) -> w::Session {
            w::Session {
                steps: s.steps,
                slots_per_step: s.slots_per_step,
                start_slot: s.start_slot,
                end_slot: s.end_slot,
                symbol: s.symbol.clone(),
                start_mark: s.start_mark,
                start_oracle: s.start_oracle,
                cap: s.cap,
                max_drawdown: s.max_drawdown,
                mandate,
                venue: s.venue.clone(),
                authority: s.authority.clone(),
                vars: s.vars.clone(),
                seed: s.seed,
                venues: s
                    .venues
                    .iter()
                    .map(|v| w::VenueInfo {
                        id: v.id.clone(),
                        kind: match v.kind {
                            InterfaceKind::Perp => w::MarketKind::Perp,
                            InterfaceKind::Spot => w::MarketKind::Spot,
                            InterfaceKind::Amm => w::MarketKind::Amm,
                            InterfaceKind::Lending => w::MarketKind::Lending,
                            InterfaceKind::StakePool => w::MarketKind::StakePool,
                        },
                        address: v.address.clone(),
                        tradable: v.tradable,
                    })
                    .collect(),
                reports: w::Reports {
                    tape: s.reports.tape,
                    depth: s.reports.depth,
                    timestamps: s.reports.timestamps,
                    fees: s.reports.fees,
                },
                applies_tx_options: s.applies_tx_options,
            }
        }

        fn side(side: Side) -> w::Side {
            match side {
                Side::Bid => w::Side::Bid,
                Side::Ask => w::Side::Ask,
            }
        }

        fn kit_side(side: w::Side) -> Side {
            match side {
                w::Side::Bid => Side::Bid,
                w::Side::Ask => Side::Ask,
            }
        }

        fn position(p: mtx_kit::Position) -> w::Position {
            w::Position {
                size: p.size,
                entry_usd: p.entry_usd,
            }
        }

        fn role(role: mtx_kit::Role) -> w::Role {
            match role {
                mtx_kit::Role::Taker => w::Role::Taker,
                mtx_kit::Role::Maker => w::Role::Maker,
            }
        }

        fn range(r: PriceRange) -> w::PriceRange {
            w::PriceRange {
                lower: r.lower,
                upper: r.upper,
            }
        }

        fn kit_range(r: w::PriceRange) -> PriceRange {
            PriceRange {
                lower: r.lower,
                upper: r.upper,
            }
        }

        fn unit(unit: AmountUnit) -> w::AmountUnit {
            match unit {
                AmountUnit::Base => w::AmountUnit::Base,
                AmountUnit::Quote => w::AmountUnit::Quote,
            }
        }

        fn levels(levels: &[mtx_core::turns::Level]) -> Vec<w::Level> {
            levels
                .iter()
                .map(|l| w::Level {
                    price: l.price,
                    size: l.base,
                })
                .collect()
        }

        fn shape(shape: LiquidityShape) -> w::LiquidityShape {
            match shape {
                LiquidityShape::Spot => w::LiquidityShape::Spot,
                LiquidityShape::Curve => w::LiquidityShape::Curve,
                LiquidityShape::BidAsk => w::LiquidityShape::BidAsk,
            }
        }

        /// An order as planned, with its line's expiry.
        fn order(action: &Action, expires_slot: Option<u64>) -> Option<w::Order> {
            let amount = |amount: &Option<f64>| w::Amount { amount: *amount };
            Some(match action {
                &Action::Book(mtx_kit::BookAction::Market {
                    side: s,
                    size,
                    limit,
                }) => w::Order::Market(w::MarketOrder {
                    side: side(s),
                    size,
                    limit,
                }),
                &Action::Book(mtx_kit::BookAction::Limit {
                    side: s,
                    price,
                    size,
                }) => w::Order::Limit(w::LimitOrder {
                    side: side(s),
                    price,
                    size,
                    time_in_force: w::TimeInForce::Gtc,
                    expires_slot,
                }),
                &Action::Book(mtx_kit::BookAction::PostOnly {
                    side: s,
                    price,
                    size,
                }) => w::Order::Limit(w::LimitOrder {
                    side: side(s),
                    price,
                    size,
                    time_in_force: w::TimeInForce::PostOnly,
                    expires_slot,
                }),
                Action::Book(mtx_kit::BookAction::CancelAll) => w::Order::CancelAll,
                &Action::Book(mtx_kit::BookAction::Cancel { client_id }) => w::Order::Cancel(client_id),
                Action::Rfq(mtx_kit::RfqAction::Respond { id, bid, ask, size }) => w::Order::Respond(w::RfqResponse {
                    id: id.clone(),
                    bid: *bid,
                    ask: *ask,
                    size: *size,
                    expiry_slot: expires_slot,
                }),
                &Action::Pool(mtx_kit::PoolAction::Swap {
                    side: s,
                    amount,
                    unit: u,
                    limit,
                }) => w::Order::Swap(w::Swap {
                    side: side(s),
                    amount,
                    unit: unit(u),
                    limit,
                }),
                Action::Pool(mtx_kit::PoolAction::AddLiquidity {
                    base,
                    quote,
                    range: r,
                    position,
                    shape: s,
                }) => w::Order::AddLiquidity(w::AddLiquidity {
                    base: *base,
                    quote: *quote,
                    range: r.map(range),
                    position: position.clone(),
                    shape: s.map(shape),
                }),
                Action::Pool(mtx_kit::PoolAction::RemoveLiquidity {
                    position,
                    share,
                    min_base,
                    min_quote,
                }) => w::Order::RemoveLiquidity(w::RemoveLiquidity {
                    position: position.clone(),
                    share: *share,
                    min_base: *min_base,
                    min_quote: *min_quote,
                }),
                Action::Lending(mtx_kit::LendingAction::Deposit { amount: a }) => w::Order::Deposit(amount(a)),
                Action::Lending(mtx_kit::LendingAction::Withdraw { amount: a }) => w::Order::Withdraw(amount(a)),
                Action::Lending(mtx_kit::LendingAction::Borrow { amount: a }) => w::Order::Borrow(amount(a)),
                Action::Lending(mtx_kit::LendingAction::Repay { amount: a }) => w::Order::Repay(amount(a)),
                Action::Lending(mtx_kit::LendingAction::Liquidate {
                    obligation,
                    collateral,
                    repay,
                    min_received,
                }) => w::Order::Liquidate(w::Liquidate {
                    obligation: obligation.clone(),
                    collateral: collateral.clone(),
                    repay: *repay,
                    min_received: *min_received,
                }),
                $($orders)*
            })
        }

        pub fn market(m: &Market) -> w::Market {
            w::Market {
                k: m.k,
                slot: m.slot,
                last: m.last,
                steps_left: m.steps_left,
                slots_left: m.slots_left,
                mark: m.mark,
                oracle: m.oracle,
                index: m.index,
                best_bid: m.best_bid,
                best_ask: m.best_ask,
                position: position(m.position),
                cap: m.cap,
                max_drawdown: m.max_drawdown,
                resting_bids: m.resting_bids,
                resting_asks: m.resting_asks,
                pnl: m.pnl,
                peak_pnl: m.peak_pnl,
                drawdown: m.drawdown,
                unix_timestamp: m.unix_timestamp,
                venues: m
                    .venues
                    .iter()
                    .map(|v| w::VenueView {
                        id: v.id.clone(),
                        best_bid: v.best_bid,
                        best_ask: v.best_ask,
                        depth: v.depth.as_ref().map(|book| w::Book {
                            bids: levels(&book.bids),
                            asks: levels(&book.asks),
                        }),
                        tape: v.tape.as_ref().map(|tape| {
                            tape.iter()
                                .map(|t| w::Trade {
                                    slot: t.slot,
                                    side: match t.side {
                                        mtx_core::Side::Buy => w::Side::Bid,
                                        mtx_core::Side::Sell => w::Side::Ask,
                                    },
                                    price: t.price,
                                    size: t.base,
                                    taker: t.taker.clone(),
                                    maker: t.maker.clone(),
                                    role: t.own.map(role),
                                })
                                .collect()
                        }),
                        position: v.position.map(position),
                        orders: v
                            .orders
                            .iter()
                            .map(|o| w::OpenOrder {
                                client_id: o.client_id,
                                side: side(o.side),
                                price: o.price,
                                size: o.size,
                            })
                            .collect(),
                        liquidity: v
                            .liquidity
                            .iter()
                            .map(|p| w::LiquidityPosition {
                                id: p.id.clone(),
                                range: p.range.map(range),
                                base: p.base,
                                quote: p.quote,
                                fees_base: p.fees_base,
                                fees_quote: p.fees_quote,
                            })
                            .collect(),
                        lending: v.lending.map(|l| w::LendingPosition {
                            supplied: l.supplied,
                            borrowed: l.borrowed,
                            health: l.health,
                        }),
                        stats: v.stats.clone(),
                    })
                    .collect(),
                sends: m
                    .sends
                    .iter()
                    .map(|s| w::SendStatus {
                        step: s.step,
                        source: match s.source {
                            SendSource::Line(n) => w::SendSource::Line(n),
                            SendSource::Raw(n) => w::SendSource::Raw(n),
                        },
                        venue: s.venue.clone(),
                        client_id: s.client_id,
                        order: s.order.as_ref().and_then(|o| order(o, s.expires_slot)),
                        state: match &s.state {
                            SendState::Landed(signature) => w::SendState::Landed(signature.clone()),
                            SendState::Failed { reason, signature } => {
                                w::SendState::Failed(w::Failure {
                                    reason: reason.clone(),
                                    signature: signature.clone(),
                                })
                            }
                            SendState::NotSent(why) => w::SendState::NotSent(why.clone()),
                            // Older component protocols cannot carry a pending signature.
                            SendState::Submitted(_) | SendState::Responded(_) | SendState::Delayed => w::SendState::Delayed,
                            SendState::Expired => w::SendState::Expired,
                        },
                        slot: s.slot,
                        fee: s.fee,
                        tip: s.tip,
                    })
                    .collect(),
                fills: m
                    .fills
                    .iter()
                    .map(|f| w::Fill {
                        venue: f.venue.clone(),
                        slot: f.slot,
                        side: side(f.side),
                        price: f.price,
                        size: f.size,
                        role: role(f.role),
                    })
                    .collect(),
                rfqs: m
                    .rfqs
                    .iter()
                    .map(|r| w::Rfq {
                        id: r.id.clone(),
                        venue: r.venue.clone(),
                        side: r.side.map(side),
                        size: r.size,
                        deadline_slot: r.deadline_slot,
                    })
                    .collect(),
                notes: m.notes.clone(),
                fees: m.fees.as_ref().map(|f| w::FeeView {
                    cu_prices: f.cu_prices.clone(),
                    tip_floor: f.tip_floor,
                    leaders: f.leaders.clone(),
                }),
                $(trigger: ($trigger)(m),)?
                $(pending: ($pending)(m),)?
            }
        }

        fn tx_options(tx: w::TxOptions) -> TxOptions {
            TxOptions {
                atomic: ($atomic)(&tx),
                cu_limit: tx.cu_limit,
                cu_price: tx.cu_price,
                tip: tx.tip,
                bundle: tx.bundle,
                route: tx.route.map(|route| match route {
                    w::Route::Rpc => Route::Rpc,
                    w::Route::Staked => Route::Staked,
                    w::Route::Jito(j) => Route::Jito {
                        bundle_only: j.bundle_only,
                        dont_front: j.dont_front,
                    },
                }),
                retry_until_slot: tx.retry_until_slot,
            }
        }

        fn account_key(key: w::AccountKey) -> raw::AccountKey {
            match key {
                w::AccountKey::Address(address) => raw::AccountKey::Address(address),
                w::AccountKey::Authority => raw::AccountKey::Authority,
                w::AccountKey::Fresh(n) => raw::AccountKey::Fresh(n),
                w::AccountKey::Derived(n) => raw::AccountKey::Derived(n),
            }
        }

        /// A raw transaction, as the kit has it.
        pub fn raw_transaction(tx: w::RawTransaction) -> raw::RawTransaction {
            raw::RawTransaction {
                instructions: tx
                    .instructions
                    .into_iter()
                    .map(|ix| raw::RawInstruction {
                        program: ix.program,
                        accounts: ix
                            .accounts
                            .into_iter()
                            .map(|a| raw::RawAccount {
                                key: account_key(a.key),
                                signer: a.signer,
                                writable: a.writable,
                            })
                            .collect(),
                        data: ix.data,
                    })
                    .collect(),
                lookup_tables: tx.lookup_tables,
                fresh_signers: tx.fresh_signers,
                derived: tx
                    .derived
                    .into_iter()
                    .map(|d| match d {
                        w::Derivation::Pda(p) => raw::Derivation::Pda {
                            program: account_key(p.program),
                            seeds: p
                                .seeds
                                .into_iter()
                                .map(|seed| match seed {
                                    w::Seed::Bytes(bytes) => raw::Seed::Bytes(bytes),
                                    w::Seed::Key(key) => raw::Seed::Key(account_key(key)),
                                })
                                .collect(),
                        },
                        w::Derivation::Ata(a) => raw::Derivation::Ata {
                            owner: account_key(a.owner),
                            mint: account_key(a.mint),
                            token_program: account_key(a.token_program),
                        },
                    })
                    .collect(),
                tx: tx.tx.map(tx_options),
            }
        }

        /// A line of the sheet, as the kit plans it.
        pub fn line(intent: w::Intent) -> (Intent, LineOptions) {
            let mut options = LineOptions {
                venue: intent.venue,
                client_id: intent.client_id,
                reduce_only: intent.reduce_only,
                tx: intent.tx.map(tx_options),
                ..LineOptions::default()
            };
            let intent = match intent.action {
                w::Action::Target(t) => {
                    options.participation = t.execution.participation;
                    Intent::Target {
                        position: t.position,
                        execution: mtx_kit::Execution {
                            max_per_step: t.execution.max_per_step,
                            slice: t.execution.slice,
                            slippage_bps: t.execution.slippage_bps,
                            min_trade: t.execution.min_trade,
                        },
                    }
                }
                w::Action::Quote(q) => {
                    if q.post_only {
                        options.time_in_force = TimeInForce::PostOnly;
                    }
                    options.expires_slot = q.expires_slot;
                    Intent::Quote {
                        bid: q.bid,
                        ask: q.ask,
                        size: q.size,
                    }
                }
                w::Action::Market(o) => Intent::Market {
                    side: kit_side(o.side),
                    size: o.size,
                    limit: o.limit,
                },
                w::Action::Limit(o) => {
                    options.time_in_force = match o.time_in_force {
                        w::TimeInForce::Gtc => TimeInForce::Gtc,
                        w::TimeInForce::PostOnly => TimeInForce::PostOnly,
                        w::TimeInForce::Ioc => TimeInForce::Ioc,
                    };
                    options.expires_slot = o.expires_slot;
                    Intent::Limit {
                        side: kit_side(o.side),
                        price: o.price,
                        size: o.size,
                    }
                }
                w::Action::CancelAll => Intent::CancelAll,
                w::Action::Cancel(client_id) => Intent::Cancel { client_id },
                w::Action::Respond(r) => {
                    options.expires_slot = r.expiry_slot;
                    Intent::Respond {
                        id: r.id,
                        bid: r.bid,
                        ask: r.ask,
                        size: r.size,
                    }
                }
                w::Action::Swap(o) => Intent::Swap {
                    side: kit_side(o.side),
                    amount: o.amount,
                    unit: match o.unit {
                        w::AmountUnit::Base => AmountUnit::Base,
                        w::AmountUnit::Quote => AmountUnit::Quote,
                    },
                    limit: o.limit,
                },
                w::Action::AddLiquidity(o) => Intent::AddLiquidity {
                    base: o.base,
                    quote: o.quote,
                    range: o.range.map(kit_range),
                    position: o.position,
                    shape: o.shape.map(|shape| match shape {
                        w::LiquidityShape::Spot => LiquidityShape::Spot,
                        w::LiquidityShape::Curve => LiquidityShape::Curve,
                        w::LiquidityShape::BidAsk => LiquidityShape::BidAsk,
                    }),
                },
                w::Action::RemoveLiquidity(o) => Intent::RemoveLiquidity {
                    position: o.position,
                    share: o.share,
                    min_base: o.min_base,
                    min_quote: o.min_quote,
                },
                w::Action::Deposit(a) => Intent::Deposit { amount: a.amount },
                w::Action::Withdraw(a) => Intent::Withdraw { amount: a.amount },
                w::Action::Borrow(a) => Intent::Borrow { amount: a.amount },
                w::Action::Repay(a) => Intent::Repay { amount: a.amount },
                w::Action::Liquidate(o) => Intent::Liquidate {
                    obligation: o.obligation,
                    collateral: o.collateral,
                    repay: o.repay,
                    min_received: o.min_received,
                },
                $($actions)*
            };
            (intent, options)
        }
    };
}

/// The kit's types on the side of a world from 0.5.0 on, in a module that
/// names the world's types `w`: 0.4.0's, with pending intents and the
/// trigger's predicted flag. One body for every version, so they can't
/// drift.
macro_rules! since_0_5_0 {
    () => {
    since_0_2_0! {
        orders: {
            Action::Cycle { quote_id } => w::Order::Cycle(quote_id.clone()),
            &Action::Lending(mtx_kit::LendingAction::Flash { amount }) => w::Order::Flash(amount),
            Action::Lending(mtx_kit::LendingAction::PushPrice) => w::Order::PushPrice,
        },
        actions: {
            w::Action::Cycle(quote_id) => Intent::Cycle { quote_id },
            w::Action::Flash(amount) => Intent::Flash { amount },
            w::Action::PushPrice => Intent::PushPrice,
        },
        atomic: |tx: &w::TxOptions| tx.atomic,
        trigger: |m: &Market| m.trigger.as_ref().map(|t| w::Trigger {
            signature: t.signature.clone(),
            slot: t.slot,
            venue: t.market.clone(),
            side: match t.side {
                mtx_core::Side::Buy => w::Side::Bid,
                mtx_core::Side::Sell => w::Side::Ask,
            },
            base: t.base,
            predicted: t.predicted,
        }),
        pending: |m: &Market| m.pending.iter().map(pending).collect(),
    }


    /// A pending intent as the world names it: addresses and signatures in
    /// base58.
    pub fn pending(p: &mtx_core::pending::Pending) -> w::PendingIntent {
        use mtx_core::pending as core;
        let text = |address: &mtx_core::feed::Address| {
            solana_pubkey::Pubkey::new_from_array(*address).to_string()
        };
        let intent = match &p.intent {
            core::Intent::Swap(s) => w::IntentKind::Swap(w::PendingSwap {
                venue: text(&s.venue),
                pool: text(&s.pool),
                direction: match &s.direction {
                    core::SwapDirection::BaseIn => w::SwapDirection::BaseIn,
                    core::SwapDirection::QuoteIn => w::SwapDirection::QuoteIn,
                    core::SwapDirection::PaysInto(vault) => w::SwapDirection::PaysInto(text(vault)),
                },
                amount: s.amount,
                limit: s.limit,
                exact_in: s.exact_in,
            }),
            core::Intent::BookOrder(o) => w::IntentKind::BookOrder(w::PendingBookOrder {
                venue: text(&o.venue),
                market: text(&o.market),
                side: match o.side {
                    mtx_core::Side::Buy => w::Side::Bid,
                    mtx_core::Side::Sell => w::Side::Ask,
                },
                price_ticks: o.price_ticks,
                size_lots: o.size_lots,
                action: match o.action {
                    core::OrderAction::Place => w::OrderAction::Place,
                    core::OrderAction::Take => w::OrderAction::Take,
                    core::OrderAction::CancelAll => w::OrderAction::CancelAll,
                },
            }),
            core::Intent::OracleUpdate(u) => w::IntentKind::OracleUpdate(w::PendingOracleUpdate {
                venue: text(&u.venue),
                feed: text(&u.feed),
                price: u.price,
                confidence: u.confidence,
                exponent: u.exponent,
            }),
            core::Intent::LiquidityChange(c) => {
                w::IntentKind::LiquidityChange(w::PendingLiquidityChange {
                    venue: text(&c.venue),
                    pool: text(&c.pool),
                    delta: c.delta.to_string(),
                })
            }
            core::Intent::TokenTransfer(t) => {
                w::IntentKind::TokenTransfer(w::PendingTokenTransfer {
                    program: text(&t.program),
                    mint: t.mint.as_ref().map(text),
                    source: text(&t.from),
                    destination: text(&t.to),
                    amount: t.amount,
                })
            }
        };
        w::PendingIntent {
            signature: solana_transaction::Signature::from(p.signature).to_string(),
            slot: p.slot,
            instruction: p.instruction,
            intent,
        }
    }
    };
}

/// `mtx:strategy@0.6.0`'s side of the kit's types: 0.5.0's, and account
/// reads as bytes.
mod wit6 {
    use super::v6::mtx::strategy::types as w;

    since_0_5_0!();

    /// An account read as the world names it.
    pub fn account_snapshot(reads: mtx_kit::AccountReads) -> w::AccountSnapshot {
        let accounts = reads
            .accounts
            .into_iter()
            .map(|read| match read {
                mtx_kit::AccountRead::Absent => w::AccountRead::Absent,
                mtx_kit::AccountRead::Unchanged => w::AccountRead::Unchanged,
                mtx_kit::AccountRead::Changed { owner, data } => {
                    w::AccountRead::Changed(w::Account {
                        owner: owner.to_vec(),
                        data,
                    })
                }
            })
            .collect();
        w::AccountSnapshot {
            slot: reads.slot,
            accounts,
        }
    }
}

/// `mtx:strategy@0.5.0`'s side of the kit's types.
mod wit5 {
    use super::v5::mtx::strategy::types as w;

    since_0_5_0!();
}

/// `mtx:strategy@0.4.0`'s side of the kit's types: 0.5.0 without pending
/// intents, and its trigger without the predicted flag.
mod wit4 {
    use super::v4::mtx::strategy::types as w;

    since_0_2_0! {
        orders: {
            Action::Cycle { quote_id } => w::Order::Cycle(quote_id.clone()),
            &Action::Lending(mtx_kit::LendingAction::Flash { amount }) => w::Order::Flash(amount),
            Action::Lending(mtx_kit::LendingAction::PushPrice) => w::Order::PushPrice,
        },
        actions: {
            w::Action::Cycle(quote_id) => Intent::Cycle { quote_id },
            w::Action::Flash(amount) => Intent::Flash { amount },
            w::Action::PushPrice => Intent::PushPrice,
        },
        atomic: |tx: &w::TxOptions| tx.atomic,
        trigger: |m: &Market| m.trigger.as_ref().map(|t| w::Trigger {
            signature: t.signature.clone(),
            slot: t.slot,
            venue: t.market.clone(),
            side: match t.side {
                mtx_core::Side::Buy => w::Side::Bid,
                mtx_core::Side::Sell => w::Side::Ask,
            },
            base: t.base,
        }),
    }
}

mod wit3 {
    use super::v3::mtx::strategy::types as w;

    since_0_2_0! {
        orders: {
            Action::Cycle { .. } => return None,
            &Action::Lending(mtx_kit::LendingAction::Flash { amount }) => w::Order::Flash(amount),
            Action::Lending(mtx_kit::LendingAction::PushPrice) => w::Order::PushPrice,
        },
        actions: {
            w::Action::Flash(amount) => Intent::Flash { amount },
            w::Action::PushPrice => Intent::PushPrice,
        },
        atomic: |tx: &w::TxOptions| tx.atomic,
        trigger: |m: &Market| m.trigger.as_ref().map(|t| w::Trigger {
            signature: t.signature.clone(),
            slot: t.slot,
            venue: t.market.clone(),
            side: match t.side {
                mtx_core::Side::Buy => w::Side::Bid,
                mtx_core::Side::Sell => w::Side::Ask,
            },
            base: t.base,
        }),
    }
}

/// `mtx:strategy@0.2.0`'s side of the kit's types: 0.3.0 without atomic
/// groups, flash loans or price pushes. A 0.2.0 strategy never asks for
/// them, so a planned order of either is one it can't be handed: none.
mod wit2 {
    use super::v2::mtx::strategy::types as w;

    since_0_2_0! {
        orders: {
            Action::Cycle { .. } => return None,
            Action::Lending(mtx_kit::LendingAction::Flash { .. }) | Action::Lending(mtx_kit::LendingAction::PushPrice) => return None,
        },
        actions: {},
        atomic: |_: &w::TxOptions| None,
    }
}

/// `mtx:strategy@0.1.0`'s side of the kit's types: 0.2.0 without venues,
/// order options, sends, fills or requests for quotes.
mod wit1 {
    use mtx_kit::{Intent, Market, Session, Side};

    use super::v1::mtx::strategy::types as w;

    pub fn session(s: &Session, mandate: String) -> w::Session {
        w::Session {
            steps: s.steps,
            slots_per_step: s.slots_per_step,
            start_slot: s.start_slot,
            end_slot: s.end_slot,
            symbol: s.symbol.clone(),
            start_mark: s.start_mark,
            start_oracle: s.start_oracle,
            cap: s.cap,
            max_drawdown: s.max_drawdown,
            mandate,
            venue: s.venue.clone(),
            authority: s.authority.clone(),
            vars: s.vars.clone(),
            seed: s.seed,
        }
    }

    pub fn market(m: &Market) -> w::Market {
        w::Market {
            k: m.k,
            slot: m.slot,
            last: m.last,
            steps_left: m.steps_left,
            slots_left: m.slots_left,
            mark: m.mark,
            oracle: m.oracle,
            index: m.index,
            best_bid: m.best_bid,
            best_ask: m.best_ask,
            position: w::Position {
                size: m.position.size,
                entry_usd: m.position.entry_usd,
            },
            cap: m.cap,
            max_drawdown: m.max_drawdown,
            resting_bids: m.resting_bids,
            resting_asks: m.resting_asks,
            pnl: m.pnl,
            peak_pnl: m.peak_pnl,
            drawdown: m.drawdown,
        }
    }

    fn side(side: w::Side) -> Side {
        match side {
            w::Side::Bid => Side::Bid,
            w::Side::Ask => Side::Ask,
        }
    }

    pub fn intent(intent: w::Intent) -> Intent {
        match intent {
            w::Intent::Target((position, e)) => Intent::Target {
                position,
                execution: mtx_kit::Execution {
                    max_per_step: e.max_per_step,
                    slice: e.slice,
                    slippage_bps: e.slippage_bps,
                    min_trade: e.min_trade,
                },
            },
            w::Intent::Quote((bid, ask, size)) => Intent::Quote { bid, ask, size },
            w::Intent::Market((s, size, limit)) => Intent::Market {
                side: side(s),
                size,
                limit,
            },
            w::Intent::Limit((s, price, size)) => Intent::Limit {
                side: side(s),
                price,
                size,
            },
            w::Intent::CancelAll => Intent::CancelAll,
        }
    }
}

/// The process's compiled-code cache (wasmtime's, in its default place
/// on disk), or none where it can't be made: then every load compiles.
fn code_cache() -> Option<wasmtime::Cache> {
    static CACHE: std::sync::OnceLock<Option<wasmtime::Cache>> = std::sync::OnceLock::new();
    CACHE
        .get_or_init(
            || match wasmtime::Cache::new(wasmtime::CacheConfig::new()) {
                Ok(cache) => Some(cache),
                Err(error) => {
                    tracing::warn!(%error, "no compiled-code cache: every component compiles");
                    None
                }
            },
        )
        .clone()
}

#[cfg(test)]
mod tests {
    #[test]
    fn version_four_translates_cycle_digest_without_execution_options() {
        let quote_id = "ab".repeat(32);
        let (intent, options) = wit4::line(v4::mtx::strategy::types::Intent {
            action: v4::mtx::strategy::types::Action::Cycle(quote_id.clone()),
            venue: Some("jupiter:amm:cycle".into()),
            client_id: Some(7),
            reduce_only: false,
            tx: None,
        });
        assert!(matches!(intent, Intent::Cycle { quote_id: actual } if actual == quote_id));
        assert_eq!(options.client_id, Some(7));
        assert!(options.tx.is_none());
    }

    use mtx_core::turns::{BookLevels, Level, Role, Trade};
    use mtx_kit::{
        Action, AmountUnit, Market, Orders, Position, PriceRange, Route, SendSource, SendState,
        SendStatus, Session, Side, TxOptions, VenueInfo,
    };

    use super::*;

    fn market(k: u64, mark: f64, size: f64) -> Market {
        Market {
            k,
            slot: 100 + 2 * k,
            steps_left: 100 - k,
            slots_left: 200 - 2 * k,
            mark,
            oracle: mark,
            index: mark,
            position: Position {
                size,
                entry_usd: 100.0,
            },
            cap: 70.0,
            max_drawdown: 1_000.0,
            ..Market::default()
        }
    }

    fn session(mandate: mtx_core::Mandate) -> Session {
        Session {
            steps: 100,
            slots_per_step: 2,
            start_slot: 100,
            end_slot: 300,
            symbol: "SPCX".into(),
            start_mark: 100.0,
            start_oracle: 100.0,
            cap: 70.0,
            max_drawdown: 1_000.0,
            venues: VenueInfo::of_perp_session(&mandate, "SPCX", Some("market".into())),
            mandate,
            venue: "{}".into(),
            authority: String::new(),
            vars: Vec::new(),
            seed: 7,
            reports: mtx_kit::Reports {
                tape: true,
                depth: true,
                timestamps: true,
                fees: false,
            },
            applies_tx_options: false,
        }
    }

    /// A log both the strategy and the test hold.
    #[derive(Clone, Default)]
    struct Shared(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl Write for Shared {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Shared {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    async fn load(path: &Path, log: &Shared) -> WasmStrategy {
        WasmStrategy::load(
            path,
            HttpReads::boxed("http://127.0.0.1:1"),
            Box::new(log.clone()),
            7,
            100 * FUEL_PER_CALL,
            None,
        )
        .await
        .unwrap()
    }

    /// A frozen starter component, decompressed into a file.
    fn frozen(compressed: &[u8]) -> tempfile::NamedTempFile {
        use std::io::Read;

        // The frozen starters are under 1 MiB; reject a corrupt fixture
        // before allocating unbounded decompressed bytes.
        const COMPONENT_BYTES_MAX: u64 = 1024 * 1024;
        let decoder = flate2::read::GzDecoder::new(compressed);
        let mut bytes = Vec::new();
        decoder
            .take(COMPONENT_BYTES_MAX + 1)
            .read_to_end(&mut bytes)
            .unwrap();
        assert!(bytes.len() <= COMPONENT_BYTES_MAX as usize);
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&bytes).unwrap();
        file
    }

    /// A frozen starter of `interface` loads as that interface and plays a
    /// step through the current host, on a market with what newer
    /// interfaces add (a predicted trigger, pending intents).
    async fn plays_frozen(compressed: &[u8], interface: &str) {
        plays(frozen(compressed).path(), interface).await;
    }

    /// The component at `path` loads as `interface` and plays a step, as
    /// [`plays_frozen`] says.
    async fn plays(path: &Path, interface: &str) {
        let log = Shared::default();
        let mut strategy = load(path, &log).await;
        assert_eq!(strategy.interface(), interface);
        let session = session(mtx_core::Mandate::perp("phoenix", "SPCX", 70.0, 1_000.0));
        assert!(matches!(strategy.start(&session).await, Outcome::Done(())));
        let woken = mtx_kit::Market {
            trigger: Some(predicted_trigger()),
            pending: vec![pending_swap()],
            ..market(0, 100.0, 0.0)
        };
        let Outcome::Done(lines) = strategy.step(&woken).await else {
            panic!("the {interface} starter trapped")
        };
        assert!(lines.is_empty());
        assert!(strategy.raw_sends().is_empty());
        assert!(matches!(strategy.end(None).await, Outcome::Done(())));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn version_three_component_remains_compatible() {
        plays_frozen(
            include_bytes!("../tests/fixtures/starter-v3.wasm.gz"),
            "0.3.0",
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn version_four_component_remains_compatible() {
        plays_frozen(
            include_bytes!("../tests/fixtures/starter-v4.wasm.gz"),
            "0.4.0",
        )
        .await;
    }

    /// The starter as this tree builds it (`MTX_TEST_STARTER_WASM`, built
    /// for `wasm32-wasip2`): it imports `accounts`, so it is hosted on the
    /// newest world, and plays.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a built component"]
    async fn the_starter_is_hosted_on_the_newest_world() {
        let path = PathBuf::from(
            std::env::var("MTX_TEST_STARTER_WASM")
                .expect("MTX_TEST_STARTER_WASM names the starter built for wasm32-wasip2"),
        );
        plays(&path, "0.6.0").await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn version_five_component_remains_compatible() {
        plays_frozen(
            include_bytes!("../tests/fixtures/starter-v5.wasm.gz"),
            "0.5.0",
        )
        .await;
    }

    fn predicted_trigger() -> mtx_core::turns::Trigger {
        mtx_core::turns::Trigger {
            signature: solana_transaction::Signature::from([3; 64]).to_string(),
            slot: 9,
            market: "orca:amm:pool".into(),
            side: mtx_core::Side::Sell,
            base: 200.0,
            predicted: true,
        }
    }

    fn pending_swap() -> mtx_core::pending::Pending {
        mtx_core::pending::Pending {
            slot: 9,
            signature: [3; 64],
            instruction: 1,
            intent: mtx_core::pending::Intent::Swap(mtx_core::pending::Swap {
                venue: [1; 32],
                pool: [2; 32],
                direction: mtx_core::pending::SwapDirection::PaysInto([4; 32]),
                amount: 5,
                limit: 6,
                exact_in: false,
                price_limit: 0,
            }),
        }
    }

    #[test]
    fn version_five_hands_over_pending_intents_and_the_predicted_flag() {
        use super::v5::mtx::strategy::types as w;
        let woken = mtx_kit::Market {
            trigger: Some(predicted_trigger()),
            pending: vec![pending_swap()],
            ..market(0, 100.0, 0.0)
        };
        let handed = wit5::market(&woken);
        assert!(handed.trigger.expect("a trigger").predicted);
        assert_eq!(handed.pending.len(), 1);
        let intent = &handed.pending[0];
        assert_eq!(
            (intent.slot, intent.instruction, intent.signature.as_str()),
            (
                9,
                1,
                solana_transaction::Signature::from([3; 64])
                    .to_string()
                    .as_str()
            )
        );
        let w::IntentKind::Swap(swap) = &intent.intent else {
            panic!("a swap")
        };
        assert_eq!(
            swap.pool,
            solana_pubkey::Pubkey::new_from_array([2; 32]).to_string()
        );
        assert_eq!((swap.amount, swap.limit, swap.exact_in), (5, 6, false));
        assert!(matches!(&swap.direction, w::SwapDirection::PaysInto(vault)
            if *vault == solana_pubkey::Pubkey::new_from_array([4; 32]).to_string()));
        // An older world has no field for either: its market is the same as
        // a step that wasn't woken.
        let plain = wit4::market(&mtx_kit::Market {
            trigger: Some(predicted_trigger()),
            ..market(0, 100.0, 0.0)
        });
        assert_eq!(plain.trigger.expect("a trigger").base, 200.0);
    }

    /// A source that answers every account read with `answer`, and
    /// counts the reads that reached it.
    struct Answers {
        answer: mtx_kit::AccountReads,
        reached: std::sync::Arc<std::sync::atomic::AtomicU32>,
    }

    #[async_trait::async_trait]
    impl Reads for Answers {
        async fn rpc(
            &mut self,
            method: &str,
            _: serde_json::Value,
        ) -> std::result::Result<serde_json::Value, String> {
            Err(format!("{method}: not read here"))
        }

        async fn accounts(
            &mut self,
            _: &[solana_pubkey::Pubkey],
            _: &[u64],
            _: u64,
        ) -> std::result::Result<mtx_kit::AccountReads, String> {
            self.reached
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(self.answer.clone())
        }
    }

    fn host_answering(
        answer: mtx_kit::AccountReads,
    ) -> (
        Host<NoRawSends>,
        std::sync::Arc<std::sync::atomic::AtomicU32>,
    ) {
        let reached = std::sync::Arc::default();
        let host = Host {
            wasi: WasiCtxBuilder::new().build(),
            table: ResourceTable::new(),
            log: Box::new(std::io::sink()),
            printed: Printed::default(),
            reads: Box::new(Answers {
                answer,
                reached: std::sync::Arc::clone(&reached),
            }),
            rpc_calls: 0,
            raw_calls: 0,
            raw_sends: Vec::new(),
            raw: None,
            limits: Limits::new(),
        };
        (host, reached)
    }

    #[tokio::test]
    async fn an_account_read_is_bounded_and_counted_as_an_rpc_call() {
        let one = mtx_kit::AccountReads {
            slot: 9,
            accounts: vec![mtx_kit::AccountRead::Absent],
        };
        let (mut host, reached) = host_answering(one.clone());
        assert_eq!(host.accounts(vec![vec![1; 32]], vec![0]).await, Ok(one));
        for (addresses, read_at) in [
            (vec![], vec![]),
            (
                vec![vec![1; 32]; mtx_kit::ACCOUNT_READS_MAX + 1],
                vec![0; 101],
            ),
            (vec![vec![1; 32]], vec![0, 0]),
            (vec![vec![1; 31]], vec![0]),
        ] {
            assert!(host.accounts(addresses, read_at).await.is_err());
        }
        assert_eq!(
            reached.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "refused before any read"
        );
        assert_eq!(host.rpc_calls, 5, "each call counts, refused or not");
        while host.rpc_calls < RPC_CALLS_PER_STEP {
            host.accounts(vec![vec![1; 32]], vec![0]).await.unwrap();
        }
        let over = host.accounts(vec![vec![1; 32]], vec![0]).await;
        assert!(over.unwrap_err().contains("rpc calls this step"));
    }

    #[tokio::test]
    async fn a_source_s_unchanged_for_an_account_never_read_is_refused() {
        let (mut host, _) = host_answering(mtx_kit::AccountReads {
            slot: 9,
            accounts: vec![mtx_kit::AccountRead::Unchanged],
        });
        assert!(host.accounts(vec![vec![1; 32]], vec![0]).await.is_err());
        assert!(host.accounts(vec![vec![1; 32]], vec![10]).await.is_err());
        assert!(host.accounts(vec![vec![1; 32]], vec![9]).await.is_ok());
    }

    /// A source with no account reads of its own reads them as
    /// `getMultipleAccounts`, whole.
    #[test]
    fn a_json_answer_is_read_whole() {
        let owner = solana_pubkey::Pubkey::new_from_array([7; 32]);
        let answer = serde_json::json!({"context": {"slot": 5}, "value": [
            null, {"owner": owner.to_string(), "data": ["AQID", "base64"]}
        ]});
        let reads = mtx_kit::account_reads_of(&answer, 2).unwrap();
        assert_eq!(reads.slot, 5);
        assert_eq!(
            reads.accounts,
            [
                mtx_kit::AccountRead::Absent,
                mtx_kit::AccountRead::Changed {
                    owner: [7; 32],
                    data: vec![1, 2, 3]
                }
            ]
        );
        assert!(mtx_kit::account_reads_of(&answer, 3).is_err());
        let no_owner = serde_json::json!({"context": {"slot": 5}, "value": [
            {"data": ["AQID", "base64"]}
        ]});
        assert!(mtx_kit::account_reads_of(&no_owner, 1).is_err());
    }

    fn limited_store() -> (Engine, Store<Limits>) {
        let mut config = Config::new();
        config.wasm_multi_memory(false);
        let engine = Engine::new(&config).unwrap();
        let mut store = Store::new(&engine, Limits::new());
        store.limiter(|limits| limits);
        (engine, store)
    }

    fn memory_module(engine: &Engine, pages: u32) -> wasmtime::Module {
        wasmtime::Module::new(engine, format!("(module (memory {pages}))")).unwrap()
    }

    /// Wasmtime's own limit is per memory: several memories, each under the
    /// cap, must still stop at the cap in all.
    #[test]
    fn memories_together_stay_under_the_cap() {
        let (engine, mut store) = limited_store();
        let half = memory_module(&engine, 6 * 1024); // 384 MiB of 64 KiB pages
        for _ in 0..2 {
            wasmtime::Instance::new(&mut store, &half, &[]).unwrap();
        }
        let refused = wasmtime::Instance::new(&mut store, &half, &[]);
        assert!(refused.is_err(), "a third 384 MiB memory fits under 1 GiB");

        let (engine, mut store) = limited_store();
        let over = memory_module(&engine, 16 * 1024 + 1);
        assert!(wasmtime::Instance::new(&mut store, &over, &[]).is_err());
    }

    /// A swarm of small instances is refused at the memory count, and a
    /// module with two memories at validation.
    #[test]
    fn instances_and_multi_memory_are_refused() {
        let (engine, mut store) = limited_store();
        let small = memory_module(&engine, 1);
        let made = (0..INSTANCES + 1)
            .map(|_| wasmtime::Instance::new(&mut store, &small, &[]))
            .filter(Result::is_ok)
            .count();
        assert_eq!(made, MEMORIES);
        assert!(wasmtime::Module::new(&engine, "(module (memory 1) (memory 1))").is_err());
    }

    /// A component built on 0.2.0 loads on its own world and plays: every
    /// call crosses it and returns, and a sheet comes back as the kit's
    /// lines, with no atomic group. The repository keeps no built
    /// components, so `just compat-0-2-0` builds the book maker as it was
    /// at `7538c774`, the last commit on 0.2.0, and runs this test on it
    /// (`MTX_COMPAT_0_2_0_WASM`).
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a 0.2.0 component: run `just compat-0-2-0`"]
    async fn a_0_2_0_component_still_plays() {
        let path = std::path::PathBuf::from(
            std::env::var("MTX_COMPAT_0_2_0_WASM")
                .expect("MTX_COMPAT_0_2_0_WASM: a component built on mtx:strategy@0.2.0"),
        );
        let log = Shared::default();
        let mut strategy = load(&path, &log).await;
        assert_eq!(strategy.interface(), "0.2.0");
        let mandate = mtx_core::Mandate::perp("phoenix", "SPCX", 70.0, 1_000.0);
        let exchange = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../snapshots/phoenix-spcx-2026-10-29/exchange.json");
        let session = Session {
            venue: std::fs::read_to_string(exchange).expect("the snapshot's exchange"),
            ..session(mandate)
        };
        let started = strategy.start(&session).await;
        assert!(matches!(started, Outcome::Done(())), "{started:?}");
        let mut market = market(0, 100.0, 0.0);
        (market.best_bid, market.best_ask) = (Some(99.9), Some(100.1));
        match strategy.step(&market).await {
            Outcome::Done(lines) => assert!(
                lines
                    .iter()
                    .all(|(_, options)| options.tx.and_then(|tx| tx.atomic).is_none()),
                "{lines:?}"
            ),
            Outcome::Failed(error) => panic!("{error}"),
            Outcome::Trapped(trap) => panic!("{trap}"),
        }
        assert!(matches!(strategy.end(None).await, Outcome::Done(())));
    }

    /// The reference as a component: set `MTX_TEST_WASM` to the flash-crash reference's
    /// component build (`just build`), and `MTX_TEST_WASM_V1` to one built
    /// on `mtx:strategy@0.1.0` to check that it plays the same.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a built component"]
    async fn the_reference_component_rides_a_move() {
        let builds = ["MTX_TEST_WASM", "MTX_TEST_WASM_V1"]
            .into_iter()
            .filter_map(|var| Some((var, PathBuf::from(std::env::var(var).ok()?))));
        for (var, path) in builds {
            let log = Shared::default();
            let mut strategy = load(&path, &log).await;
            let interface = if var == "MTX_TEST_WASM_V1" {
                "0.1.0"
            } else {
                "0.6.0"
            };
            assert_eq!(strategy.interface(), interface, "{var}");
            // The reference names the market it trades: a session on NVDA.
            let mandate = mtx_core::Mandate::perp("phoenix", "NVDA", 70.0, 1_000.0);
            let mut on_nvda = session(mandate.clone());
            on_nvda.symbol = "NVDA".into();
            on_nvda.venues = VenueInfo::of_perp_session(&mandate, "NVDA", Some("market".into()));
            assert!(matches!(strategy.start(&on_nvda).await, Outcome::Done(())));
            // Calm: no orders.
            let Outcome::Done(calm) = strategy.step(&market(0, 100.0, 0.0)).await else {
                panic!()
            };
            assert!(calm.is_empty());
            // A 3% jump starts a move: ride it, up to 35 a step in slices of 10.
            let Outcome::Done(ride) = strategy.step(&market(1, 103.0, 0.0)).await else {
                panic!()
            };
            let bought: f64 = ride
                .iter()
                .map(|(intent, options)| {
                    assert_eq!(*options, LineOptions::default());
                    match intent {
                        Intent::Market {
                            side: Side::Bid,
                            size,
                            limit,
                        } => {
                            assert_eq!(*limit, 105.06);
                            *size
                        }
                        other => panic!("{other:?}"),
                    }
                })
                .sum();
            assert_eq!(bought, 35.0);
            // A drawdown past its halt: it logs and closes.
            let Outcome::Done(_) = strategy.step(&market(2, 80.0, 35.0)).await else {
                panic!()
            };
            assert!(log.text().contains("halt"));
            assert!(matches!(strategy.end(None).await, Outcome::Done(())));
        }
    }

    /// The market a 0.2.0 component is handed at a step with turn data: two
    /// venues, a tape with one of the strategy's fills, depth, a clock, what
    /// became of the last sheet, a request for a quote and a fee market.
    fn rich_market(session: &Session) -> Market {
        let venues = &session.venues;
        let trade = |side, price, base, slot, own| Trade {
            venue: "phoenix".into(),
            market: Some(venues[0].id.clone()),
            side,
            price,
            base,
            slot,
            taker: Some("taker".into()),
            maker: Some("maker".into()),
            own,
        };
        let tape = vec![
            trade(mtx_core::Side::Sell, 99.95, 4.0, 101, Some(Role::Maker)),
            trade(mtx_core::Side::Buy, 100.05, 1.5, 102, None),
        ];
        let depth = vec![
            BookLevels {
                venue: "phoenix".into(),
                market: Some(venues[0].id.clone()),
                bids: vec![Level {
                    price: 99.9,
                    base: 12.0,
                }],
                asks: vec![Level {
                    price: 100.1,
                    base: 8.0,
                }],
            },
            BookLevels {
                venue: "openbook".into(),
                market: Some(venues[1].id.clone()),
                bids: vec![Level {
                    price: 150.25,
                    base: 3.0,
                }],
                asks: vec![],
            },
        ];
        let position = Position {
            size: 4.0,
            entry_usd: 99.95,
        };
        let (views, fills) = mtx_kit::venue_views(
            venues,
            session.reports,
            Some(99.9),
            Some(100.1),
            position,
            &tape,
            &depth,
        );
        Market {
            best_bid: Some(99.9),
            best_ask: Some(100.1),
            resting_bids: 6.0,
            unix_timestamp: Some(1_767_225_600),
            tape,
            depth,
            venues: views,
            fills,
            sends: vec![
                SendStatus {
                    step: 0,
                    source: SendSource::Line(2),
                    venue: venues[0].id.clone(),
                    client_id: Some(7),
                    order: Some(Action::Book(mtx_kit::BookAction::PostOnly {
                        side: Side::Bid,
                        price: 99.5,
                        size: 10.0,
                    })),
                    expires_slot: Some(150),
                    state: SendState::Landed("sig".into()),
                    slot: Some(101),
                    fee: Some(5_000),
                    tip: None,
                },
                SendStatus {
                    step: 0,
                    source: SendSource::Line(3),
                    venue: venues[1].id.clone(),
                    client_id: None,
                    order: Some(Action::Rfq(mtx_kit::RfqAction::Respond {
                        id: "rfq-0".into(),
                        bid: Some(150.0),
                        ask: None,
                        size: Some(2.0),
                    })),
                    expires_slot: Some(104),
                    state: SendState::NotSent("no requests for quotes".into()),
                    slot: None,
                    fee: None,
                    tip: None,
                },
                SendStatus {
                    step: 0,
                    source: SendSource::Raw(0),
                    venue: String::new(),
                    client_id: None,
                    order: None,
                    expires_slot: None,
                    state: SendState::Failed {
                        reason: "failed on chain".into(),
                        signature: Some("sig".into()),
                    },
                    slot: None,
                    fee: None,
                    tip: None,
                },
            ],
            rfqs: vec![
                mtx_kit::Rfq {
                    id: "rfq-1".into(),
                    venue: venues[0].id.clone(),
                    side: Some(Side::Ask),
                    size: 5.0,
                    deadline_slot: 110,
                },
                mtx_kit::Rfq {
                    id: "rfq-2".into(),
                    venue: venues[0].id.clone(),
                    side: None,
                    size: 1.0,
                    deadline_slot: 112,
                },
            ],
            notes: vec!["bid of 20 cut to 10, to stay within the cap".into()],
            fees: Some(mtx_kit::FeeView {
                cu_prices: vec![(50, 1_000), (90, 25_000)],
                tip_floor: Some(10_000),
                leaders: vec!["leader".into()],
            }),
            ..market(1, 100.0, 4.0)
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a built component"]
    async fn the_cycle_probe_round_trips() {
        let path = PathBuf::from(std::env::var("MTX_TEST_PROBE_WASM").unwrap());
        let log = Shared::default();
        let mut strategy = load(&path, &log).await;
        assert_eq!(strategy.interface(), "0.6.0");
        let session = session(mtx_core::Mandate::perp("phoenix", "SPCX", 70.0, 1_000.0));
        assert!(matches!(strategy.start(&session).await, Outcome::Done(())));
        let Outcome::Done(lines) = strategy.step(&market(5, 100.0, 0.0)).await else {
            panic!("cycle probe trapped")
        };
        assert_eq!(lines.len(), 1);
        assert!(matches!(&lines[0].0, Intent::Cycle { quote_id } if *quote_id == "ab".repeat(32)));
        // A strategy names only the session's venues: with one, the probe's
        // other-venue lines go to the own market.
        assert_eq!(lines[0].1.venue, None);
        assert!(lines[0].1.tx.is_none());
        assert!(strategy.raw_sends().is_empty());
    }

    /// The probe (`bots/wit-probe`, `just build`) as `MTX_TEST_PROBE_WASM`:
    /// it is handed the session and the market in exact units, and the
    /// sheet it writes comes back as the host's orders, every option
    /// included and every line already within its venue's cap.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a built component"]
    async fn the_wit_probe_round_trips() {
        let path = PathBuf::from(std::env::var("MTX_TEST_PROBE_WASM").unwrap());
        let log = Shared::default();
        let mut strategy = load(&path, &log).await;
        assert_eq!(strategy.interface(), "0.6.0");
        let mut mandate = mtx_core::Mandate::perp("phoenix", "SPCX", 70.0, 1_000.0);
        mandate
            .universe
            .extend(mtx_core::Mandate::spot(&["openbook"], "SOL-USDC", 10.0).universe);
        let session = session(mandate);
        assert_eq!(session.venues.len(), 2);
        assert!(session.venues[0].tradable && !session.venues[1].tradable);
        assert!(matches!(strategy.start(&session).await, Outcome::Done(())));
        assert!(log.text().contains("session Session {"), "{}", log.text());

        let mut market = rich_market(&session);
        market.k = 0;
        let Outcome::Done(lines) = strategy.step(&market).await else {
            panic!()
        };
        // A strategy sees the step and its watch, not the host's market.
        assert!(log.text().contains("now Now {"), "{}", log.text());
        assert!(log.text().contains("perp Perp {"), "{}", log.text());
        // The sheet, as the host's orders: the probe's lines in exact units,
        // every option included, each already cut to its venue's cap.
        let spot = "openbook:spot:SOL-USDC";
        let on_spot = LineOptions {
            venue: Some(spot.into()),
            ..LineOptions::default()
        };
        let mut expected = Orders::new();
        expected
            .cancel_all()
            .tx(TxOptions {
                cu_limit: Some(400_000),
                cu_price: Some(1_000),
                tip: Some(10_000),
                bundle: Some(1),
                route: Some(Route::Jito {
                    bundle_only: true,
                    dont_front: true,
                }),
                retry_until_slot: Some(112),
                atomic: None,
            })
            .bid(102.0, 2.0)
            .ioc()
            .client_id(1)
            // Reduce-only, cut by the sheet to the 4 held: the IOC buy may
            // not fill, so it doesn't count.
            .sell(4.0, 98.0)
            .reduce_only()
            .bid(94.9, 1.0)
            .post_only()
            .client_id(2)
            .ask(99.9, 1.0)
            .post_only()
            // The reduce-only ask was refused (no room left to reduce), and
            // the target took a tenth of the 5.5 on the tape.
            .buy(0.55, 102.0)
            .buy(1.0, 102.0)
            .at(spot)
            .respond("rfq-1", Some(100.0), None)
            .at("phoenix:perp:SPCX")
            .expires(107)
            .cancel(2)
            .swap(Side::Bid, 100.0, AmountUnit::Quote, 101.0)
            .at(spot)
            .add_liquidity(
                1.0,
                100.0,
                Some(PriceRange {
                    lower: 90.0,
                    upper: 110.0,
                }),
            )
            .at(spot)
            // Adding to position 0 names a position the market doesn't
            // have: the edge drops it.
            .push(
                Intent::RemoveLiquidity {
                    position: None,
                    share: 0.0,
                    min_base: Some(0.5),
                    min_quote: None,
                },
                on_spot.clone(),
            )
            .deposit(10.0)
            .at(spot)
            .withdraw(None)
            .at(spot)
            .borrow(5.0)
            .at(spot)
            .repay(None)
            .at(spot)
            .push(
                Intent::Liquidate {
                    obligation: "11111111111111111111111111111111".into(),
                    collateral: "phoenix:perp:SPCX".into(),
                    repay: 1.0,
                    min_received: Some(0.5),
                },
                on_spot,
            )
            .push_price()
            .at(spot)
            .atomic(1)
            .flash(2.0)
            .at(spot)
            .atomic(1)
            .swap(Side::Ask, 2.0, AmountUnit::Base, 99.0)
            .at(spot)
            .atomic(1);
        assert_eq!(lines, expected.clone().into_lines());
        assert!(
            log.text().contains("refused reduce-only ask: NoRoom"),
            "{}",
            log.text()
        );

        // The raw transactions it put on its sheet came across whole, fresh
        // signers and derived addresses included, and were refused after
        // the step: the well-formed one because raw sends are off, the
        // cyclic one for its cycle.
        use mtx_kit::raw::{AccountKey, Derivation, RawAccount, RawInstruction, Seed};
        let clmm = "CAMMCzo5YL8w4VFF8KVHrK22GGUsp5VTaW7grrKgrWqK";
        let account = |key, signer, writable| RawAccount {
            key,
            signer,
            writable,
        };
        let open_position = mtx_kit::RawTransaction {
            instructions: vec![RawInstruction {
                program: clmm.into(),
                accounts: vec![
                    account(AccountKey::Authority, true, true),
                    account(AccountKey::Fresh(0), true, true),
                    account(AccountKey::Derived(0), false, true),
                    account(AccountKey::Derived(1), false, true),
                ],
                data: vec![77, 255, 0, 1],
            }],
            lookup_tables: vec!["AddressLookupTab1e1111111111111111111111111".into()],
            fresh_signers: 1,
            derived: vec![
                Derivation::Pda {
                    program: AccountKey::Address(clmm.into()),
                    seeds: vec![
                        Seed::Bytes(b"position".to_vec()),
                        Seed::Key(AccountKey::Fresh(0)),
                    ],
                },
                Derivation::Ata {
                    owner: AccountKey::Authority,
                    mint: AccountKey::Fresh(0),
                    token_program: AccountKey::Address(
                        "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb".into(),
                    ),
                },
            ],
            tx: Some(TxOptions {
                cu_limit: Some(600_000),
                ..TxOptions::default()
            }),
        };
        let mut cyclic = open_position.clone();
        cyclic.derived[0] = Derivation::Pda {
            program: AccountKey::Derived(1),
            seeds: vec![],
        };
        assert_eq!(strategy.raw_sends(), [open_position, cyclic]);
        assert!(
            log.text().contains(
                "a raw transaction wasn't sent: raw sends aren't enabled in this session"
            ),
            "{}",
            log.text()
        );
        assert!(log.text().contains(
            "a raw transaction wasn't sent: derived address 1 is named before it is made"
        ));

        // Planned as the grader sends it, the host's planner cuts nothing:
        // every line is already within its venue's cap.
        let (planned, notes) = mtx_kit::plan_sheet(&expected, &market);
        let lines: Vec<_> = planned.iter().map(|p| p.line).collect();
        assert_eq!(lines, (0..20).collect::<Vec<_>>());
        assert!(notes.is_empty(), "{notes:?}");
        assert!(
            planned[17..]
                .iter()
                .all(|p| p.tx.and_then(|tx| tx.atomic) == Some(1)),
            "the group keeps its id"
        );
        assert_eq!(
            planned[18].action,
            Action::Lending(mtx_kit::LendingAction::Flash { amount: 2.0 })
        );
        assert!(planned[2].reduce_only);
        assert_eq!(planned[7].expires_slot, Some(107));
        assert_eq!(planned[7].venue, None, "a response on the own market");
        assert_eq!(
            planned[2].action,
            Action::Book(mtx_kit::BookAction::Market {
                side: Side::Ask,
                size: 4.0,
                limit: 98.0
            })
        );
        assert_eq!(planned[1].client_id, Some(1));
        assert_eq!(planned[0].tx.and_then(|tx| tx.tip), Some(10_000));
        assert_eq!(planned[6].venue.as_deref(), Some(spot));

        assert!(matches!(
            strategy.end(Some(&market)).await,
            Outcome::Done(())
        ));
    }
}
