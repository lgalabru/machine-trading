//! Read-only funding checks for explicit native and associated-token balances.
//! A sufficient balance is not permission or readiness to execute a strategy.
use std::{collections::BTreeSet, time::Duration};

use serde::Serialize;
use solana_account::Account;
use solana_account_decoder_client_types::{UiAccountEncoding, UiDataSliceConfig};
use solana_commitment_config::CommitmentConfig;
use solana_pubkey::Pubkey;
use solana_rpc_client_api::config::RpcAccountInfoConfig;
use thiserror::Error;

use super::{ChainError, RpcChainClient, client::ui_to_account, token};
use crate::solana::token::{
    ACCOUNT_LEN, MINT_LEN, Mint, SYSTEM_PROGRAM_ID, TOKEN_PROGRAM_ID, TokenAccountInfo,
};

/// Two accounts per mint plus the payer: 49, below RPC's 100-account limit.
pub const TOKENS_MAX: usize = 24;
/// One byte beyond classic layouts detects unsupported account extensions.
const ACCOUNT_BYTES_MAX: usize = ACCOUNT_LEN + 1;
/// A preflight must finish while its snapshot is useful, even on an unavailable node.
const READ_WITHIN: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy)]
pub struct TokenRequirement {
    pub mint: Pubkey,
    pub atoms: u64,
}

#[derive(Debug, Clone)]
pub struct Request {
    pub owner: Pubkey,
    /// An operator-selected reserve for transaction fees and tips, excluding rent.
    pub native_reserve_lamports: u64,
    /// Exact associated accounts only; other accounts are outside this check.
    pub tokens: Vec<TokenRequirement>,
}

#[derive(Debug, Error)]
pub enum Error {
    #[error("invalid funding request: {0}")]
    InvalidRequest(&'static str),
    #[error("account {address}: {reason}")]
    InvalidAccount { address: Pubkey, reason: String },
    #[error(transparent)]
    Chain(#[from] ChainError),
    #[error("funding requirements overflow u64 lamports")]
    Overflow,
    #[error("funding reads did not finish within ten seconds")]
    Timeout,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Funding {
    Sufficient,
    Shortfall,
}

#[derive(Debug, Serialize)]
pub struct NativeFunding {
    pub available_lamports: u64,
    pub reserve_lamports: u64,
    pub account_rent_lamports: u64,
    pub creation_rent_lamports: u64,
    pub required_lamports: u64,
    pub shortfall_lamports: u64,
}

#[derive(Debug, Serialize)]
pub struct TokenFunding {
    pub mint: String,
    pub account: String,
    pub decimals: u8,
    pub exists: bool,
    pub available_atoms: u64,
    pub required_atoms: u64,
    pub shortfall_atoms: u64,
    /// Lamports transferred into WSOL but not yet synchronized into its token amount.
    pub unsynced_native_lamports: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct Report {
    /// The confirmed bank that supplied the owner, mints and token accounts.
    pub slot: u64,
    pub owner: String,
    pub funding: Funding,
    pub native: NativeFunding,
    pub tokens: Vec<TokenFunding>,
}

impl Request {
    pub fn validate(&self) -> Result<(), Error> {
        if self.tokens.len() > TOKENS_MAX {
            return Err(Error::InvalidRequest("at most 24 token requirements"));
        }
        if self.native_reserve_lamports == 0 {
            return Err(Error::InvalidRequest(
                "a positive native operating reserve is required",
            ));
        }
        let mints: BTreeSet<Pubkey> = self.tokens.iter().map(|token| token.mint).collect();
        if mints.len() != self.tokens.len() {
            return Err(Error::InvalidRequest("a mint is required twice"));
        }
        Ok(())
    }

    fn addresses(&self) -> Vec<Pubkey> {
        assert!(self.tokens.len() <= TOKENS_MAX);
        let mut keys = vec![self.owner];
        for token in &self.tokens {
            keys.extend([token.mint, token::ata(&self.owner, &token.mint)]);
        }
        assert_eq!(keys.len(), 1 + 2 * self.tokens.len());
        keys
    }
}

/// Measure explicit funding requirements without a signer, owner scans or writes.
///
/// Native SOL is reserved separately from WSOL inventory. This does not estimate
/// a strategy's capital needs or assert that a transaction will succeed.
pub async fn inspect(client: &RpcChainClient, request: &Request) -> Result<Report, Error> {
    request.validate()?;
    let keys = request.addresses();
    let reading = async {
        let ((slot, accounts), system_rent, token_rent) = tokio::try_join!(
            snapshot(client, &keys),
            rent(client, 0),
            rent(client, ACCOUNT_LEN),
        )?;
        assess(request, slot, &accounts, system_rent, token_rent)
    };
    tokio::time::timeout(READ_WITHIN, reading)
        .await
        .map_err(|_| Error::Timeout)?
}

async fn rent(client: &RpcChainClient, bytes: usize) -> Result<u64, ChainError> {
    client
        .rpc()
        .get_minimum_balance_for_rent_exemption(bytes)
        .await
        .map_err(|error| client.rpc_err(error))
}

async fn snapshot(
    client: &RpcChainClient,
    keys: &[Pubkey],
) -> Result<(u64, Vec<Option<Account>>), ChainError> {
    assert!(keys.len() <= 1 + 2 * TOKENS_MAX);
    let config = RpcAccountInfoConfig {
        encoding: Some(UiAccountEncoding::Base64),
        commitment: Some(CommitmentConfig::confirmed()),
        data_slice: Some(UiDataSliceConfig {
            offset: 0,
            length: ACCOUNT_BYTES_MAX,
        }),
        ..RpcAccountInfoConfig::default()
    };
    let response = client
        .rpc()
        .get_multiple_ui_accounts_with_config(keys, config)
        .await
        .map_err(|error| client.rpc_err(error))?;
    if response.value.len() != keys.len() {
        return Err(ChainError::Decode {
            what: "funding accounts",
            detail: "RPC returned the wrong account count".into(),
        });
    }
    let accounts = response
        .value
        .iter()
        .map(|account| {
            account
                .as_ref()
                .map(|account| {
                    ui_to_account(account)
                        .filter(|account| account.data.len() <= ACCOUNT_BYTES_MAX)
                        .ok_or_else(|| ChainError::Decode {
                            what: "funding account",
                            detail: "invalid or oversized binary account".into(),
                        })
                })
                .transpose()
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok((response.context.slot, accounts))
}

fn assess(
    request: &Request,
    slot: u64,
    accounts: &[Option<Account>],
    system_rent: u64,
    token_rent: u64,
) -> Result<Report, Error> {
    request.validate()?;
    assert_eq!(accounts.len(), 1 + 2 * request.tokens.len());
    let available_lamports = native_balance(&request.owner, accounts[0].as_ref())?;
    let mut tokens = Vec::with_capacity(request.tokens.len());
    let mut creation_rent_lamports = 0_u64;
    for (required, pair) in request.tokens.iter().zip(accounts[1..].chunks_exact(2)) {
        let funding = token_funding(&request.owner, required, pair)?;
        if !funding.exists {
            creation_rent_lamports = creation_rent_lamports
                .checked_add(token_rent)
                .ok_or(Error::Overflow)?;
        }
        tokens.push(funding);
    }
    let required_lamports = system_rent
        .checked_add(request.native_reserve_lamports)
        .and_then(|total| total.checked_add(creation_rent_lamports))
        .ok_or(Error::Overflow)?;
    let shortfall_lamports = required_lamports.saturating_sub(available_lamports);
    let sufficient =
        shortfall_lamports == 0 && tokens.iter().all(|token| token.shortfall_atoms == 0);
    let report = Report {
        slot,
        owner: request.owner.to_string(),
        funding: if sufficient {
            Funding::Sufficient
        } else {
            Funding::Shortfall
        },
        native: NativeFunding {
            available_lamports,
            reserve_lamports: request.native_reserve_lamports,
            account_rent_lamports: system_rent,
            creation_rent_lamports,
            required_lamports,
            shortfall_lamports,
        },
        tokens,
    };
    assert_eq!(report.tokens.len(), request.tokens.len());
    assert!(report.native.required_lamports >= report.native.reserve_lamports);
    Ok(report)
}

fn native_balance(owner: &Pubkey, account: Option<&Account>) -> Result<u64, Error> {
    let Some(account) = account else { return Ok(0) };
    if account.owner != SYSTEM_PROGRAM_ID || account.executable || !account.data.is_empty() {
        return Err(invalid(*owner, "fee payer must be a plain system account"));
    }
    Ok(account.lamports)
}

fn token_funding(
    owner: &Pubkey,
    required: &TokenRequirement,
    pair: &[Option<Account>],
) -> Result<TokenFunding, Error> {
    assert_eq!(pair.len(), 2);
    let mint = pair[0]
        .as_ref()
        .ok_or_else(|| invalid(required.mint, "mint does not exist"))?;
    if mint.owner != TOKEN_PROGRAM_ID || mint.executable || mint.data.len() != MINT_LEN {
        return Err(invalid(
            required.mint,
            "only classic SPL Token mints are supported",
        ));
    }
    let decoded = Mint::decode(&mint.owner, &mint.data)
        .map_err(|error| invalid(required.mint, error.to_string()))?;
    let address = token::ata(owner, &required.mint);
    let (available_atoms, unsynced_native_lamports) = match &pair[1] {
        Some(account) => token_balance(owner, &required.mint, &address, account)?,
        None => (0, None),
    };
    Ok(TokenFunding {
        mint: required.mint.to_string(),
        account: address.to_string(),
        decimals: decoded.decimals,
        exists: pair[1].is_some(),
        available_atoms,
        required_atoms: required.atoms,
        shortfall_atoms: required.atoms.saturating_sub(available_atoms),
        unsynced_native_lamports,
    })
}

fn token_balance(
    owner: &Pubkey,
    mint: &Pubkey,
    address: &Pubkey,
    account: &Account,
) -> Result<(u64, Option<u64>), Error> {
    if account.owner != TOKEN_PROGRAM_ID || account.executable || account.data.len() != ACCOUNT_LEN
    {
        return Err(invalid(*address, "expected a classic SPL token account"));
    }
    let token = TokenAccountInfo::decode(&account.owner, &account.data)
        .map_err(|error| invalid(*address, error.to_string()))?;
    if token.owner != *owner || token.mint != *mint || account.data[108] != 1 {
        return Err(invalid(
            *address,
            "token account owner, mint or initialized state does not match",
        ));
    }
    let unsynced = if *mint == token::native_mint() {
        if account.data[109..113] != 1_u32.to_le_bytes() {
            return Err(invalid(*address, "WSOL account has no native reserve"));
        }
        let reserve = u64::from_le_bytes(
            account.data[113..121]
                .try_into()
                .expect("account layout checked"),
        );
        let backed = account
            .lamports
            .checked_sub(reserve)
            .ok_or_else(|| invalid(*address, "WSOL reserve exceeds account lamports"))?;
        Some(
            backed
                .checked_sub(token.amount)
                .ok_or_else(|| invalid(*address, "WSOL amount exceeds lamport backing"))?,
        )
    } else {
        None
    };
    Ok((token.amount, unsynced))
}

fn invalid(address: Pubkey, reason: impl Into<String>) -> Error {
    Error::InvalidAccount {
        address,
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mint(mint: Pubkey) -> TokenRequirement {
        TokenRequirement { mint, atoms: 10 }
    }
    fn account(owner: Pubkey, data: Vec<u8>, lamports: u64) -> Account {
        Account {
            owner,
            data,
            lamports,
            executable: false,
            rent_epoch: 0,
        }
    }
    fn mint_account() -> Account {
        let mut data = vec![0; MINT_LEN];
        data[44] = 9;
        data[45] = 1;
        account(TOKEN_PROGRAM_ID, data, 200)
    }
    fn token_account(owner: &Pubkey, mint: &Pubkey, amount: u64) -> Account {
        let mut data = vec![0; ACCOUNT_LEN];
        data[..32].copy_from_slice(mint.as_ref());
        data[32..64].copy_from_slice(owner.as_ref());
        data[64..72].copy_from_slice(&amount.to_le_bytes());
        data[108] = 1;
        account(TOKEN_PROGRAM_ID, data, 200)
    }
    fn request(mint: Pubkey) -> Request {
        Request {
            owner: Pubkey::new_unique(),
            native_reserve_lamports: 50,
            tokens: vec![self::mint(mint)],
        }
    }
    fn native(amount: u64) -> Option<Account> {
        Some(account(SYSTEM_PROGRAM_ID, Vec::new(), amount))
    }

    #[test]
    fn missing_accounts_need_rent_and_inventory_in_distinct_units() {
        let req = request(Pubkey::new_unique());
        let report = assess(&req, 42, &[None, Some(mint_account()), None], 100, 200).unwrap();
        assert_eq!(report.funding, Funding::Shortfall);
        assert_eq!(report.slot, 42);
        assert_eq!(report.native.required_lamports, 350);
        assert_eq!(report.native.shortfall_lamports, 350);
        assert_eq!(report.tokens[0].shortfall_atoms, 10);
        assert!(!report.tokens[0].exists);
        // Rent for an empty destination account still counts.
        let req = Request {
            tokens: vec![TokenRequirement {
                atoms: 0,
                ..req.tokens[0]
            }],
            ..req
        };
        let report = assess(
            &req,
            43,
            &[native(350), Some(mint_account()), None],
            100,
            200,
        )
        .unwrap();
        assert_eq!(report.funding, Funding::Sufficient);
        assert_eq!(report.native.creation_rent_lamports, 200);
        assert!(!report.tokens[0].exists);
    }

    #[test]
    fn exact_balance_boundary_preserves_the_native_account_floor() {
        let req = request(Pubkey::new_unique());
        let owned = token_account(&req.owner, &req.tokens[0].mint, 10);
        let report = assess(
            &req,
            42,
            &[native(150), Some(mint_account()), Some(owned.clone())],
            100,
            200,
        )
        .unwrap();
        assert_eq!(report.funding, Funding::Sufficient);
        assert_eq!(report.native.creation_rent_lamports, 0);
        let report = assess(
            &req,
            42,
            &[native(149), Some(mint_account()), Some(owned)],
            100,
            200,
        )
        .unwrap();
        assert_eq!(report.funding, Funding::Shortfall);
        assert_eq!(report.native.shortfall_lamports, 1);
    }

    #[test]
    fn native_sol_does_not_replace_wsol_and_unsynced_lamports_are_not_tokens() {
        let req = request(token::native_mint());
        let report = assess(
            &req,
            42,
            &[native(1_000_000), Some(mint_account()), None],
            100,
            200,
        )
        .unwrap();
        assert_eq!(report.funding, Funding::Shortfall);
        assert_eq!(report.tokens[0].shortfall_atoms, 10);
        let mut owned = token_account(&req.owner, &req.tokens[0].mint, 8);
        owned.data[109..113].copy_from_slice(&1_u32.to_le_bytes());
        owned.data[113..121].copy_from_slice(&200_u64.to_le_bytes());
        owned.lamports = 215;
        let report = assess(
            &req,
            42,
            &[native(150), Some(mint_account()), Some(owned.clone())],
            100,
            200,
        )
        .unwrap();
        assert_eq!(report.tokens[0].available_atoms, 8);
        assert_eq!(report.tokens[0].shortfall_atoms, 2);
        assert_eq!(report.tokens[0].unsynced_native_lamports, Some(7));
        owned.lamports = 207;
        assert!(
            assess(
                &req,
                42,
                &[native(150), Some(mint_account()), Some(owned)],
                100,
                200
            )
            .is_err()
        );
    }

    #[test]
    fn wrong_program_mint_owner_frozen_and_truncated_accounts_are_refused() {
        let req = request(Pubkey::new_unique());
        let valid = token_account(&req.owner, &req.tokens[0].mint, 10);
        let mut variants = vec![valid.clone(); 7];
        variants[0].owner = SYSTEM_PROGRAM_ID;
        variants[1].data[0] ^= 1;
        variants[2].data[32] ^= 1;
        variants[3].data[108] = 2;
        variants[4].data.truncate(64);
        variants[5].data[108] = 3;
        variants[6].executable = true;
        for invalid in variants {
            assert!(
                assess(
                    &req,
                    42,
                    &[native(150), Some(mint_account()), Some(invalid)],
                    100,
                    200
                )
                .is_err()
            );
        }
        let mut mint = mint_account();
        mint.owner = crate::solana::token::TOKEN_2022_PROGRAM_ID;
        assert!(assess(&req, 42, &[native(150), Some(mint), Some(valid)], 100, 200).is_err());
        assert!(
            assess(
                &req,
                42,
                &[
                    Some(account(Pubkey::new_unique(), vec![], 100)),
                    Some(mint_account()),
                    None
                ],
                100,
                200
            )
            .is_err()
        );
        assert!(assess(&req, 42, &[native(150), None, None], 100, 200).is_err());
    }

    #[test]
    fn duplicate_mints_unbounded_requests_and_cost_overflow_are_errors() {
        let mut req = request(Pubkey::new_unique());
        req.tokens.push(req.tokens[0]);
        assert!(req.validate().is_err());
        req.tokens = (0..=TOKENS_MAX)
            .map(|_| mint(Pubkey::new_unique()))
            .collect();
        assert!(req.validate().is_err());
        req.tokens = vec![mint(Pubkey::new_unique())];
        req.native_reserve_lamports = 0;
        assert!(req.validate().is_err());
        req.native_reserve_lamports = u64::MAX;
        assert!(matches!(
            assess(&req, 42, &[None, Some(mint_account()), None], 100, 200),
            Err(Error::Overflow)
        ));
    }
}
