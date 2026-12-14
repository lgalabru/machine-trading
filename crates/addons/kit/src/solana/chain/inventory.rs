//! One finalized wallet bank, including non-associated token accounts.
//! Venue collateral and debt are outside this wallet-only observation.
pub mod batch;
pub mod service;

use std::{collections::BTreeSet, time::Duration};

use serde::de::DeserializeOwned;
use solana_account_decoder_client_types::UiAccount;
use solana_pubkey::Pubkey;
use solana_rpc_client_api::response::{Response, RpcKeyedAccount};

use super::client::ui_to_account;
use crate::solana::token::{
    ACCOUNT_LEN, SYSTEM_PROGRAM_ID, TOKEN_2022_PROGRAM_ID, TOKEN_PROGRAM_ID, TokenAccountInfo,
};

/// Match retained per-wallet accounting capacity, including the native account.
pub const TOKEN_ACCOUNTS_MAX: usize = 63;
/// 63 classic accounts and JSON metadata fit well below 128 KiB. This is a
/// hard body bound, not a Content-Length trust decision.
const RESPONSE_BYTES_MAX: usize = 128 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(10);

pub use mtx_core::risk::accounting::{InventorySnapshot as Snapshot, TokenHolding};

/// No signer or writes. Both token program scans and the system account must
/// report exactly the same finalized bank. A moving bank is retried three times;
/// incomplete or unsupported accounts never produce a successful inventory.
pub async fn inspect(rpc_url: &str, owner: Pubkey) -> Result<Snapshot, String> {
    tokio::time::timeout(READ_TIMEOUT, inspect_inner(rpc_url, owner))
        .await
        .map_err(|_| "wallet inventory deadline".to_string())?
}
async fn inspect_inner(url: &str, owner: Pubkey) -> Result<Snapshot, String> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(READ_TIMEOUT)
        .build()
        .map_err(|e| e.without_url().to_string())?;
    for _ in 0..3 {
        let scan = |program: Pubkey| {
            request::<Vec<RpcKeyedAccount>>(
                &client,
                url,
                "getTokenAccountsByOwner",
                serde_json::json!([owner.to_string(), {"programId":program.to_string()},
                {"encoding":"base64","commitment":"finalized","dataSlice":{"offset":0,"length":ACCOUNT_LEN+1}}]),
            )
        };
        let (native, classic, extended) = tokio::try_join!(
            request::<Option<UiAccount>>(
                &client,
                url,
                "getAccountInfo",
                serde_json::json!([
                owner.to_string(), {"encoding":"base64","commitment":"finalized","dataSlice":{"offset":0,"length":1}}])
            ),
            scan(TOKEN_PROGRAM_ID),
            scan(TOKEN_2022_PROGRAM_ID),
        )?;
        if native.context.slot != classic.context.slot
            || native.context.slot != extended.context.slot
        {
            continue;
        }
        return assess(owner, native, classic.value, extended.value);
    }
    Err("wallet inventory did not observe one finalized bank".into())
}

async fn request<T: DeserializeOwned>(
    client: &reqwest::Client,
    url: &str,
    method: &str,
    params: serde_json::Value,
) -> Result<Response<T>, String> {
    let mut response = client
        .post(url)
        .json(&serde_json::json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?
        .error_for_status()
        .map_err(|e| e.without_url().to_string())?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| e.without_url().to_string())?
    {
        if chunk.len() > RESPONSE_BYTES_MAX.saturating_sub(bytes.len()) {
            return Err("inventory RPC response too large".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    let envelope: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if envelope.get("error").is_some() {
        return Err("inventory RPC returned an error".into());
    }
    serde_json::from_value(
        envelope
            .get("result")
            .cloned()
            .ok_or("inventory RPC result missing")?,
    )
    .map_err(|e| e.to_string())
}

fn assess(
    owner: Pubkey,
    native: Response<Option<UiAccount>>,
    classic: Vec<RpcKeyedAccount>,
    extended: Vec<RpcKeyedAccount>,
) -> Result<Snapshot, String> {
    if native.context.slot == 0 || classic.len() + extended.len() > TOKEN_ACCOUNTS_MAX {
        return Err("inventory account bounds".into());
    }
    let native_lamports = match native.value {
        None => 0,
        Some(ui) => {
            let account = ui_to_account(&ui).ok_or("invalid native account encoding")?;
            if account.owner != SYSTEM_PROGRAM_ID || account.executable || !account.data.is_empty()
            {
                return Err("inventory payer is not a plain system account".into());
            }
            account.lamports
        }
    };
    let mut tokens = Vec::with_capacity(classic.len() + extended.len());
    let mut addresses = BTreeSet::new();
    for (program, accounts) in [
        (TOKEN_PROGRAM_ID, classic),
        (TOKEN_2022_PROGRAM_ID, extended),
    ] {
        for keyed in accounts {
            let address: Pubkey = keyed
                .pubkey
                .parse()
                .map_err(|_| "invalid inventory account address")?;
            if !addresses.insert(address) {
                return Err("duplicate inventory account".into());
            }
            let account =
                ui_to_account(&keyed.account).ok_or("invalid inventory account encoding")?;
            if account.owner != program || account.executable || account.data.len() != ACCOUNT_LEN {
                return Err("inventory token extensions or account layout unsupported".into());
            }
            let token =
                TokenAccountInfo::decode(&program, &account.data).map_err(|e| e.to_string())?;
            if token.owner != owner {
                return Err("inventory token owner mismatch".into());
            }
            tokens.push(TokenHolding {
                account: address.to_string(),
                mint: token.mint.to_string(),
                atoms: token.amount,
                frozen: token.frozen,
                native_backing_and_rent_lamports: account.lamports,
            });
        }
    }
    tokens.sort_by(|left, right| left.account.cmp(&right.account));
    assert!(tokens.len() <= TOKEN_ACCOUNTS_MAX);
    Ok(Snapshot {
        owner: owner.to_string(),
        slot: native.context.slot,
        native_lamports,
        tokens,
    })
}

#[cfg(test)]
mod tests {
    use base64::Engine;
    use solana_rpc_client_api::response::RpcResponseContext;

    use super::*;
    fn native(slot: u64) -> Response<Option<UiAccount>> {
        Response {
            context: RpcResponseContext {
                slot,
                api_version: None,
            },
            value: None,
        }
    }
    fn token(owner: Pubkey, account: Pubkey) -> RpcKeyedAccount {
        let mut data = vec![0_u8; ACCOUNT_LEN];
        data[..32].copy_from_slice(Pubkey::new_unique().as_ref());
        data[32..64].copy_from_slice(owner.as_ref());
        data[64..72].copy_from_slice(&42_u64.to_le_bytes());
        data[108] = 1;
        serde_json::from_value(serde_json::json!({ "pubkey": account.to_string(), "account": {
            "lamports":2039280,"owner":TOKEN_PROGRAM_ID.to_string(),"executable":false,"rentEpoch":0,"space":165,
            "data":[base64::engine::general_purpose::STANDARD.encode(data),"base64"]
        }})).unwrap()
    }
    #[test]
    fn non_associated_accounts_are_included_once() {
        let owner = Pubkey::new_unique();
        let account = Pubkey::new_unique();
        let result = assess(owner, native(100), vec![token(owner, account)], vec![]).unwrap();
        assert_eq!(result.tokens[0].account, account.to_string());
        assert_eq!(result.tokens[0].atoms, 42);
        assert_eq!(result.native_lamports, 0);
        assert!(
            assess(
                owner,
                native(100),
                vec![token(owner, account), token(owner, account)],
                vec![]
            )
            .is_err()
        );
    }
    #[test]
    fn unsupported_ownership_and_oversized_wallets_are_refused() {
        let owner = Pubkey::new_unique();
        assert!(assess(owner, native(0), vec![], vec![]).is_err());
        assert!(
            assess(
                owner,
                native(1),
                vec![token(Pubkey::new_unique(), Pubkey::new_unique())],
                vec![]
            )
            .is_err()
        );
        assert!(
            assess(
                owner,
                native(1),
                vec![],
                vec![token(owner, Pubkey::new_unique())]
            )
            .is_err()
        );
        let accounts = (0..TOKEN_ACCOUNTS_MAX + 1)
            .map(|_| token(owner, Pubkey::new_unique()))
            .collect();
        assert!(assess(owner, native(1), accounts, vec![]).is_err());
    }
}
