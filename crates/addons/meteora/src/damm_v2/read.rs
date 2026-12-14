//! Bounded batched reads. Call from an I/O worker, not a strategy's quote loop.
use mtx_addon_kit::solana::chain::{ChainClient, ChainError};
use solana_pubkey::Pubkey;

use super::{AccountView, Observation, Pool, Snapshot};
pub const CLOCK: Pubkey = solana_pubkey::pubkey!("SysvarC1ock11111111111111111111111111111111");
/// Decode a trusted bank's clock, refusing negative time and unknown layouts.
pub fn clock(data: &[u8]) -> Result<Observation, super::Error> {
    if data.len() != 40 {
        return Err(super::Error::Account);
    }
    let slot = u64::from_le_bytes(data[..8].try_into().expect("clock slot"));
    let epoch = u64::from_le_bytes(data[16..24].try_into().expect("clock epoch"));
    let seconds = i64::from_le_bytes(data[32..40].try_into().expect("clock time"));
    let timestamp_s = u64::try_from(seconds).map_err(|_| super::Error::Observation)?;
    if slot == 0 || timestamp_s == 0 {
        return Err(super::Error::Observation);
    }
    Ok(Observation {
        slot,
        epoch,
        timestamp_s,
    })
}
/// Discovery reads the pool once, then re-reads it with mints, vaults and clock
/// in one batch. The final batch validates the identities, so discovery races
/// refuse instead of combining states from different banks.
pub async fn read(chain: &dyn ChainClient, address: Pubkey) -> Result<Snapshot, ChainError> {
    let error = |detail: &str| ChainError::Decode {
        what: "Meteora snapshot",
        detail: detail.into(),
    };
    let initial = chain
        .get_account(&address)
        .await?
        .ok_or_else(|| error("missing pool"))?;
    let pool = Pool::decode(&initial.owner, &initial.data).map_err(|e| error(&e.to_string()))?;
    read_known(chain, address, &pool).await
}
/// Known pools need one getMultipleAccounts request per refresh.
pub async fn read_known(
    chain: &dyn ChainClient,
    address: Pubkey,
    pool: &Pool,
) -> Result<Snapshot, ChainError> {
    let error = |detail: &str| ChainError::Decode {
        what: "Meteora snapshot",
        detail: detail.into(),
    };
    let keys = [
        address,
        pool.mints[0],
        pool.mints[1],
        pool.vaults[0],
        pool.vaults[1],
        CLOCK,
    ];
    let batch = chain.account_snapshot(&keys).await?;
    if batch.accounts.len() != keys.len() {
        return Err(error("batch size"));
    }
    let accounts = batch
        .accounts
        .iter()
        .map(|a| a.as_ref().ok_or_else(|| error("missing account")))
        .collect::<Result<Vec<_>, _>>()?;
    let observed = clock(&accounts[5].data).map_err(|e| error(&e.to_string()))?;
    if (observed.slot < batch.slot || observed.slot.saturating_sub(batch.slot) > 1)
        || accounts[5].owner
            != solana_pubkey::pubkey!("Sysvar1111111111111111111111111111111111111")
    {
        return Err(error("clock context"));
    }
    let view = |i: usize| AccountView {
        address: keys[i],
        owner: accounts[i].owner,
        data: &accounts[i].data,
        slot: batch.slot,
    };
    Snapshot::validate(view(0), [view(1), view(2)], [view(3), view(4)], observed)
        .map_err(|e| error(&e.to_string()))
}
