//! Explicit account declarations avoid owner-wide token scans.
use serde::{Deserialize, Serialize};

use super::*;

/// Solana getMultipleAccounts accepts at most 100 addresses. Wallets never split
/// across requests, so each wallet is assessed against one finalized bank.
pub const ACCOUNTS_PER_REQUEST_MAX: usize = 100;
/// Matches runtime risk scope capacity and bounds each polling pass.
pub const WALLETS_MAX: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TokenAccount {
    pub address: Pubkey,
    pub mint: Pubkey,
    pub program: Pubkey,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wallet {
    pub owner: Pubkey,
    pub tokens: Vec<TokenAccount>,
}
impl Wallet {
    pub fn validate(&self) -> Result<(), String> {
        if self.tokens.len() > TOKEN_ACCOUNTS_MAX {
            return Err("declared token account capacity exceeded".into());
        }
        let mut addresses = BTreeSet::from([self.owner]);
        for token in &self.tokens {
            if !addresses.insert(token.address)
                || ![TOKEN_PROGRAM_ID, TOKEN_2022_PROGRAM_ID].contains(&token.program)
            {
                return Err("duplicate account or unsupported token program".into());
            }
        }
        Ok(())
    }
}

/// A persistent HTTP client is owned by the polling thread and reused.
pub struct Reader {
    url: String,
    client: reqwest::Client,
}
impl Reader {
    pub fn new(url: String) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(READ_TIMEOUT)
            .build()
            .map_err(|error| error.without_url().to_string())?;
        Ok(Self { url, client })
    }

    pub async fn read(&self, wallets: &[Wallet]) -> Result<Vec<Snapshot>, String> {
        let groups = groups(wallets)?;
        let mut snapshots = Vec::with_capacity(wallets.len());
        for group in groups {
            snapshots.extend(self.read_group(group).await?);
        }
        assert_eq!(snapshots.len(), wallets.len());
        Ok(snapshots)
    }

    async fn read_group(&self, wallets: &[Wallet]) -> Result<Vec<Snapshot>, String> {
        let addresses: Vec<String> = wallets
            .iter()
            .flat_map(|wallet| {
                std::iter::once(wallet.owner.to_string())
                    .chain(wallet.tokens.iter().map(|token| token.address.to_string()))
            })
            .collect();
        assert!(!addresses.is_empty() && addresses.len() <= ACCOUNTS_PER_REQUEST_MAX);
        let response: Response<Vec<Option<UiAccount>>> = request(
            &self.client,
            &self.url,
            "getMultipleAccounts",
            serde_json::json!([addresses, {"encoding":"base64","commitment":"finalized",
                "dataSlice":{"offset":0,"length":ACCOUNT_LEN+1}}]),
        )
        .await?;
        decode(wallets, response)
    }
}

fn groups(wallets: &[Wallet]) -> Result<Vec<&[Wallet]>, String> {
    if wallets.len() > WALLETS_MAX {
        return Err("wallet capacity exceeded".into());
    }
    let mut owners = BTreeSet::new();
    let mut groups = Vec::new();
    let (mut start, mut accounts) = (0, 0);
    for (index, wallet) in wallets.iter().enumerate() {
        wallet.validate()?;
        if !owners.insert(wallet.owner) {
            return Err("duplicate wallet".into());
        }
        let count = wallet.tokens.len() + 1;
        if accounts + count > ACCOUNTS_PER_REQUEST_MAX {
            groups.push(&wallets[start..index]);
            start = index;
            accounts = 0;
        }
        accounts += count;
    }
    if start < wallets.len() {
        groups.push(&wallets[start..]);
    }
    assert!(groups.len() <= wallets.len());
    Ok(groups)
}

fn decode(
    wallets: &[Wallet],
    response: Response<Vec<Option<UiAccount>>>,
) -> Result<Vec<Snapshot>, String> {
    let expected: usize = wallets.iter().map(|wallet| wallet.tokens.len() + 1).sum();
    if response.value.len() != expected || response.context.slot == 0 {
        return Err("batch inventory response count or bank invalid".into());
    }
    let mut accounts = response.value.into_iter();
    let mut snapshots = Vec::with_capacity(wallets.len());
    for wallet in wallets {
        let native = accounts.next().expect("validated account count");
        let (mut classic, mut extended) = (Vec::new(), Vec::new());
        for declaration in &wallet.tokens {
            let Some(account) = accounts.next().expect("validated account count") else {
                continue;
            };
            let decoded = ui_to_account(&account).ok_or("invalid account encoding")?;
            let token = TokenAccountInfo::decode(&declaration.program, &decoded.data)
                .map_err(|error| error.to_string())?;
            if decoded.owner != declaration.program || token.mint != declaration.mint {
                return Err("declared token mint or program mismatch".into());
            }
            let keyed = RpcKeyedAccount {
                pubkey: declaration.address.to_string(),
                account,
            };
            if declaration.program == TOKEN_PROGRAM_ID {
                classic.push(keyed);
            } else {
                extended.push(keyed);
            }
        }
        snapshots.push(assess(
            wallet.owner,
            Response {
                context: response.context.clone(),
                value: native,
            },
            classic,
            extended,
        )?);
    }
    assert!(accounts.next().is_none());
    Ok(snapshots)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn wallet(tokens: usize) -> Wallet {
        Wallet {
            owner: Pubkey::new_unique(),
            tokens: (0..tokens)
                .map(|_| TokenAccount {
                    address: Pubkey::new_unique(),
                    mint: Pubkey::new_unique(),
                    program: TOKEN_PROGRAM_ID,
                })
                .collect(),
        }
    }
    #[test]
    fn batching_preserves_wallet_banks_and_bounds() {
        let wallets = [wallet(49), wallet(49), wallet(0)];
        let batches = groups(&wallets).unwrap();
        assert_eq!(
            batches.iter().map(|group| group.len()).collect::<Vec<_>>(),
            [2, 1]
        );
        assert!(groups(&[wallet(64)]).is_err());
        assert!(groups(&[wallets[0].clone(), wallets[0].clone()]).is_err());
        assert!(groups(&[]).unwrap().is_empty());
    }
    #[test]
    fn declaration_rejects_duplicate_and_unknown_program() {
        let mut declaration = wallet(1);
        declaration.tokens[0].address = declaration.owner;
        assert!(declaration.validate().is_err());
        declaration.tokens[0].address = Pubkey::new_unique();
        declaration.tokens[0].program = Pubkey::new_unique();
        assert!(declaration.validate().is_err());
    }
    #[test]
    fn declared_accounts_validate_mint_owner_and_layout() {
        use base64::Engine;
        let wallet = wallet(1);
        let response = |owner: Pubkey, mint: Pubkey, program: Pubkey, length: usize| {
            let mut data = vec![0_u8; length];
            data[..32].copy_from_slice(mint.as_ref());
            data[32..64].copy_from_slice(owner.as_ref());
            data[64..72].copy_from_slice(&42_u64.to_le_bytes());
            data[108] = 1;
            serde_json::from_value(serde_json::json!({"context":{"slot":7},"value":[null,{
                "lamports":2039280,"owner":program.to_string(),"executable":false,"rentEpoch":0,
                "data":[base64::engine::general_purpose::STANDARD.encode(data),"base64"]
            }]}))
            .unwrap()
        };
        let mint = wallet.tokens[0].mint;
        let wallets = std::slice::from_ref(&wallet);
        let snapshot = decode(
            wallets,
            response(wallet.owner, mint, TOKEN_PROGRAM_ID, ACCOUNT_LEN),
        )
        .unwrap();
        assert_eq!(snapshot[0].tokens[0].atoms, 42);
        assert_eq!(snapshot[0].slot, 7);
        assert!(
            decode(
                wallets,
                response(Pubkey::new_unique(), mint, TOKEN_PROGRAM_ID, ACCOUNT_LEN)
            )
            .is_err()
        );
        assert!(
            decode(
                wallets,
                response(
                    wallet.owner,
                    Pubkey::new_unique(),
                    TOKEN_PROGRAM_ID,
                    ACCOUNT_LEN
                )
            )
            .is_err()
        );
        assert!(
            decode(
                wallets,
                response(wallet.owner, mint, TOKEN_2022_PROGRAM_ID, ACCOUNT_LEN)
            )
            .is_err()
        );
        assert!(
            decode(
                wallets,
                response(wallet.owner, mint, TOKEN_PROGRAM_ID, ACCOUNT_LEN + 1)
            )
            .is_err()
        );
    }
    #[test]
    fn responses_require_complete_finalized_bank_and_preserve_missing_accounts() {
        let wallet = wallet(1);
        let response = |slot, value| {
            serde_json::from_value::<Response<Vec<Option<UiAccount>>>>(
                serde_json::json!({"context":{"slot":slot},"value":value}),
            )
            .unwrap()
        };
        assert!(
            decode(
                std::slice::from_ref(&wallet),
                response(0, serde_json::json!([null, null]))
            )
            .is_err()
        );
        assert!(
            decode(
                std::slice::from_ref(&wallet),
                response(1, serde_json::json!([null]))
            )
            .is_err()
        );
        let snapshots = decode(&[wallet], response(1, serde_json::json!([null, null]))).unwrap();
        assert_eq!(snapshots[0].native_lamports, 0);
        assert!(snapshots[0].tokens.is_empty());
    }
}
