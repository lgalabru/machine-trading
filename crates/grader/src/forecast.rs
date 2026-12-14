//! An authored prediction scenario, executed on the Forecast fixture in an
//! in-process surfnet (docs/adr/0011-prediction-market-support.md).
//!
//! The fixture is the real Forecast issuer and prediction venue programs with
//! recorded issuer reports (`fixtures/forecast/SOURCE.md`). Quotes are
//! synthetic: each step writes the venue pool's quote at the authored
//! probability. Every trade is simulated first, its simulated balances are
//! audited against the scenario's mandate, and only that exact transaction is
//! sent; its confirmed balances must equal the simulated ones.
//!
//! The scenario runs twice, on two fresh surfnets at once, and both runs
//! must produce the same evidence. A surfnet binds its RPC, websocket and
//! TPU-QUIC servers on ephemeral loopback ports (Surfpool's SDK has no switch
//! to leave TPU off), so concurrent runs never contend for a port.

use std::{
    collections::BTreeMap,
    io::Read as _,
    sync::Arc,
    time::{Duration, Instant},
};

use base64::Engine as _;
use mtx_core::prediction::{
    Action, Contract, Frame, Listing, Outcome, Phase, Replay, Schema, scenario,
};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use solana_keypair::Keypair;
use solana_pubkey::Pubkey;
use solana_rpc_client::rpc_client::RpcClient;
use solana_signer::Signer as _;
use solana_transaction::{AccountMeta, Hash, Instruction, versioned::VersionedTransaction};
use surfpool_sdk::{AccountSnapshot, BlockProductionMode, Surfnet};

use crate::{Error, Result, chain};

/// Fresh runs per execution: two identical runs show the evidence doesn't
/// depend on the host's timing.
pub const RUNS: usize = 2;
/// An execution's ceiling. A warm run takes a few seconds; surfnet starts
/// alone may take up to two minutes each (`snapshot::start_surfnet`).
pub const EXECUTION_TIMEOUT: Duration = Duration::from_secs(300);
/// The fixture's transactions: setup takes 6, each step at most 1, the
/// finish at most 3, under the scenario's 24 steps.
const TRANSACTIONS_MAX: u32 = 100;
/// A paused clock can't advance commitment: the processed receipt is polled,
/// 40 times 50 ms, Surfpool's own lifecycle bound.
const RECEIPT_POLLS_MAX: u32 = 40;
const RECEIPT_POLL: Duration = Duration::from_millis(50);
/// A registered override applies in the next produced slot: five seconds.
const OVERRIDE_POLLS_MAX: u32 = 100;
const OVERRIDE_POLL: Duration = Duration::from_millis(50);
/// 64 slots exceed the override's five-second wait at Surfpool's default
/// 250 ms slot, so the next issuer transaction sees a fresh slot.
const OVERRIDE_SLOT_ADVANCE: u64 = 64;
/// Each upstream fixture snapshot is bounded to 8 MiB decompressed.
const SNAPSHOT_BYTES_MAX: u64 = 8 * 1024 * 1024;
/// Surfpool's default slot time, which the fixture's override timing assumes.
const SLOT_TIME_MS: u64 = 400;

const ISSUER: &str = "2sVcg2dBSUzXkmdZ8M5cp1LbnzDrWJmr6hktkHwB8nY3";
const VENUE: &str = "2DNbzPochEcyCcWMbL4d9S3u9QqQEj5bbe6cSZFvKsbh";
const TREASURY: &str = "5cNfA978vbzr79wD5Me7Zg2TKcyJK3tM5kdMLTiTZtMT";
const USDC: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
const TOKEN: &str = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";
const TOKEN_2022: &str = "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb";
const ASSOCIATED_TOKEN: &str = "ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL";
const SYSTEM: &str = "11111111111111111111111111111111";
const COMPUTE_BUDGET: &str = "ComputeBudget111111111111111111111111111111";
const CLOCK: &str = "SysvarC1ock11111111111111111111111111111111";

/// Synthetic balances keep every transfer exact in USDC atoms.
const START_USDC: u64 = 100_000_000;
const TREASURY_AMOUNT: u64 = 1_000_000_000;
const TOTAL_COLLATERAL: u64 = START_USDC + TREASURY_AMOUNT;
const POOL_BYTES: usize = 2048;
const POOL_TAG: &[u8; 8] = b"PREDMKT\0";
/// The pool's YES price: a u128 fraction of 2^88 at bytes 272..288.
const PRICE_ONE: u128 = 1 << 88;
const PPM: u128 = 1_000_000;

const FIXTURE: &str = include_str!("../fixtures/forecast/fixture.json");
const VENUE_FIXTURE: &str = include_str!("../fixtures/forecast/venue.fixture.json");
const ISSUER_SNAPSHOT: &[u8] = include_bytes!("../fixtures/forecast/fixture.snapshot.json.gz");
const VENUE_SNAPSHOT: &[u8] = include_bytes!("../fixtures/forecast/venue.snapshot.json.gz");

/// Where a run is, for a terminal or a page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stage {
    Starting,
    Ready,
    Step {
        index: usize,
        count: usize,
        action: scenario::Action,
    },
    Resolving,
    Settled,
}

#[derive(Debug, Clone)]
pub struct Progress {
    /// Which of the [`RUNS`] runs, from 1.
    pub run: usize,
    pub stage: Stage,
    pub elapsed: Duration,
}

pub type Report = Arc<dyn Fn(Progress) + Send + Sync>;

/// Run `plan` [`RUNS`] times at once and return its evidence, the same in
/// every run. `plan` must already be valid (`Scenario::validate` and the
/// fixture's own bounds).
pub async fn execute(plan: &scenario::Scenario, report: Report) -> Result<Replay> {
    execute_within(plan, report, EXECUTION_TIMEOUT).await
}

/// As [`execute`], failing once `timeout` passes.
pub async fn execute_within(
    plan: &scenario::Scenario,
    report: Report,
    timeout: Duration,
) -> Result<Replay> {
    plan.validate().map_err(Error::Prediction)?;
    let snapshot = Arc::new(snapshot()?);
    let started = Instant::now();
    let runs = (1..=RUNS).map(|run| {
        let plan = plan.clone();
        let snapshot = Arc::clone(&snapshot);
        let report = Arc::clone(&report);
        async move { execute_once(run, plan, snapshot, report, started).await }
    });
    let replays = tokio::time::timeout(timeout, futures::future::try_join_all(runs))
        .await
        .map_err(|_| {
            Error::Prediction(format!(
                "prediction execution exceeded {} ms",
                timeout.as_millis()
            ))
        })??;
    assert_eq!(replays.len(), RUNS);
    if replays.windows(2).any(|pair| pair[0] != pair[1]) {
        return Err(Error::Prediction(
            "fresh runs of the same scenario measured different evidence".into(),
        ));
    }
    Ok(replays.into_iter().next().expect("RUNS is at least one"))
}

async fn execute_once(
    run: usize,
    plan: scenario::Scenario,
    snapshot: Arc<BTreeMap<String, Option<AccountSnapshot>>>,
    report: Report,
    started: Instant,
) -> Result<Replay> {
    let tell = move |stage| {
        report(Progress {
            run,
            stage,
            elapsed: started.elapsed(),
        })
    };
    tell(Stage::Starting);
    let surfnet = crate::snapshot::start_surfnet(|| {
        Surfnet::builder()
            .offline(true)
            .snapshot((*snapshot).clone())
            .block_production_mode(BlockProductionMode::Clock)
            .slot_time_ms(SLOT_TIME_MS)
            .instruction_profiling(false)
            .max_profiles(1)
    })
    .await?;
    // Nothing drains the surfnet's events: a run's few dozen stay queued
    // until the surfnet is dropped.
    let url = surfnet.rpc_url().to_string();
    tell(Stage::Ready);
    // The RPC client blocks: the lifecycle gets a thread of its own.
    let replay = tokio::task::spawn_blocking(move || {
        let mut market = Market::new(mtx_kit::rpc_client(&url), plan)?;
        market.run(&tell)
    })
    .await?;
    // `stop` waits up to five seconds for both RPC servers to confirm; on
    // ephemeral ports nothing waits for them, so the run doesn't either.
    // Dropping the surfnet sends it the same terminate command.
    drop(surfnet);
    replay
}

/// The issuer and venue snapshots, merged; neither may replace the other's
/// accounts.
fn snapshot() -> Result<BTreeMap<String, Option<AccountSnapshot>>> {
    let mut merged = BTreeMap::new();
    for compressed in [ISSUER_SNAPSHOT, VENUE_SNAPSHOT] {
        let mut data = Vec::new();
        flate2::read::GzDecoder::new(compressed)
            .take(SNAPSHOT_BYTES_MAX + 1)
            .read_to_end(&mut data)
            .map_err(|e| Error::Prediction(format!("fixture snapshot: {e}")))?;
        if data.len() as u64 > SNAPSHOT_BYTES_MAX {
            return Err(Error::Prediction("fixture snapshot exceeds 8 MiB".into()));
        }
        let accounts: BTreeMap<String, Option<AccountSnapshot>> = serde_json::from_slice(&data)?;
        for (address, account) in accounts {
            if merged.insert(address.clone(), account).is_some() {
                return Err(Error::Prediction(format!(
                    "fixture snapshots both hold {address}"
                )));
            }
        }
    }
    Ok(merged)
}

fn key(text: &str) -> Pubkey {
    text.parse().expect("a constant address")
}

/// The fixture's admin and trader: a fixed key, so every run derives the
/// same accounts.
fn admin() -> Keypair {
    let seed: [u8; 32] = Sha256::digest(b"mtx-forecast-synthetic-fixture-admin").into();
    Keypair::new_from_array(seed)
}

fn associated(owner: &Pubkey, token: &Pubkey, mint: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(
        &[owner.as_ref(), token.as_ref(), mint.as_ref()],
        &key(ASSOCIATED_TOKEN),
    )
    .0
}

/// Every account the fixture's instructions name.
struct Accounts {
    owner: Pubkey,
    market_id: [u8; 8],
    market: Pubkey,
    market_authority: Pubkey,
    yes_mint: Pubkey,
    no_mint: Pubkey,
    config: Pubkey,
    event_authority: Pubkey,
    collateral_vault: Pubkey,
    caller_settlement: Pubkey,
    caller_yes: Pubkey,
    caller_no: Pubkey,
    pool: Pubkey,
    venue_yes: Pubkey,
    venue_no: Pubkey,
    venue_settlement: Pubkey,
    treasury_vault: Pubkey,
    opt_out: Pubkey,
}

impl Accounts {
    fn derive(owner: Pubkey) -> Self {
        let issuer = key(ISSUER);
        let hash: [u8; 32] = Sha256::digest(b"mtx-forecast-offline-lifecycle-v1").into();
        let market_id: [u8; 8] = hash[..8].try_into().expect("eight bytes");
        let market = Pubkey::find_program_address(&[b"market", &market_id], &issuer).0;
        let pda = |seed: &[u8]| Pubkey::find_program_address(&[seed, market.as_ref()], &issuer).0;
        let (market_authority, yes_mint, no_mint) =
            (pda(b"market_authority"), pda(b"yes_mint"), pda(b"no_mint"));
        let (usdc, token, outcome) = (key(USDC), key(TOKEN), key(TOKEN_2022));
        let pool = Pubkey::find_program_address(
            &[b"pred_market", yes_mint.as_ref(), no_mint.as_ref()],
            &key(VENUE),
        )
        .0;
        let accounts = Self {
            owner,
            market_id,
            market,
            market_authority,
            yes_mint,
            no_mint,
            config: Pubkey::find_program_address(&[b"config"], &issuer).0,
            event_authority: Pubkey::find_program_address(&[b"__event_authority"], &issuer).0,
            collateral_vault: associated(&market_authority, &token, &usdc),
            caller_settlement: associated(&owner, &token, &usdc),
            caller_yes: associated(&owner, &outcome, &yes_mint),
            caller_no: associated(&owner, &outcome, &no_mint),
            pool,
            venue_yes: associated(&pool, &outcome, &yes_mint),
            venue_no: associated(&pool, &outcome, &no_mint),
            venue_settlement: associated(&pool, &token, &usdc),
            treasury_vault: associated(&key(TREASURY), &token, &usdc),
            opt_out: Pubkey::find_program_address(
                &[b"auto_settle_opt_out", market.as_ref(), pool.as_ref()],
                &issuer,
            )
            .0,
        };
        assert_ne!(accounts.yes_mint, accounts.no_mint, "two outcome mints");
        accounts
    }

    /// An account a recorded instruction names, or the address it spells.
    fn named(&self, name: &str) -> Result<Pubkey> {
        Ok(match name {
            "caller_authority" => self.owner,
            "program" => key(ISSUER),
            "settlement_mint" => key(USDC),
            "settlement_token_program" => key(TOKEN),
            "outcome_token_program" => key(TOKEN_2022),
            "associated_token_program" => key(ASSOCIATED_TOKEN),
            "system_program" => key(SYSTEM),
            "market" => self.market,
            "market_authority" => self.market_authority,
            "yes_mint" => self.yes_mint,
            "no_mint" => self.no_mint,
            "config" => self.config,
            "event_authority" => self.event_authority,
            "collateral_vault" => self.collateral_vault,
            "caller_settlement_account" => self.caller_settlement,
            "caller_yes_account" => self.caller_yes,
            "caller_no_account" => self.caller_no,
            literal => literal.parse().map_err(|_| {
                Error::Prediction(format!("fixture names an unknown account {literal}"))
            })?,
        })
    }

    /// The token accounts a frame reports, in [`Frame`]'s order of reading.
    fn observed(&self) -> [Pubkey; 6] {
        [
            self.caller_settlement,
            self.caller_yes,
            self.caller_no,
            self.collateral_vault,
            self.venue_settlement,
            self.treasury_vault,
        ]
    }
}

/// One run's chain, scenario and evidence so far.
struct Market {
    rpc: RpcClient,
    admin: Keypair,
    accounts: Accounts,
    fixture: Value,
    plan: scenario::Scenario,
    frames: Vec<Frame>,
    resolved: bool,
    transactions: u32,
}

impl Market {
    fn new(rpc: RpcClient, plan: scenario::Scenario) -> Result<Self> {
        let admin = admin();
        Ok(Self {
            accounts: Accounts::derive(admin.pubkey()),
            rpc,
            admin,
            fixture: serde_json::from_str(FIXTURE)?,
            plan,
            frames: Vec::new(),
            resolved: false,
            transactions: 0,
        })
    }

    fn run(&mut self, tell: &dyn Fn(Stage)) -> Result<Replay> {
        self.verify_fixture(&self.fixture.clone())?;
        self.verify_fixture(&serde_json::from_str(VENUE_FIXTURE)?)?;
        self.prepare()?;
        self.create_venue()?;
        self.create_trader_accounts()?;
        self.call(
            "surfnet_setTokenAccount",
            json!([TREASURY, USDC, {"amount": TREASURY_AMOUNT}, TOKEN]),
        )?;
        let (update_slot, update_time) = self.recorded("update")?;
        self.set_clock(update_time, update_slot)?;
        let opening = self.recorded_instruction("update")?;
        self.transact(opening)?;
        let count = self.plan.steps.len();
        for index in 0..count {
            let action = self.plan.steps[index].action;
            tell(Stage::Step {
                index,
                count,
                action,
            });
            self.step(index, update_slot, update_time)?;
        }
        tell(Stage::Resolving);
        if self.plan.resolution == Outcome::Yes {
            self.open_above_close()?;
        }
        self.finish()?;
        tell(Stage::Settled);
        let replay = self.document(self.frames.clone())?;
        self.audit(&replay)?;
        Ok(replay)
    }

    /// One authored step: write its quote, then observe or trade on it.
    fn step(&mut self, index: usize, update_slot: u64, update_time: i64) -> Result<()> {
        let step = self.plan.steps[index].clone();
        let slot = update_slot + index as u64 + 1;
        self.set_clock(update_time, slot)?;
        let mut quote = self.synthetic_quote(slot)?;
        let price = u128::from(step.yes_price_ppm) * PRICE_ONE / PPM;
        quote[272..288].copy_from_slice(&price.to_le_bytes());
        self.write_pool(&quote)?;
        if index == 0 {
            let frame = self.frame(Action::Observe, None)?;
            self.frames.push(frame);
        }
        let (side, buying, action) = match step.action {
            scenario::Action::Observe => {
                if index > 0 {
                    let frame = self.frame(Action::Observe, None)?;
                    self.frames.push(frame);
                }
                return self.audit(&self.document(self.frames.clone())?);
            }
            scenario::Action::BuyYes => (Outcome::Yes, true, Action::BuyYes),
            scenario::Action::SellYes => (Outcome::Yes, false, Action::SellYes),
            scenario::Action::BuyNo => (Outcome::No, true, Action::BuyNo),
            scenario::Action::SellNo => (Outcome::No, false, Action::SellNo),
        };
        let swap = self.swap(side, buying, step.amount_atoms, step.minimum_output_atoms);
        self.trade(swap, action)?;
        self.assert_collateral()
    }

    /// Simulate, audit the simulated balances, send exactly that
    /// transaction, then check what confirmed matches what was audited.
    fn trade(&mut self, instruction: Instruction, action: Action) -> Result<()> {
        let transaction = self.sign(instruction)?;
        let addresses: Vec<String> = self.observed_addresses();
        let simulation = self.call(
            "simulateTransaction",
            json!([transaction, {"encoding": "base64", "sigVerify": true,
                "accounts": {"encoding": "base64", "addresses": addresses}}]),
        )?;
        let value = &simulation["value"];
        if !value["err"].is_null() {
            return Err(Error::Prediction(format!(
                "the {} trade failed in simulation: {}",
                action_name(action),
                value["err"]
            )));
        }
        let observed = self.simulated_accounts(value, &transaction)?;
        let proposed = self.frame(action, Some(&observed))?;
        let mut candidate = self.frames.clone();
        candidate.push(proposed.clone());
        self.audit(&self.document(candidate)?)?;
        self.send(&transaction)?;
        let actual = self.frame(action, None)?;
        if actual != proposed {
            return Err(Error::Prediction(
                "confirmed balances differ from the audited simulation".into(),
            ));
        }
        self.frames.push(actual);
        self.audit(&self.document(self.frames.clone())?)
    }

    /// The simulation's view of each observed account. Surfpool omits an
    /// account the transaction doesn't load; only such an account may keep
    /// its state from before the transaction.
    fn simulated_accounts(&self, value: &Value, transaction: &str) -> Result<Vec<Value>> {
        let observed = value["accounts"]
            .as_array()
            .filter(|accounts| accounts.len() == self.accounts.observed().len())
            .ok_or_else(|| Error::Prediction("simulation omitted account observations".into()))?;
        let loaded = loaded_keys(transaction)?;
        let mut accounts = Vec::with_capacity(observed.len());
        for (address, account) in self.accounts.observed().iter().zip(observed) {
            if !account.is_null() {
                accounts.push(account.clone());
            } else if loaded.contains(address) {
                return Err(Error::Prediction(format!(
                    "simulation omitted {address}, which the trade loads"
                )));
            } else {
                accounts.push(self.account(&address.to_string())?);
            }
        }
        Ok(accounts)
    }

    fn observed_addresses(&self) -> Vec<String> {
        self.accounts
            .observed()
            .iter()
            .map(Pubkey::to_string)
            .collect()
    }
}

fn action_name(action: Action) -> String {
    serde_json::to_value(action)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// The accounts a signed, base64 transaction this fixture built loads: a v1
/// one names them all itself.
fn loaded_keys(encoded: &str) -> Result<Vec<Pubkey>> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|e| Error::Prediction(format!("an encoded transaction: {e}")))?;
    let transaction: VersionedTransaction = wincode::deserialize(&bytes)
        .map_err(|e| Error::Prediction(format!("an encoded transaction: {e}")))?;
    if transaction
        .message
        .address_table_lookups()
        .is_some_and(|l| !l.is_empty())
    {
        return Err(Error::Prediction("a transaction with lookup tables".into()));
    }
    Ok(transaction.message.static_account_keys().to_vec())
}

/// Frames, chain reads and the mandate's audit.
impl Market {
    /// What the trader holds now, or as `observed` (a simulation's view of
    /// [`Accounts::observed`], in order) says it would.
    fn frame(&self, action: Action, observed: Option<&[Value]>) -> Result<Frame> {
        let addresses = self.accounts.observed();
        let mut amounts = [0_u64; 6];
        for (index, address) in addresses.iter().enumerate() {
            let data = match observed {
                Some(accounts) => decode(&accounts[index])?,
                None => self.data(&address.to_string())?,
            };
            if data.len() < 165 {
                return Err(Error::Prediction(format!(
                    "{address} isn't a token account"
                )));
            }
            amounts[index] = u64_at(&data, 64);
        }
        let clock = self.data(CLOCK)?;
        let pool = self.data(&self.accounts.pool.to_string())?;
        let [cash, yes, no, collateral, venue_cash, treasury] = amounts;
        let (phase, yes_price_ppm, quote_slot) = if self.resolved {
            let winner = self.plan.resolution;
            (Phase::Resolved { winner }, None, None)
        } else {
            let price = u128::from_le_bytes(pool[272..288].try_into().expect("16 bytes"));
            let ppm = u32::try_from(price * PPM / PRICE_ONE)
                .map_err(|_| Error::Prediction("the pool's price is above one".into()))?;
            (Phase::Open, Some(ppm), Some(u64_at(&pool, 264)))
        };
        Ok(Frame {
            slot: u64_at(&clock, 0),
            action,
            phase,
            yes_price_ppm,
            quote_slot,
            cash_atoms: cash,
            yes_atoms: yes,
            no_atoms: no,
            treasury_atoms: treasury,
            venue_cash_atoms: venue_cash,
            collateral_atoms: collateral,
        })
    }

    fn document(&self, frames: Vec<Frame>) -> Result<Replay> {
        let (_, opens_at) = self.recorded("update")?;
        let (_, closes_at) = self.recorded("resolve")?;
        let reference =
            |mint: &Pubkey| serde_json::from_value(json!(format!("forecast-pmm:spot:{mint}")));
        Ok(Replay {
            schema: Schema::V1,
            contract: Contract {
                id: self.accounts.market.to_string(),
                question: "Will the closing observation exceed the opening observation?".into(),
                issuer: ISSUER.into(),
                collateral_mint: USDC.into(),
                yes_mint: self.accounts.yes_mint.to_string(),
                no_mint: self.accounts.no_mint.to_string(),
                decimals: 6,
                opens_at,
                closes_at,
            },
            listing: Listing {
                venue: "forecast-pmm".into(),
                market: self.accounts.pool.to_string(),
                yes: reference(&self.accounts.yes_mint)?,
                no: reference(&self.accounts.no_mint)?,
            },
            synthetic_quotes: true,
            mandate: self.plan.mandate.clone(),
            frames,
        })
    }

    /// Fail unless `replay` is valid evidence its mandate allows.
    fn audit(&self, replay: &Replay) -> Result<()> {
        replay.validate().map_err(Error::Prediction)?;
        let outcome = replay.audit().map_err(Error::Prediction)?;
        if !outcome.is_compliant() {
            return Err(Error::Prediction(format!(
                "the mandate refuses this trade: {}",
                serde_json::to_string(&outcome)?
            )));
        }
        Ok(())
    }

    fn call(&self, method: &'static str, params: Value) -> Result<Value> {
        chain::call(&self.rpc, method, params)
    }

    fn account(&self, address: &str) -> Result<Value> {
        let reply = self.call("getAccountInfo", json!([address, {"encoding": "base64"}]))?;
        let value = reply["value"].clone();
        if value.is_null() {
            return Err(Error::Prediction(format!(
                "fixture account {address} is missing"
            )));
        }
        Ok(value)
    }

    fn data(&self, address: &str) -> Result<Vec<u8>> {
        decode(&self.account(address)?)
    }

    /// A recorded issuer instruction's slot and unix time.
    fn recorded(&self, name: &str) -> Result<(u64, i64)> {
        let record = &self.fixture[name];
        match (record["slot"].as_u64(), record["timestamp"].as_i64()) {
            (Some(slot), Some(time)) => Ok((slot, time)),
            _ => Err(Error::Prediction(format!(
                "fixture {name} has no slot and time"
            ))),
        }
    }

    fn verify_fixture(&self, fixture: &Value) -> Result<()> {
        let hashes = fixture["snapshot_data_sha256"]
            .as_object()
            .ok_or_else(|| Error::Prediction("fixture lists no account hashes".into()))?;
        for (address, expected) in hashes {
            let found = hex(&Sha256::digest(self.data(address)?));
            if Some(found.as_str()) != expected.as_str() {
                return Err(Error::Prediction(format!(
                    "fixture account {address} changed"
                )));
            }
        }
        Ok(())
    }
}

fn decode(account: &Value) -> Result<Vec<u8>> {
    let text = account["data"][0]
        .as_str()
        .ok_or_else(|| Error::Prediction("an account without base64 data".into()))?;
    base64::engine::general_purpose::STANDARD
        .decode(text)
        .map_err(|e| Error::Prediction(format!("account data: {e}")))
}

fn u64_at(data: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(data[offset..offset + 8].try_into().expect("eight bytes"))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Transactions and the clock.
impl Market {
    /// Pause the clock at `slot` and `time`, so recorded reports replay.
    fn set_clock(&self, time: i64, slot: u64) -> Result<()> {
        self.call("surfnet_pauseClock", json!([]))?;
        self.call(
            "surfnet_timeTravel",
            json!([{"absoluteSlotAt": {"slot": slot, "timestamp": time * 1000}}]),
        )?;
        let clock = self.data(CLOCK)?;
        let observed_time = i64::from_le_bytes(clock[32..40].try_into().expect("eight bytes"));
        if u64_at(&clock, 0) != slot || observed_time != time {
            return Err(Error::Prediction("the surfnet's clock didn't move".into()));
        }
        Ok(())
    }

    /// `instruction` after a compute limit unique to this transaction, so
    /// two identical instructions under a paused clock don't share a
    /// signature; signed and base64-encoded.
    fn sign(&mut self, instruction: Instruction) -> Result<String> {
        self.transactions += 1;
        if self.transactions > TRANSACTIONS_MAX {
            return Err(Error::Prediction(
                "the fixture sent too many transactions".into(),
            ));
        }
        let mut limit = vec![2_u8];
        limit.extend_from_slice(&(500_000 + self.transactions).to_le_bytes());
        let budget = Instruction::new_with_bytes(key(COMPUTE_BUDGET), &limit, vec![]);
        let reply = self.call("getLatestBlockhash", json!([]))?;
        let blockhash: Hash = reply["value"]["blockhash"]
            .as_str()
            .and_then(|text| text.parse().ok())
            .ok_or_else(|| Error::Prediction("no latest blockhash".into()))?;
        // v1, its limit lifted into the config: each limit differs, so
        // each signature does.
        let message = mtx_kit::chain::compile_message(
            &self.admin.pubkey(),
            &[budget, instruction],
            &[],
            blockhash,
        )
        .map_err(|e| Error::Prediction(format!("compiling a transaction: {e}")))?;
        let transaction = VersionedTransaction::try_new(message, &[&self.admin])
            .map_err(|e| Error::Prediction(format!("signing a transaction: {e}")))?;
        let wire = wincode::serialize(&transaction)
            .map_err(|e| Error::Prediction(format!("encoding a transaction: {e}")))?;
        Ok(base64::engine::general_purpose::STANDARD.encode(wire))
    }

    /// Simulate, then send, `instruction`; fail unless it succeeds.
    fn transact(&mut self, instruction: Instruction) -> Result<()> {
        let transaction = self.sign(instruction)?;
        let simulation = self.call(
            "simulateTransaction",
            json!([transaction, {"encoding": "base64", "sigVerify": true}]),
        )?;
        if !simulation["value"]["err"].is_null() {
            return Err(Error::Prediction(format!(
                "a fixture transaction failed in simulation: {}",
                simulation["value"]["err"]
            )));
        }
        self.send(&transaction)
    }

    /// Send a simulated transaction and wait for its processed receipt.
    fn send(&self, transaction: &str) -> Result<()> {
        let signature = self.call(
            "sendTransaction",
            json!([transaction, {"encoding": "base64", "skipPreflight": false}]),
        )?;
        for _ in 0..RECEIPT_POLLS_MAX {
            let receipt = self.call(
                "getTransaction",
                json!([signature, {"encoding": "json", "commitment": "processed",
                    "maxSupportedTransactionVersion": 1}]),
            )?;
            if !receipt.is_null() {
                if !receipt["meta"]["err"].is_null() {
                    return Err(Error::Prediction(format!(
                        "a fixture transaction failed: {}",
                        receipt["meta"]["err"]
                    )));
                }
                return Ok(());
            }
            std::thread::sleep(RECEIPT_POLL);
        }
        Err(Error::Prediction(
            "a fixture transaction never confirmed".into(),
        ))
    }
}

/// The issuer and venue lifecycle.
impl Market {
    /// Fund the trader and create the issuer's market from its recorded
    /// instruction.
    fn prepare(&mut self) -> Result<()> {
        let owner = self.accounts.owner.to_string();
        self.call(
            "surfnet_setAccount",
            json!([owner, {"lamports": 100_000_000_000_u64}]),
        )?;
        let (slot, time) = self.recorded("create")?;
        self.set_clock(time, slot)?;
        let create = self.recorded_instruction("create")?;
        self.transact(create)?;
        // Seed collateral and empty outcome accounts, never outcome balances.
        let mints = [
            (USDC.to_string(), START_USDC, TOKEN),
            (self.accounts.yes_mint.to_string(), 0, TOKEN_2022),
            (self.accounts.no_mint.to_string(), 0, TOKEN_2022),
        ];
        for (mint, amount, program) in mints {
            self.call(
                "surfnet_setTokenAccount",
                json!([owner, mint, {"amount": amount}, program]),
            )?;
        }
        if self.token_amount(&self.accounts.caller_settlement)? != START_USDC {
            return Err(Error::Prediction("the trader wasn't funded".into()));
        }
        Ok(())
    }

    /// A recorded issuer instruction, its accounts resolved for this run.
    fn recorded_instruction(&self, name: &str) -> Result<Instruction> {
        let record = &self.fixture[name];
        let mut data = record["data_hex"]
            .as_str()
            .and_then(unhex)
            .ok_or_else(|| Error::Prediction(format!("fixture {name} has no data")))?;
        if name == "create" {
            data[8..16].copy_from_slice(&self.accounts.market_id);
        }
        let entries = record["accounts"]
            .as_array()
            .ok_or_else(|| Error::Prediction(format!("fixture {name} has no accounts")))?;
        let mut metas = Vec::with_capacity(entries.len());
        for entry in entries {
            let address = self
                .accounts
                .named(entry["name"].as_str().unwrap_or_default())?;
            let signer = entry["signer"].as_bool().unwrap_or(false);
            metas.push(match entry["writable"].as_bool().unwrap_or(false) {
                true => AccountMeta::new(address, signer),
                false => AccountMeta::new_readonly(address, signer),
            });
        }
        Ok(Instruction::new_with_bytes(key(ISSUER), &data, metas))
    }

    /// Point the treasury at the synthetic admin and create the venue's pool.
    fn create_venue(&mut self) -> Result<()> {
        let mut treasury = self.data(TREASURY)?;
        if treasury.len() != 128 || &treasury[..8] != b"PREDTRS\0" {
            return Err(Error::Prediction(
                "the venue treasury isn't the fixture's".into(),
            ));
        }
        treasury[16..48].copy_from_slice(self.accounts.owner.as_ref());
        treasury[80..96].fill(0);
        self.call(
            "surfnet_setAccount",
            json!([TREASURY, {"data": hex(&treasury)}]),
        )?;
        let a = &self.accounts;
        let names = [
            a.owner,
            a.owner,
            a.owner,
            key(TREASURY),
            a.pool,
            a.market,
            a.yes_mint,
            a.no_mint,
            a.venue_yes,
            a.venue_no,
            a.venue_settlement,
            key(USDC),
            key(SYSTEM),
            key(TOKEN_2022),
            key(TOKEN),
            key(ASSOCIATED_TOKEN),
            key(ISSUER),
            a.opt_out,
        ];
        // Market index 1 and the admin as metadata key are synthetic; the
        // venue's default fees are unchanged.
        let mut data = vec![2_u8];
        data.extend_from_slice(&1_u32.to_le_bytes());
        data.extend_from_slice(a.owner.as_ref());
        data.extend_from_slice(&[0xff; 4]);
        let create = self.venue_instruction(data, &names, &[0, 1, 3, 4, 8, 9, 10, 17]);
        self.transact(create)?;
        if self.data(&self.accounts.pool.to_string())?.len() != POOL_BYTES {
            return Err(Error::Prediction("the venue made no pool".into()));
        }
        Ok(())
    }

    /// Replace the issuer fixture's minimal outcome accounts with real
    /// Token-2022 associated accounts.
    fn create_trader_accounts(&mut self) -> Result<()> {
        let sides = [
            (self.accounts.caller_yes, self.accounts.yes_mint),
            (self.accounts.caller_no, self.accounts.no_mint),
        ];
        for (account, mint) in sides {
            if self.token_amount(&account)? != 0 {
                return Err(Error::Prediction(
                    "the trader already holds outcome tokens".into(),
                ));
            }
            self.call(
                "surfnet_setAccount",
                json!([account.to_string(), {"lamports": 0, "owner": SYSTEM, "data": ""}]),
            )?;
            let owner = self.accounts.owner;
            let metas = vec![
                AccountMeta::new(owner, true),
                AccountMeta::new(account, false),
                AccountMeta::new_readonly(owner, false),
                AccountMeta::new_readonly(mint, false),
                AccountMeta::new_readonly(key(SYSTEM), false),
                AccountMeta::new_readonly(key(TOKEN_2022), false),
            ];
            let create = Instruction::new_with_bytes(key(ASSOCIATED_TOKEN), &[1], metas);
            self.transact(create)?;
        }
        Ok(())
    }

    /// Resolve with the recorded report, redeem what won, settle the venue.
    fn finish(&mut self) -> Result<()> {
        let (slot, time) = self.recorded("resolve")?;
        self.set_clock(time, slot)?;
        let resolve = self.recorded_instruction("resolve")?;
        self.transact(resolve)?;
        self.resolved = true;
        let frame = self.frame(Action::Resolve, None)?;
        let winner = self.plan.resolution;
        let won = match winner {
            Outcome::Yes => frame.yes_atoms,
            Outcome::No => frame.no_atoms,
        };
        self.frames.push(frame);
        if won > 0 {
            let redeem = self.redeem(winner, won);
            self.transact(redeem)?;
            let frame = self.frame(Action::Redeem, None)?;
            self.frames.push(frame);
        }
        // The venue checks a u16 YES payout in basis points against the
        // issuer's: YES is 10,000, NO is zero.
        let payout_bps: u16 = if winner == Outcome::Yes { 10_000 } else { 0 };
        let issuer = self.data(&self.accounts.market.to_string())?;
        if u16::from_le_bytes([issuer[592], issuer[593]]) != payout_bps {
            return Err(Error::Prediction("the issuer resolved another way".into()));
        }
        let mut data = vec![6_u8];
        data.extend_from_slice(&payout_bps.to_le_bytes());
        let settle = self.settlement(data);
        self.transact(settle)?;
        let frame = self.frame(Action::Settle, None)?;
        let emptied = frame.collateral_atoms == 0 && frame.venue_cash_atoms == 0;
        self.frames.push(frame);
        self.assert_collateral()?;
        if !emptied {
            return Err(Error::Prediction(
                "settlement left collateral behind".into(),
            ));
        }
        Ok(())
    }

    /// Make YES win: override the market's opening price above the closing
    /// report, then let a slot apply it.
    fn open_above_close(&mut self) -> Result<()> {
        const TEMPLATE: &str = "jupiter-forecast-opening-price";
        const OPENING_PRICE: i128 = 1_000_000_000_000_000_000;
        let clock = self.data(CLOCK)?;
        let market = self.accounts.market.to_string();
        let mut expected = self.data(&market)?;
        if expected.len() != 676 || hex(&expected[..8]) != "dbbed53700e3c69a" {
            return Err(Error::Prediction("the market isn't the fixture's".into()));
        }
        expected[70..86].copy_from_slice(&OPENING_PRICE.to_le_bytes());
        self.call(
            "surfnet_registerScenario",
            json!([{"id": TEMPLATE, "name": TEMPLATE, "description": "Offline Forecast proof",
                "tags": [], "overrides": [{"id": TEMPLATE, "templateId": TEMPLATE,
                "values": {"opening_price": OPENING_PRICE.to_string()},
                "scenarioRelativeSlot": 1, "enabled": true, "fetchBeforeUse": false,
                "account": {"pubkey": market}}]}]),
        )?;
        self.call("surfnet_resumeClock", json!([]))?;
        let applied = self.wait_for(&market, &expected);
        // Slots ran to apply the override; the next issuer transaction must
        // still see a known slot and time.
        let time = i64::from_le_bytes(clock[32..40].try_into().expect("eight bytes"));
        self.set_clock(time, u64_at(&clock, 0) + OVERRIDE_SLOT_ADVANCE)?;
        applied
    }

    fn wait_for(&self, address: &str, expected: &[u8]) -> Result<()> {
        for _ in 0..OVERRIDE_POLLS_MAX {
            if self.data(address)? == expected {
                return Ok(());
            }
            std::thread::sleep(OVERRIDE_POLL);
        }
        Err(Error::Prediction(
            "the opening-price override never applied".into(),
        ))
    }
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).ok())
        .collect()
}

/// Venue instructions and quotes.
impl Market {
    fn venue_instruction(
        &self,
        data: Vec<u8>,
        names: &[Pubkey],
        writable: &[usize],
    ) -> Instruction {
        assert!(
            (1..=18).contains(&names.len()),
            "a venue instruction's accounts"
        );
        assert!(writable.iter().all(|index| *index < names.len()));
        let metas = names
            .iter()
            .enumerate()
            .map(|(index, address)| {
                let signer = *address == self.accounts.owner;
                match writable.contains(&index) {
                    true => AccountMeta::new(*address, signer),
                    false => AccountMeta::new_readonly(*address, signer),
                }
            })
            .collect();
        Instruction::new_with_bytes(key(VENUE), &data, metas)
    }

    fn swap(&self, side: Outcome, buying: bool, amount: u64, minimum: u64) -> Instruction {
        let a = &self.accounts;
        let (outcome, account) = match side {
            Outcome::Yes => (0_u8, a.caller_yes),
            Outcome::No => (1_u8, a.caller_no),
        };
        let names = [
            a.owner,
            a.caller_settlement,
            account,
            a.pool,
            a.venue_yes,
            a.venue_no,
            a.venue_settlement,
            key(TREASURY),
            a.treasury_vault,
            key(ISSUER),
            a.market,
            a.collateral_vault,
            a.yes_mint,
            a.no_mint,
            key(TOKEN_2022),
            key(TOKEN),
            key(USDC),
            a.market_authority,
        ];
        let mut data = vec![5_u8];
        data.extend_from_slice(&amount.to_le_bytes());
        data.extend_from_slice(&[outcome, u8::from(buying)]);
        data.extend_from_slice(&minimum.to_le_bytes());
        let writable: Vec<usize> = (0..14).filter(|index| *index != 9).collect();
        self.venue_instruction(data, &names, &writable)
    }

    fn settlement(&self, data: Vec<u8>) -> Instruction {
        let a = &self.accounts;
        let names = [
            a.owner,
            key(TREASURY),
            a.pool,
            a.venue_yes,
            a.venue_no,
            a.venue_settlement,
            a.treasury_vault,
            key(ISSUER),
            a.market,
            a.collateral_vault,
            a.yes_mint,
            a.no_mint,
            key(TOKEN_2022),
            key(TOKEN),
            key(USDC),
            a.market_authority,
        ];
        let writable: Vec<usize> = (0..12).filter(|index| *index != 7).collect();
        self.venue_instruction(data, &names, &writable)
    }

    /// The issuer's `redeem_winnings` for `amount` of `side`.
    fn redeem(&self, side: Outcome, amount: u64) -> Instruction {
        let a = &self.accounts;
        let (outcome, mint, account) = match side {
            Outcome::Yes => (0_u8, a.yes_mint, a.caller_yes),
            Outcome::No => (1_u8, a.no_mint, a.caller_no),
        };
        let mut data = Sha256::digest(b"global:redeem_winnings")[..8].to_vec();
        data.push(outcome);
        data.extend_from_slice(&amount.to_le_bytes());
        let metas = vec![
            AccountMeta::new(a.owner, true),
            AccountMeta::new(a.market, false),
            AccountMeta::new_readonly(a.market_authority, false),
            AccountMeta::new(key(USDC), false),
            AccountMeta::new(mint, false),
            AccountMeta::new(account, false),
            AccountMeta::new(a.caller_settlement, false),
            AccountMeta::new(a.collateral_vault, false),
            AccountMeta::new_readonly(key(TOKEN), false),
            AccountMeta::new_readonly(key(TOKEN_2022), false),
        ];
        Instruction::new_with_bytes(key(ISSUER), &data, metas)
    }

    /// The pool with a deterministic book: equal capacity on each of ten
    /// levels per side, quoted at `slot`. Synthetic inputs, not a claim
    /// about the live venue's liquidity.
    fn synthetic_quote(&self, slot: u64) -> Result<Vec<u8>> {
        let mut data = self.data(&self.accounts.pool.to_string())?;
        if data.len() != POOL_BYTES || &data[..8] != POOL_TAG {
            return Err(Error::Prediction("the pool isn't the venue's".into()));
        }
        for (offset, value) in [
            (240, TREASURY_AMOUNT),
            (264, slot),
            (296, slot - 1),
            (1024, TREASURY_AMOUNT),
        ] {
            data[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
        }
        let level = 1000_u64 + (1000 << 32);
        for side in [304, 464, 656, 816] {
            for index in 0..10 {
                let at = side + 16 * index;
                data[at..at + 8].copy_from_slice(&level.to_le_bytes());
                data[at + 8..at + 16].fill(0);
            }
        }
        data[272..288].copy_from_slice(&(PRICE_ONE / 2).to_le_bytes());
        data[984..1016].fill(0);
        Ok(data)
    }

    fn write_pool(&self, data: &[u8]) -> Result<()> {
        assert_eq!(data.len(), POOL_BYTES, "a pool's size");
        let pool = self.accounts.pool.to_string();
        self.call("surfnet_setAccount", json!([pool, {"data": hex(data)}]))?;
        let written = self.account(&pool)?;
        if written["owner"] != VENUE || decode(&written)? != data {
            return Err(Error::Prediction("the pool's quote didn't take".into()));
        }
        Ok(())
    }

    fn token_amount(&self, address: &Pubkey) -> Result<u64> {
        let data = self.data(&address.to_string())?;
        if data.len() < 165 {
            return Err(Error::Prediction(format!(
                "{address} isn't a token account"
            )));
        }
        Ok(u64_at(&data, 64))
    }

    /// USDC is conserved across the trader, issuer and venue.
    fn assert_collateral(&self) -> Result<()> {
        let a = &self.accounts;
        let mut total = 0_u64;
        for address in [
            a.caller_settlement,
            a.collateral_vault,
            a.venue_settlement,
            a.treasury_vault,
        ] {
            total = total.saturating_add(self.token_amount(&address)?);
        }
        if total != TOTAL_COLLATERAL {
            return Err(Error::Prediction(format!(
                "USDC isn't conserved: {total} atoms, not {TOTAL_COLLATERAL}"
            )));
        }
        Ok(())
    }
}
