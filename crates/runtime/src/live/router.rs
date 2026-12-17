//! Swaps an external router builds (`mtx_core::router`): ask the router
//! for a route, refuse what the strategy's policy or the mints don't
//! allow, assemble the transaction from the router's instructions, and
//! send it through the strategy's guarded chain, the same risk admission
//! and accounting as every send.
//!
//! The router is trusted for the route only. The runtime checks that the
//! quote is for what was asked, that its minimum is what the caller
//! accepts, and that the instructions it returns run only the programs a
//! swap needs, with no signer but the wallet. The minimum is enforced on
//! chain by the router's program: a route that would pay less reverts.
use std::{str::FromStr, time::Duration};

use base64::Engine as _;
use mtx_core::router::{MintExtension, RouterPolicy, RouterSent, RouterSwap};
use mtx_kit::{
    chain::{ChainClient, TransactionPlan},
    token::{Mint, SwapRefusal},
};
use serde::Deserialize;
use solana_keypair::Keypair;
use solana_pubkey::Pubkey;
use solana_signer::Signer as _;
use solana_transaction::{AccountMeta, Instruction};

/// One request to the router, bounded so a slow router can't hold the
/// control task: a quote is stale after a few seconds anyway.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// A 429 is retried this many times, a second apart: the public endpoint
/// allows about one request a second.
const RATE_LIMIT_RETRIES_MAX: u32 = 3;
const RATE_LIMIT_BACKOFF: Duration = Duration::from_secs(1);
/// The most bytes read from one router response: a route's instructions
/// fit in a few kilobytes.
const RESPONSE_BYTES_MAX: usize = 256 * 1024;
/// The most instructions and lookup tables a route may bring, so a
/// response can't make the runtime assemble an unbounded transaction.
const INSTRUCTIONS_MAX: usize = 12;
const LOOKUP_TABLES_MAX: usize = 4;
/// A route's compute limit before simulation tightens it: two or three
/// swaps through a router fit, and the packet's 1.4M cap is the bound.
const COMPUTE_UNIT_LIMIT: u32 = 600_000;
/// The router's own program: the swap instruction must be its.
pub const JUPITER_V6: Pubkey =
    solana_pubkey::pubkey!("JUP6LkbZbjS1jKKwapdHNy74zcZ3tLUZoi5QNyVTaV4");
/// The programs a route's setup and cleanup may run: token accounts, the
/// two token programs and the system program.
const ALLOWED_SETUP_PROGRAMS: [Pubkey; 4] = [
    solana_pubkey::pubkey!("ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL"),
    solana_pubkey::pubkey!("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA"),
    solana_pubkey::pubkey!("TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb"),
    solana_pubkey::pubkey!("11111111111111111111111111111111"),
];

/// Swap as `swap` asks, under `policy`, reading mints and tables from
/// `reader` and sending through `guarded`.
pub async fn swap(
    url: &str,
    reader: &dyn ChainClient,
    guarded: &dyn ChainClient,
    signer: &Keypair,
    policy: &RouterPolicy,
    swap: &RouterSwap,
) -> Result<RouterSent, String> {
    policy.admits(swap)?;
    let input = Pubkey::from_str(&swap.input_mint).map_err(|_| "invalid input mint")?;
    let output = Pubkey::from_str(&swap.output_mint).map_err(|_| "invalid output mint")?;
    check_mints(reader, policy, &[input, output]).await?;
    let http = reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|e| e.to_string())?;
    let quote = fetch_quote(&http, url, swap).await?;
    let (quoted_out, min_out, venues) = check_quote(&quote, swap)?;
    let response = fetch_instructions(&http, url, &quote, &signer.pubkey()).await?;
    let instructions = route_instructions(&response, &signer.pubkey())?;
    let mut lookup_tables = Vec::with_capacity(response.address_lookup_table_addresses.len());
    for address in &response.address_lookup_table_addresses {
        let key = Pubkey::from_str(address).map_err(|_| "invalid lookup table address")?;
        lookup_tables.push(
            mtx_kit::chain::lookup::lookup_table(reader, &key)
                .await
                .map_err(|e| e.to_string())?,
        );
    }
    let plan = TransactionPlan {
        inclusion: None,
        labels: vec![format!(
            "router {} -> {}",
            short(&swap.input_mint),
            short(&swap.output_mint)
        )],
        submission_context: None,
        instructions,
        compute_unit_limit: COMPUTE_UNIT_LIMIT,
        compute_unit_price: None,
        lookup_tables,
    };
    let signature = crate::venue::send_plan(guarded, signer, &plan).await?;
    Ok(RouterSent {
        signature: signature.to_string(),
        quoted_out,
        min_out,
        venues,
    })
}

/// Refuses a mint whose Token-2022 behaviours the policy doesn't accept.
/// Behaviours that stop transfers are refused whatever it accepts.
async fn check_mints(
    reader: &dyn ChainClient,
    policy: &RouterPolicy,
    mints: &[Pubkey],
) -> Result<(), String> {
    let accounts = reader
        .get_multiple_accounts(mints)
        .await
        .map_err(|e| e.to_string())?;
    for (mint, account) in mints.iter().zip(accounts) {
        let account = account.ok_or_else(|| format!("mint {mint} doesn't exist"))?;
        let decoded = Mint::decode(&account.owner, &account.data).map_err(|e| e.to_string())?;
        refuse_unaccepted(&decoded, policy.accepted(&mint.to_string()))
            .map_err(|refusal| format!("mint {mint}: {refusal}"))?;
    }
    Ok(())
}

/// The first of `mint`'s refusals not in `accepted`.
fn refuse_unaccepted(mint: &Mint, accepted: &[MintExtension]) -> Result<(), SwapRefusal> {
    for refusal in mint.swap_refusals() {
        let excused = match refusal {
            SwapRefusal::PermanentDelegate => accepted.contains(&MintExtension::PermanentDelegate),
            SwapRefusal::ConfidentialTransfers => {
                accepted.contains(&MintExtension::ConfidentialTransfers)
            }
            // These stop transfers: no opt-in makes them routable.
            SwapRefusal::TransferHook
            | SwapRefusal::NonTransferable
            | SwapRefusal::FrozenByDefault
            | SwapRefusal::Paused => false,
        };
        if !excused {
            return Err(refusal);
        }
    }
    Ok(())
}

async fn read_bounded(response: reqwest::Response) -> Result<Vec<u8>, String> {
    let status = response.status();
    let bytes = response.bytes().await.map_err(|e| e.to_string())?;
    if bytes.len() > RESPONSE_BYTES_MAX {
        return Err(format!("router response past {RESPONSE_BYTES_MAX} bytes"));
    }
    if !status.is_success() {
        let text: String = String::from_utf8_lossy(&bytes).chars().take(200).collect();
        return Err(format!("router answered {status}: {text}"));
    }
    Ok(bytes.to_vec())
}

/// Sends a request, retrying a 429 a bounded number of times.
async fn bounded_request(build: impl Fn() -> reqwest::RequestBuilder) -> Result<Vec<u8>, String> {
    for attempt in 0..=RATE_LIMIT_RETRIES_MAX {
        let response = build().send().await.map_err(|e| e.to_string())?;
        if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
            && attempt < RATE_LIMIT_RETRIES_MAX
        {
            tokio::time::sleep(RATE_LIMIT_BACKOFF).await;
            continue;
        }
        return read_bounded(response).await;
    }
    unreachable!("the last attempt returns")
}

async fn fetch_quote(
    http: &reqwest::Client,
    url: &str,
    swap: &RouterSwap,
) -> Result<serde_json::Value, String> {
    let endpoint = format!("{}/quote", url.trim_end_matches('/'));
    let amount = swap.amount_in.to_string();
    let slippage = swap.slippage_bps.to_string();
    let body = bounded_request(|| {
        http.get(&endpoint).query(&[
            ("inputMint", swap.input_mint.as_str()),
            ("outputMint", swap.output_mint.as_str()),
            ("amount", amount.as_str()),
            ("slippageBps", slippage.as_str()),
            ("swapMode", "ExactIn"),
        ])
    })
    .await?;
    serde_json::from_slice(&body).map_err(|e| format!("router quote: {e}"))
}

/// The quote's output and minimum, checked against what was asked.
fn check_quote(
    quote: &serde_json::Value,
    swap: &RouterSwap,
) -> Result<(u64, u64, Vec<String>), String> {
    let text = |field: &str| {
        quote
            .get(field)
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| format!("router quote lacks {field}"))
    };
    let number = |field: &str| -> Result<u64, String> {
        text(field)?
            .parse()
            .map_err(|_| format!("router quote {field} isn't a number"))
    };
    if text("inputMint")? != swap.input_mint || text("outputMint")? != swap.output_mint {
        return Err("router quoted other mints than asked".into());
    }
    if number("inAmount")? != swap.amount_in {
        return Err("router quoted another input amount than asked".into());
    }
    if quote.get("slippageBps").and_then(serde_json::Value::as_u64)
        != Some(u64::from(swap.slippage_bps))
    {
        return Err("router quoted another slippage than asked".into());
    }
    let quoted_out = number("outAmount")?;
    let min_out = number("otherAmountThreshold")?;
    if min_out == 0 || min_out > quoted_out {
        return Err(format!(
            "router minimum {min_out} isn't within its quote {quoted_out}"
        ));
    }
    if let Some(floor) = swap.min_out
        && min_out < floor
    {
        return Err(format!(
            "the route's minimum {min_out} is under the caller's {floor}"
        ));
    }
    let venues = quote
        .get("routePlan")
        .and_then(serde_json::Value::as_array)
        .map(|plan| {
            plan.iter()
                .filter_map(|step| step.pointer("/swapInfo/label")?.as_str())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    Ok((quoted_out, min_out, venues))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RouteInstructions {
    #[serde(default)]
    setup_instructions: Vec<WireInstruction>,
    swap_instruction: WireInstruction,
    #[serde(default)]
    cleanup_instruction: Option<WireInstruction>,
    #[serde(default)]
    address_lookup_table_addresses: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireInstruction {
    program_id: String,
    accounts: Vec<WireAccount>,
    data: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireAccount {
    pubkey: String,
    is_signer: bool,
    is_writable: bool,
}

async fn fetch_instructions(
    http: &reqwest::Client,
    url: &str,
    quote: &serde_json::Value,
    user: &Pubkey,
) -> Result<RouteInstructions, String> {
    let endpoint = format!("{}/swap-instructions", url.trim_end_matches('/'));
    let body = serde_json::json!({
        "quoteResponse": quote,
        "userPublicKey": user.to_string(),
        // The wallet keeps its wrapped SOL as a token: no wrapping in the route.
        "wrapAndUnwrapSol": false,
        "dynamicComputeUnitLimit": false,
    });
    let bytes = bounded_request(|| http.post(&endpoint).json(&body)).await?;
    serde_json::from_slice(&bytes).map_err(|e| format!("router instructions: {e}"))
}

/// The route's instructions, refusing any program a swap doesn't need and
/// any signer but `user`. The router's compute-budget instructions are
/// dropped: the plan sets its own.
fn route_instructions(
    response: &RouteInstructions,
    user: &Pubkey,
) -> Result<Vec<Instruction>, String> {
    let count =
        response.setup_instructions.len() + 1 + usize::from(response.cleanup_instruction.is_some());
    if count > INSTRUCTIONS_MAX {
        return Err(format!(
            "route has {count} instructions: past {INSTRUCTIONS_MAX}"
        ));
    }
    if response.address_lookup_table_addresses.len() > LOOKUP_TABLES_MAX {
        return Err(format!(
            "route has more than {LOOKUP_TABLES_MAX} lookup tables"
        ));
    }
    let mut instructions = Vec::with_capacity(count);
    for wire in &response.setup_instructions {
        instructions.push(decode(wire, user, &ALLOWED_SETUP_PROGRAMS)?);
    }
    instructions.push(decode(&response.swap_instruction, user, &[JUPITER_V6])?);
    if let Some(wire) = &response.cleanup_instruction {
        instructions.push(decode(wire, user, &ALLOWED_SETUP_PROGRAMS)?);
    }
    Ok(instructions)
}

fn decode(
    wire: &WireInstruction,
    user: &Pubkey,
    allowed: &[Pubkey],
) -> Result<Instruction, String> {
    let program = Pubkey::from_str(&wire.program_id).map_err(|_| "invalid route program")?;
    if !allowed.contains(&program) {
        return Err(format!(
            "the route runs program {program}, which a swap doesn't need"
        ));
    }
    let mut accounts = Vec::with_capacity(wire.accounts.len());
    for account in &wire.accounts {
        let key = Pubkey::from_str(&account.pubkey).map_err(|_| "invalid route account")?;
        if account.is_signer && key != *user {
            return Err(format!("the route asks {key} to sign"));
        }
        accounts.push(AccountMeta {
            pubkey: key,
            is_signer: account.is_signer,
            is_writable: account.is_writable,
        });
    }
    let data = base64::engine::general_purpose::STANDARD
        .decode(&wire.data)
        .map_err(|_| "invalid route instruction data")?;
    Ok(Instruction {
        program_id: program,
        accounts,
        data,
    })
}

fn short(mint: &str) -> String {
    mint.chars().take(6).collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn policy() -> RouterPolicy {
        RouterPolicy {
            mints: vec!["IN".into(), "OUT".into()],
            input_atoms_max: BTreeMap::from([("IN".into(), 1_000)]),
            slippage_bps_max: 50,
            accept_mint_extensions: BTreeMap::new(),
        }
    }

    fn swap(min_out: Option<u64>) -> RouterSwap {
        RouterSwap {
            strategy: "s".into(),
            keypair: "k".into(),
            input_mint: "IN".into(),
            output_mint: "OUT".into(),
            amount_in: 1_000,
            slippage_bps: 30,
            min_out,
        }
    }

    fn quote(out: &str, threshold: &str) -> serde_json::Value {
        serde_json::json!({
            "inputMint": "IN", "outputMint": "OUT", "inAmount": "1000",
            "outAmount": out, "otherAmountThreshold": threshold, "slippageBps": 30,
            "routePlan": [{"swapInfo": {"label": "Whirlpool"}}, {"swapInfo": {"label": "GoonFi V2"}}]
        })
    }

    #[test]
    fn a_quote_must_be_for_what_was_asked_and_meet_the_callers_minimum() {
        let (out, min, venues) = check_quote(&quote("2000", "1990"), &swap(None)).unwrap();
        assert_eq!((out, min), (2_000, 1_990));
        assert_eq!(venues, vec!["Whirlpool", "GoonFi V2"]);
        assert!(check_quote(&quote("2000", "1990"), &swap(Some(1_995))).is_err());
        assert!(check_quote(&quote("2000", "1990"), &swap(Some(1_990))).is_ok());
        // A minimum above the quote, or of zero, isn't a minimum.
        assert!(check_quote(&quote("2000", "2001"), &swap(None)).is_err());
        assert!(check_quote(&quote("2000", "0"), &swap(None)).is_err());
        let mut other = quote("2000", "1990");
        other["inAmount"] = "999".into();
        assert!(check_quote(&other, &swap(None)).is_err());
        other = quote("2000", "1990");
        other["slippageBps"] = 300.into();
        assert!(check_quote(&other, &swap(None)).is_err());
        assert_eq!(policy().validate(), Ok(()));
    }

    fn wire(program: &str, signer: Option<&str>) -> WireInstruction {
        let user = Pubkey::new_unique().to_string();
        WireInstruction {
            program_id: program.into(),
            accounts: vec![WireAccount {
                pubkey: signer.map_or(user, str::to_string),
                is_signer: signer.is_some(),
                is_writable: true,
            }],
            data: base64::engine::general_purpose::STANDARD.encode([1, 2, 3]),
        }
    }

    #[test]
    fn a_route_runs_only_swap_programs_and_only_the_wallet_signs() {
        let user = Pubkey::new_unique();
        let jupiter = JUPITER_V6.to_string();
        let token = ALLOWED_SETUP_PROGRAMS[1].to_string();
        let good = RouteInstructions {
            setup_instructions: vec![wire(&token, Some(&user.to_string()))],
            swap_instruction: wire(&jupiter, Some(&user.to_string())),
            cleanup_instruction: None,
            address_lookup_table_addresses: vec![],
        };
        let decoded = route_instructions(&good, &user).unwrap();
        assert_eq!(decoded.len(), 2);
        assert_eq!(decoded[1].program_id, JUPITER_V6);
        assert_eq!(decoded[1].data, vec![1, 2, 3]);

        let stranger = Pubkey::new_unique().to_string();
        let foreign_signer = RouteInstructions {
            swap_instruction: wire(&jupiter, Some(&stranger)),
            ..good_clone(&good)
        };
        assert!(route_instructions(&foreign_signer, &user).is_err());
        let foreign_program = RouteInstructions {
            setup_instructions: vec![wire(&stranger, None)],
            ..good_clone(&good)
        };
        assert!(route_instructions(&foreign_program, &user).is_err());
        let swap_elsewhere = RouteInstructions {
            swap_instruction: wire(&token, None),
            ..good_clone(&good)
        };
        assert!(route_instructions(&swap_elsewhere, &user).is_err());
    }

    fn good_clone(route: &RouteInstructions) -> RouteInstructions {
        let copy = |w: &WireInstruction| WireInstruction {
            program_id: w.program_id.clone(),
            accounts: w
                .accounts
                .iter()
                .map(|a| WireAccount {
                    pubkey: a.pubkey.clone(),
                    is_signer: a.is_signer,
                    is_writable: a.is_writable,
                })
                .collect(),
            data: w.data.clone(),
        };
        RouteInstructions {
            setup_instructions: route.setup_instructions.iter().map(copy).collect(),
            swap_instruction: copy(&route.swap_instruction),
            cleanup_instruction: route.cleanup_instruction.as_ref().map(copy),
            address_lookup_table_addresses: route.address_lookup_table_addresses.clone(),
        }
    }

    #[test]
    fn an_opt_in_excuses_only_behaviours_that_leave_transfers_working() {
        let mut mint = Mint::decode(&ALLOWED_SETUP_PROGRAMS[1], &{
            let mut data = vec![0; 82];
            data[44] = 6;
            data[45] = 1;
            data
        })
        .unwrap();
        assert_eq!(refuse_unaccepted(&mint, &[]), Ok(()));
        mint.extensions = vec![
            mtx_kit::token::Extension::PermanentDelegate,
            mtx_kit::token::Extension::ConfidentialTransferMint,
        ];
        assert_eq!(
            refuse_unaccepted(&mint, &[]),
            Err(SwapRefusal::ConfidentialTransfers)
        );
        assert_eq!(
            refuse_unaccepted(&mint, &[MintExtension::ConfidentialTransfers]),
            Err(SwapRefusal::PermanentDelegate)
        );
        assert_eq!(
            refuse_unaccepted(
                &mint,
                &[
                    MintExtension::ConfidentialTransfers,
                    MintExtension::PermanentDelegate
                ]
            ),
            Ok(())
        );
        mint.paused = true;
        assert_eq!(
            refuse_unaccepted(
                &mint,
                &[
                    MintExtension::ConfidentialTransfers,
                    MintExtension::PermanentDelegate
                ]
            ),
            Err(SwapRefusal::Paused)
        );
    }
}
