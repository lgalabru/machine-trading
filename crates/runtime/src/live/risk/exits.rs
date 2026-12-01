//! Reserved fee and capacity headroom for a trusted host's exit capability.
use mtx_core::risk::{ExitReserve, RiskEnforcer};
use serde::{Deserialize, Serialize};

use super::{Config, debug};

/// This value comes from the transport constructed by the runtime, never from
/// a guest order, arbitrary instruction label or model proposal.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub(super) enum Purpose {
    #[default]
    Orders,
    HostExit,
}

pub(super) fn validate(config: &Config) -> Result<(), String> {
    let Some(reserve) = config.exit_reserve else {
        return Ok(());
    };
    if reserve.pending == 0 || reserve.pending > config.pending_max {
        return Err("exit pending reserve exceeds authority capacity".into());
    }
    let required_fee = config
        .transaction_fee_lamports_max
        .checked_mul(u64::from(reserve.pending))
        .ok_or("exit fee reserve overflow")?;
    if required_fee == 0 || reserve.fee_lamports < required_fee {
        return Err("exit fee reserve must cover reserved slots at the transaction ceiling".into());
    }
    for limit in std::iter::once(&config.portfolio_fee_lamports)
        .chain(config.wallets.values())
        .chain(config.strategies.values())
    {
        if *limit != 0 && reserve.fee_lamports > *limit {
            return Err("exit reserve exceeds a scope budget".into());
        }
    }
    Ok(())
}

pub(super) fn headroom(config: &Config, purpose: Purpose) -> Result<ExitReserve, String> {
    let empty = ExitReserve {
        fee_lamports: 0,
        pending: 0,
    };
    match purpose {
        Purpose::Orders => Ok(config.exit_reserve.unwrap_or(empty)),
        Purpose::HostExit => config
            .exit_reserve
            .map(|_| empty)
            .ok_or_else(|| "host exits require an explicit exit reserve".into()),
    }
}

pub(super) fn check(
    ledger: &RiskEnforcer,
    fee: u64,
    headroom: ExitReserve,
    pending_max: u32,
    purpose: Purpose,
) -> Result<(), String> {
    assert!(headroom.pending <= pending_max);
    if ledger.budget().limit == 0 {
        return Err("risk scope is unfunded".into());
    }
    if ledger.pending_count() >= (pending_max - headroom.pending) as usize {
        return Err("pending capacity reserved for host exits".into());
    }
    let amount = fee
        .checked_add(headroom.fee_lamports)
        .ok_or("exit reserve overflow")?;
    match purpose {
        Purpose::Orders => ledger.check(amount),
        Purpose::HostExit => ledger.check_exit(amount),
    }
    .map_err(debug)
}
