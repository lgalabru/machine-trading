//! Bounded background I/O. Known markets share one coherent account request.
use mtx_addon_kit::solana::chain::{ChainClient, ChainError, client::AccountSnapshot};
use solana_pubkey::Pubkey;

use super::{AccountView, BISONFI_MARKET_TICK, CLOCK, Error, Market, Snapshot, Venue};

/// Sixteen markets need at most 82 accounts including Clock and the shared tick,
/// below getMultipleAccounts' 100-account limit even without shared mints.
pub const MARKETS_MAX: usize = 16;
const ACCOUNTS_MAX: usize = MARKETS_MAX * 5 + 2;

#[derive(Debug, Clone)]
pub struct Watch {
    address: Pubkey,
    market: Market,
}

impl Watch {
    /// The next refresh re-decodes the market and verifies every discovered key.
    pub fn new(address: Pubkey, market: Market) -> Self {
        Self { address, market }
    }
    pub fn address(&self) -> Pubkey {
        self.address
    }
    fn keys(&self) -> [Pubkey; 5] {
        [
            self.address,
            self.market.mints[0],
            self.market.mints[1],
            self.market.vaults[0],
            self.market.vaults[1],
        ]
    }
}

/// Cold discovery only. Cache the returned watch; do not rediscover per size.
pub async fn discover(chain: &dyn ChainClient, address: Pubkey) -> Result<Watch, ChainError> {
    let account = chain
        .get_account(&address)
        .await?
        .ok_or_else(|| error("missing market"))?;
    if account.executable {
        return Err(error("executable market account"));
    }
    let market =
        Market::decode(&account.owner, &account.data).map_err(|e| error(&e.to_string()))?;
    Ok(Watch::new(address, market))
}

/// One network call for every watched market. Per-market rejection does not
/// hide healthy observations. Transport and malformed batches reject the refresh.
/// The caller supplies the I/O deadline and cadence, and publishes immutable
/// results to strategies. No retry, signing, simulation or send occurs here.
pub async fn refresh(
    chain: &dyn ChainClient,
    watches: &[Watch],
) -> Result<Vec<Result<Snapshot, Error>>, ChainError> {
    if watches.is_empty() || watches.len() > MARKETS_MAX {
        return Err(error("watch count"));
    }
    let mut keys = Vec::with_capacity(ACCOUNTS_MAX);
    keys.push(CLOCK);
    for (index, watch) in watches.iter().enumerate() {
        if watches[..index]
            .iter()
            .any(|other| other.address == watch.address)
        {
            return Err(error("duplicate market"));
        }
        for key in watch.keys() {
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        if watch.market.venue == Venue::BisonFi && !keys.contains(&BISONFI_MARKET_TICK) {
            keys.push(BISONFI_MARKET_TICK);
        }
    }
    assert!(keys.len() <= ACCOUNTS_MAX);
    assert!(keys.len() <= mtx_addon_kit::solana::chain::client::SNAPSHOT_ACCOUNTS_MAX);
    let batch = chain.account_snapshot(&keys).await?;
    if batch.accounts.len() != keys.len() {
        return Err(error("account batch size"));
    }
    Ok(watches
        .iter()
        .map(|watch| validate(watch, &keys, &batch))
        .collect())
}

fn validate(watch: &Watch, keys: &[Pubkey], batch: &AccountSnapshot) -> Result<Snapshot, Error> {
    let view = |address: Pubkey| {
        let index = keys
            .iter()
            .position(|key| *key == address)
            .ok_or(Error::Missing)?;
        let account = batch.accounts[index].as_ref().ok_or(Error::Missing)?;
        Ok(AccountView {
            address,
            owner: account.owner,
            data: &account.data,
            slot: batch.slot,
            executable: account.executable,
        })
    };
    let tick = match watch.market.venue {
        Venue::BisonFi => Some(view(BISONFI_MARKET_TICK)?),
        Venue::HumidiFi => None,
    };
    let snapshot = Snapshot::validate(
        view(watch.address)?,
        [view(watch.market.mints[0])?, view(watch.market.mints[1])?],
        [view(watch.market.vaults[0])?, view(watch.market.vaults[1])?],
        view(CLOCK)?,
        tick,
    )?;
    if snapshot.market().venue != watch.market.venue
        || snapshot.market().version != watch.market.version
    {
        return Err(Error::Identity);
    }
    Ok(snapshot)
}

fn error(detail: &str) -> ChainError {
    ChainError::Decode {
        what: "prop-AMM observation",
        detail: detail.into(),
    }
}
