//! Probing prop AMMs for lag ([`PropProbeSpec`]): evidence only, never a
//! send.
//!
//! A prop AMM prices from maker-controlled state with no public curve, so
//! the only exact quote is its program's own execution. Each pass, for each
//! probed token, the probe asks a router for two direct legs (a prop-AMM
//! buy and a curve-AMM sell, then the reverse), compiles both legs into one
//! transaction, and simulates it against the node's bank. The settlement
//! account's change across the simulation is the cycle's exact result at
//! that bank: a positive one means the prop AMM's price lagged the curve
//! AMMs' by more than both legs' fees. The router only shapes instructions;
//! the evidence is the node's execution. Nothing is signed or sent: the
//! simulation skips signature verification.

use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
    time::Duration,
};

use mtx_core::reactive::PropProbeSpec;
use mtx_kit::chain::{InstructionGroup, MAX_TRANSACTION_SIZE, TransactionPlan};
use serde_json::Value;
use solana_pubkey::Pubkey;
use solana_signer::Signer;
use solana_transaction::{
    AccountMeta, Hash, Instruction, Signature, versioned::VersionedTransaction,
};

use super::{desk::Config, discovery::Watchlist};

/// One router call's wait at most.
const ROUTER_TIMEOUT: Duration = Duration::from_secs(5);
/// A response read at most: a swap-instructions answer is about 20 KiB.
const RESPONSE_BYTES_MAX: usize = 256 * 1024;
/// The sell leg sells slightly less than the buy is quoted to return, so a
/// buy that returns a little less at the bank still covers it: 2 bp.
const SELL_MARGIN_BPS: u64 = 2;
/// The slippage a leg's router minimum allows, in bps: with none, a leg
/// that returns a hair less at the bank than the router quoted fails on the
/// router's own minimum, and the probe learns nothing. The result is read
/// from the settlement balance, so the minimum only has to let it run.
const LEG_SLIPPAGE_BPS: u32 = 100;
/// Instructions taken from one leg at most: a router leg is a few setup
/// instructions and one swap.
const LEG_INSTRUCTIONS_MAX: usize = 8;
/// Accounts one instruction carries at most: a routed swap names ~40.
const INSTRUCTION_ACCOUNTS_MAX: usize = 96;
/// Lookup tables kept once read: a probe's legs reuse a few.
const TABLES_CACHED_MAX: usize = 64;
/// Lookup tables one cycle compiles against at most.
const CYCLE_TABLES_MAX: usize = 8;
/// The compute limit a probe cycle asks for: Solana's per-transaction most.
const CYCLE_COMPUTE_UNITS: u32 = 1_400_000;
/// A failure reason logged at most, in characters.
const REASON_CHARS_MAX: usize = 120;

/// What one direction of one token's probe found.
#[derive(Debug)]
struct Probe {
    profit_lamports: i64,
    prop_venue: String,
    curve_venue: String,
    context_slot: Option<u64>,
    units: Option<u64>,
}

/// Run the probe until the strategy is gone.
pub async fn run(config: Arc<Config>, list: Arc<RwLock<Watchlist>>, spec: PropProbeSpec) {
    let http = match reqwest::Client::builder().timeout(ROUTER_TIMEOUT).build() {
        Ok(http) => http,
        Err(error) => {
            tracing::error!(strategy = %config.name, %error, "the prop probe has no HTTP client");
            return;
        }
    };
    let pinned: Vec<Pubkey> = spec
        .tokens
        .iter()
        .filter_map(|mint| mint.parse().ok())
        .collect();
    let mut tables: HashMap<Pubkey, Arc<Vec<Pubkey>>> = HashMap::new();
    let wallet = config.keypair.pubkey();
    let settlement_account = mtx_kit::token::associated_token_address(
        &wallet,
        &config.settlement,
        &mtx_kit::token::TOKEN_PROGRAM_ID,
    );
    loop {
        tokio::time::sleep(Duration::from_millis(spec.every_ms)).await;
        if (config.running)().is_none() {
            return;
        }
        let mut tokens = pinned.clone();
        tokens.extend(busiest(
            &list,
            usize::try_from(spec.watched_tokens_max).unwrap_or(0),
        ));
        tokens.dedup();
        let (mut probed, mut lagged, mut refused) = (0u32, 0u32, HashMap::<String, u32>::new());
        for token in tokens {
            for (prop_first, direction) in [
                (true, "prop buy, curve sell"),
                (false, "curve buy, prop sell"),
            ] {
                probed += 1;
                match probe(
                    &config,
                    &spec,
                    &http,
                    &mut tables,
                    settlement_account,
                    token,
                    prop_first,
                )
                .await
                {
                    Ok(found) => {
                        if found.profit_lamports > 0 {
                            lagged += 1;
                        }
                        tracing::info!(strategy = %config.name, %token, direction,
                            input_lamports = spec.input_lamports, profit_lamports = found.profit_lamports,
                            profit_bps = found.profit_lamports.saturating_mul(10_000) / i64::try_from(spec.input_lamports).unwrap_or(i64::MAX),
                            prop_venue = %found.prop_venue, curve_venue = %found.curve_venue,
                            context_slot = found.context_slot, units = found.units,
                            "prop probe");
                    }
                    Err(reason) => *refused.entry(reason).or_default() += 1,
                }
            }
        }
        tracing::info!(strategy = %config.name, probed, lagged,
            refused = %serde_json::to_string(&refused).unwrap_or_default(), "prop probe pass");
    }
}

/// The busiest watched tokens, by sightings.
fn busiest(list: &RwLock<Watchlist>, count: usize) -> Vec<Pubkey> {
    let list = list.read().expect("watch list never poisoned");
    let mut tokens: Vec<(u64, Pubkey)> = list
        .tokens()
        .map(|token| (token.sightings, token.mint))
        .collect();
    tokens.sort_by_key(|token| std::cmp::Reverse(token.0));
    tokens
        .into_iter()
        .take(count)
        .map(|(_, mint)| mint)
        .collect()
}

/// One direction of one token's cycle, simulated at the node's bank.
async fn probe(
    config: &Config,
    spec: &PropProbeSpec,
    http: &reqwest::Client,
    tables: &mut HashMap<Pubkey, Arc<Vec<Pubkey>>>,
    settlement_account: Pubkey,
    token: Pubkey,
    prop_first: bool,
) -> Result<Probe, String> {
    let (buy_venues, sell_venues) = if prop_first {
        (&spec.prop_venues, &spec.curve_venues)
    } else {
        (&spec.curve_venues, &spec.prop_venues)
    };
    let settlement = config.settlement;
    let buy = quote(
        http,
        &spec.router_url,
        &settlement,
        &token,
        spec.input_lamports,
        buy_venues,
    )
    .await?;
    let bought = amount(&buy, "outAmount")?;
    let selling = bought.saturating_mul(10_000 - SELL_MARGIN_BPS) / 10_000;
    if selling == 0 {
        return Err("the buy returns nothing".into());
    }
    let sell = quote(
        http,
        &spec.router_url,
        &token,
        &settlement,
        selling,
        sell_venues,
    )
    .await?;
    let wallet = config.keypair.pubkey();
    let (buy_instructions, mut table_keys) =
        instructions(http, &spec.router_url, &buy, &wallet).await?;
    let (sell_instructions, sell_tables) =
        instructions(http, &spec.router_url, &sell, &wallet).await?;
    table_keys.extend(sell_tables);
    table_keys.sort();
    table_keys.dedup();
    if table_keys.len() > CYCLE_TABLES_MAX {
        return Err("the legs name too many lookup tables".into());
    }
    let mut lookups = Vec::with_capacity(table_keys.len());
    for key in table_keys {
        let addresses = match tables.get(&key) {
            Some(addresses) => addresses.clone(),
            None => {
                let table = mtx_kit::chain::lookup::lookup_table(config.reads.as_ref(), &key)
                    .await
                    .map_err(|_| "a leg's lookup table can't be read".to_string())?;
                let addresses = Arc::new(table.addresses);
                if tables.len() < TABLES_CACHED_MAX {
                    tables.insert(key, addresses.clone());
                }
                addresses
            }
        };
        lookups.push(mtx_kit::chain::AddressLookupTableAccount {
            key,
            addresses: addresses.to_vec(),
        });
    }
    let mut all = buy_instructions;
    all.extend(sell_instructions);
    let plan = TransactionPlan::from_group(
        &InstructionGroup::new("prop probe", all),
        CYCLE_COMPUTE_UNITS,
    )
    .with_lookup_tables(&lookups);
    if plan.serialized_size(&wallet) > MAX_TRANSACTION_SIZE {
        return Err("the cycle is past the packet bound".into());
    }
    let message = plan
        .versioned_message(&wallet, Hash::default())
        .map_err(|_| "the cycle doesn't compile".to_string())?;
    let transaction = VersionedTransaction {
        signatures: vec![
            Signature::default();
            usize::from(message.header().num_required_signatures)
        ],
        message,
    };
    let before = config
        .reads
        .get_account(&settlement_account)
        .await
        .map_err(|_| "the settlement account can't be read".to_string())?
        .and_then(|account| mtx_kit::chain::token::token_balance(&account).ok())
        .ok_or("no settlement balance")?;
    let outcome = config
        .reads
        .simulate(&transaction, &[settlement_account])
        .await
        .map_err(|_| "the simulation failed to run".to_string())?;
    if let Some(error) = outcome.error {
        let reason: String = format!("the cycle fails at the bank: {error}")
            .chars()
            .take(REASON_CHARS_MAX)
            .collect();
        return Err(reason);
    }
    let after = outcome
        .accounts
        .first()
        .and_then(|(_, account)| account.as_ref())
        .and_then(|account| mtx_kit::chain::token::token_balance(account).ok())
        .ok_or("the simulation returned no settlement balance")?;
    let label = |value: &Value| {
        value["routePlan"][0]["swapInfo"]["label"]
            .as_str()
            .unwrap_or("unknown")
            .to_string()
    };
    let (prop_venue, curve_venue) = if prop_first {
        (label(&buy), label(&sell))
    } else {
        (label(&sell), label(&buy))
    };
    Ok(Probe {
        profit_lamports: i64::try_from(after).unwrap_or(i64::MAX)
            - i64::try_from(before).unwrap_or(i64::MAX),
        prop_venue,
        curve_venue,
        context_slot: outcome.context_slot,
        units: outcome.units_consumed,
    })
}

/// A direct quote through `venues` only.
async fn quote(
    http: &reqwest::Client,
    base: &str,
    input: &Pubkey,
    output: &Pubkey,
    amount: u64,
    venues: &[String],
) -> Result<Value, String> {
    let url = format!(
        "{base}/quote?inputMint={input}&outputMint={output}&amount={amount}&slippageBps={LEG_SLIPPAGE_BPS}&onlyDirectRoutes=true&dexes={}",
        venues.join(",").replace(' ', "%20")
    );
    let value = get_json(http.get(url)).await?;
    if value.get("outAmount").is_none() {
        return Err("no direct route through those venues".into());
    }
    Ok(value)
}

/// A quote's leg as instructions (setup and swap), and its lookup tables.
async fn instructions(
    http: &reqwest::Client,
    base: &str,
    quote: &Value,
    wallet: &Pubkey,
) -> Result<(Vec<Instruction>, Vec<Pubkey>), String> {
    let body = serde_json::json!({
        "quoteResponse": quote,
        "userPublicKey": wallet.to_string(),
        "wrapAndUnwrapSol": false,
    });
    let value = get_json(http.post(format!("{base}/swap-instructions")).json(&body)).await?;
    parse_leg(&value)
}

/// A swap-instructions answer as setup plus swap instructions (compute
/// budget and cleanup left out: the cycle sets its own limit, and with the
/// settlement token kept wrapped there is nothing to unwrap), and its lookup
/// tables.
pub fn parse_leg(value: &Value) -> Result<(Vec<Instruction>, Vec<Pubkey>), String> {
    let mut out = Vec::new();
    for setup in value["setupInstructions"].as_array().into_iter().flatten() {
        out.push(parse_instruction(setup)?);
    }
    out.push(parse_instruction(&value["swapInstruction"])?);
    if out.len() > LEG_INSTRUCTIONS_MAX {
        return Err("a leg has too many instructions".into());
    }
    let tables = value["addressLookupTableAddresses"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|key| {
            key.as_str()
                .and_then(|key| key.parse().ok())
                .ok_or("a malformed lookup table".to_string())
        })
        .collect::<Result<Vec<Pubkey>, _>>()?;
    Ok((out, tables))
}

fn parse_instruction(value: &Value) -> Result<Instruction, String> {
    let malformed = || "a malformed instruction".to_string();
    let program_id: Pubkey = value["programId"]
        .as_str()
        .and_then(|key| key.parse().ok())
        .ok_or_else(malformed)?;
    let accounts = value["accounts"].as_array().ok_or_else(malformed)?;
    if accounts.len() > INSTRUCTION_ACCOUNTS_MAX {
        return Err("an instruction names too many accounts".into());
    }
    let accounts = accounts
        .iter()
        .map(|account| {
            let pubkey: Pubkey = account["pubkey"]
                .as_str()
                .and_then(|key| key.parse().ok())
                .ok_or_else(malformed)?;
            Ok(AccountMeta {
                pubkey,
                is_signer: account["isSigner"].as_bool().ok_or_else(malformed)?,
                is_writable: account["isWritable"].as_bool().ok_or_else(malformed)?,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    use base64::Engine;
    let data = base64::engine::general_purpose::STANDARD
        .decode(value["data"].as_str().ok_or_else(malformed)?)
        .map_err(|_| malformed())?;
    Ok(Instruction {
        program_id,
        accounts,
        data,
    })
}

fn amount(value: &Value, field: &str) -> Result<u64, String> {
    value[field]
        .as_str()
        .and_then(|amount| amount.parse().ok())
        .ok_or_else(|| format!("no {field} in the quote"))
}

async fn get_json(request: reqwest::RequestBuilder) -> Result<Value, String> {
    let response = request
        .send()
        .await
        .map_err(|_| "the router didn't answer".to_string())?;
    if response.status().as_u16() == 429 {
        return Err("the router's rate limit".into());
    }
    // The router answers 400 for a pair it has no route for.
    if response.status().as_u16() == 400 {
        return Err("no direct route through those venues".into());
    }
    if !response.status().is_success() {
        return Err(format!(
            "the router answered {}",
            response.status().as_u16()
        ));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|_| "the router's answer was cut".to_string())?;
    if bytes.len() > RESPONSE_BYTES_MAX {
        return Err("the router's answer is too large".into());
    }
    serde_json::from_slice(&bytes).map_err(|_| "the router's answer isn't JSON".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A router's swap-instructions answer for a direct WSOL → USDC swap
    /// through a prop AMM, captured on mainnet 2026-12-11 for a synthetic
    /// wallet.
    const FIXTURE: &str = include_str!("../../../tests/fixtures/propprobe/swap-instructions.json");

    #[test]
    fn a_router_leg_parses_into_setup_and_swap_with_its_tables() {
        let value: Value = serde_json::from_str(FIXTURE).unwrap();
        let (instructions, tables) = parse_leg(&value).unwrap();
        assert!(instructions.len() >= 2, "setup and swap");
        let swap = instructions.last().unwrap();
        assert_eq!(
            swap.program_id.to_string(),
            value["swapInstruction"]["programId"].as_str().unwrap()
        );
        assert_eq!(
            swap.accounts.len(),
            value["swapInstruction"]["accounts"]
                .as_array()
                .unwrap()
                .len()
        );
        assert!(!swap.data.is_empty());
        assert_eq!(
            tables.len(),
            value["addressLookupTableAddresses"]
                .as_array()
                .unwrap()
                .len()
        );
        assert!(
            instructions.iter().all(
                |ix| ix.program_id.to_string() != "ComputeBudget111111111111111111111111111111"
            ),
            "the cycle sets its own compute limit"
        );
    }

    #[test]
    fn a_malformed_leg_is_refused_not_guessed() {
        let mut value: Value = serde_json::from_str(FIXTURE).unwrap();
        value["swapInstruction"]["data"] = Value::String("not base64!".into());
        assert!(parse_leg(&value).is_err());
        let mut value: Value = serde_json::from_str(FIXTURE).unwrap();
        value["swapInstruction"]["accounts"][0]["pubkey"] = Value::String("x".into());
        assert!(parse_leg(&value).is_err());
        let mut value: Value = serde_json::from_str(FIXTURE).unwrap();
        let account = value["swapInstruction"]["accounts"][0].clone();
        value["swapInstruction"]["accounts"] =
            Value::Array(vec![account; INSTRUCTION_ACCOUNTS_MAX + 1]);
        assert!(parse_leg(&value).is_err(), "bounded accounts");
    }
}
