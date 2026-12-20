//! What a strategy made, in the asset it settles in.
//!
//! A strategy that declares a settlement asset (a round trip's
//! `settlement_mint`, or its mandate's inventory numeraire) is measured in
//! that asset, from the risk authority's exact per-execution flows rather
//! than from marks. Its results split into:
//!
//! - **capital**: what funding executions (deployment setup conversions)
//!   moved into or out of the settlement asset; never profit;
//! - **trading**: the settlement-asset change of its own landed executions,
//!   net of their fees and tips when it settles in SOL;
//! - **failure costs**: the network fees of its failed transactions;
//! - **net**: trading minus failure costs, with its peak and drawdown;
//! - **leftover**: balances in any other asset, reported apart and never
//!   added to trading.
//!
//! The marks (`pnl`, `drawdown`, `position`) a strategy's desk reports stay
//! beside these for compatibility; they value the whole wallet in USD, so a
//! funding swap or a move in the settlement asset's price shows in them.
use serde::{Deserialize, Serialize};

use crate::{
    execution::{Phase, Record, Role},
    risk::accounting::{Asset, InventorySnapshot},
};

/// Wrapped SOL's mint: a strategy settling in it counts native SOL as the
/// same asset, so the network fees it pays in lamports are in its units.
pub const WRAPPED_SOL: &str = "So11111111111111111111111111111111111111112";
/// Lamports per SOL, the decimals of the SOL family.
pub const SOL_DECIMALS: u8 = 9;
/// Other assets listed under `leftover`; a wallet holding more is reported
/// as incomplete rather than unbounded.
pub const LEFTOVER_MAX: usize = 16;

/// A strategy's results in its settlement asset, in its smallest units.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Results {
    /// The settlement asset; SOL settlement names wrapped SOL, and counts
    /// native lamports with it.
    pub mint: String,
    /// Its decimals when known (SOL: 9), so clients can show whole units.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decimals: Option<u8>,
    /// A whole unit's price in USD, when the runtime has one (SOL at the
    /// strategy's last mark, a stablecoin at par): a courtesy conversion,
    /// never what the results are measured in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usd_per_unit: Option<f64>,
    /// Funding executions' net change of the settlement asset, their fees
    /// included: capital moved in, never profit.
    #[serde(with = "crate::execution::decimal")]
    pub capital: i128,
    /// Landed trading executions' net change of the settlement asset; with
    /// SOL settlement it already carries their fees and tips.
    #[serde(with = "crate::execution::decimal")]
    pub trading: i128,
    /// Network fees, in lamports, paid by trading transactions that failed
    /// on chain.
    pub failure_cost_lamports: u64,
    /// Fees and tips, in lamports, paid by landed trading transactions;
    /// already inside `trading` when it settles in SOL.
    pub trade_fee_lamports: u64,
    /// `trading` minus failure costs (SOL settlement), or `trading` alone
    /// (failure costs are lamports then, shown beside it).
    #[serde(with = "crate::execution::decimal")]
    pub net: i128,
    /// The highest `net` reached, in execution order, and how far below it
    /// `net` stands.
    #[serde(with = "crate::execution::decimal")]
    pub peak_net: i128,
    #[serde(with = "crate::execution::decimal")]
    pub drawdown: i128,
    pub landed: u32,
    pub failed: u32,
    /// Sent but never landed (a lost bundle auction): no cost.
    pub lost: u32,
    /// Still pending an outcome.
    pub pending: u32,
    pub funding: u32,
    /// The slot setup last finalized in, which tells a record written
    /// before roles apart as funding: a client listing executions marks the
    /// one that finalized there as funding too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub funding_slot: Option<u64>,
    /// The settlement asset held now (native and wrapped SOL together for
    /// SOL settlement), from the latest inventory snapshot. A u64: SOL's
    /// whole supply in lamports fits, and status is read through a flattened
    /// struct, which can't carry u128.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holding: Option<u64>,
    /// Other assets held now, apart from trading.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leftover: Vec<Leftover>,
    /// True when a record's flows were truncated, an outcome predates
    /// classification, or the leftover list was cut: the figures are a
    /// lower bound, not exact.
    pub incomplete: bool,
}

/// An asset held besides the settlement asset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Leftover {
    pub mint: String,
    pub atoms: u64,
}

/// Whether `mint` settles in SOL, counting native lamports with it.
pub fn is_sol(mint: &str) -> bool {
    mint == WRAPPED_SOL
}

fn settles_in(mint: &str, asset: &Asset) -> bool {
    match asset {
        Asset::Native => is_sol(mint),
        Asset::Token { mint: held } => held == mint,
    }
}

/// `strategy`'s results in `mint` from its execution `records`, in any
/// order, and the wallet's latest `inventory`. `funding_slot`, when given,
/// classifies an unlabeled record that finalized in that slot as funding:
/// records written before executions carried a role.
pub fn compute<'a>(
    mint: &str,
    strategy: &str,
    records: impl IntoIterator<Item = &'a Record>,
    inventory: Option<&InventorySnapshot>,
    funding_slot: Option<u64>,
) -> Results {
    assert!(!mint.is_empty(), "a settlement asset is named");
    let sol = is_sol(mint);
    let mut mine: Vec<&Record> = records
        .into_iter()
        .filter(|record| record.strategy == strategy)
        .collect();
    mine.sort_unstable_by_key(|record| record.revision);
    let mut results = Results {
        mint: mint.to_string(),
        decimals: sol.then_some(SOL_DECIMALS),
        usd_per_unit: None,
        capital: 0,
        trading: 0,
        failure_cost_lamports: 0,
        trade_fee_lamports: 0,
        net: 0,
        peak_net: 0,
        drawdown: 0,
        landed: 0,
        failed: 0,
        lost: 0,
        pending: 0,
        funding: 0,
        funding_slot,
        holding: None,
        leftover: vec![],
        incomplete: false,
    };
    for record in mine {
        let delta: i128 = record
            .flows
            .iter()
            .filter(|flow| settles_in(mint, &flow.asset))
            .map(|flow| flow.delta)
            .sum();
        let funding = record.role == Role::Funding
            || (record.role == Role::Trade
                && funding_slot.is_some()
                && record.slot == funding_slot
                && record.phase == Phase::Finalized);
        if funding {
            results.funding += 1;
            if record.phase == Phase::Finalized {
                results.capital += delta;
                results.incomplete |= !record.flows_complete;
            }
            continue;
        }
        match record.phase {
            Phase::Finalized => {
                results.landed += 1;
                results.trading += delta;
                results.trade_fee_lamports = results
                    .trade_fee_lamports
                    .saturating_add(record.fee_lamports.unwrap_or(0));
                results.incomplete |= !record.flows_complete;
            }
            Phase::FinalizedFailed => {
                results.failed += 1;
                results.failure_cost_lamports = results
                    .failure_cost_lamports
                    .saturating_add(record.fee_lamports.unwrap_or(0));
            }
            Phase::Expired => {
                let fee = record.fee_lamports.unwrap_or(0);
                if fee == 0 {
                    results.lost += 1;
                } else {
                    results.failed += 1;
                    results.failure_cost_lamports =
                        results.failure_cost_lamports.saturating_add(fee);
                }
            }
            Phase::SettledUnclassified => {
                // Older records can't say whether they succeeded.
                results.incomplete = true;
                results.failure_cost_lamports = results
                    .failure_cost_lamports
                    .saturating_add(record.fee_lamports.unwrap_or(0));
            }
            Phase::Admitted | Phase::Submitted | Phase::Unconfirmed => results.pending += 1,
        }
        results.net = net(sol, results.trading, results.failure_cost_lamports);
        results.peak_net = results.peak_net.max(results.net);
    }
    results.net = net(sol, results.trading, results.failure_cost_lamports);
    results.peak_net = results.peak_net.max(results.net);
    results.drawdown = results.peak_net - results.net;
    assert!(results.drawdown >= 0, "net never stands above its peak");
    if let Some(inventory) = inventory {
        holdings(&mut results, mint, inventory);
    }
    results
}

fn net(sol: bool, trading: i128, failure_cost_lamports: u64) -> i128 {
    if sol {
        trading - i128::from(failure_cost_lamports)
    } else {
        trading
    }
}

fn holdings(results: &mut Results, mint: &str, inventory: &InventorySnapshot) {
    let mut holding = if is_sol(mint) {
        inventory.native_lamports
    } else {
        0
    };
    let mut others: std::collections::BTreeMap<&str, u64> = std::collections::BTreeMap::new();
    for token in &inventory.tokens {
        if token.mint == mint {
            holding = holding.saturating_add(token.atoms);
        } else if token.atoms > 0 {
            let total = others.entry(token.mint.as_str()).or_insert(0);
            *total = total.saturating_add(token.atoms);
        }
    }
    results.holding = Some(holding);
    results.incomplete |= others.len() > LEFTOVER_MAX;
    results.leftover = others
        .into_iter()
        .take(LEFTOVER_MAX)
        .map(|(mint, atoms)| Leftover {
            mint: mint.to_string(),
            atoms,
        })
        .collect();
    assert!(results.leftover.len() <= LEFTOVER_MAX);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        execution::Flow,
        risk::accounting::{Asset, TokenHolding},
    };

    const USDC: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";

    fn record(
        revision: u64,
        phase: Phase,
        role: Role,
        fee: u64,
        flows: &[(Asset, i128)],
    ) -> Record {
        Record {
            revision,
            signature: format!("sig{revision}"),
            strategy: "s".into(),
            phase,
            role,
            admitted_ms: Some(1),
            updated_ms: Some(2),
            slot: Some(100 + revision),
            fee_lamports: Some(fee),
            error: None,
            failure: None,
            flows: flows
                .iter()
                .map(|(asset, delta)| Flow {
                    asset: asset.clone(),
                    delta: *delta,
                })
                .collect(),
            flows_complete: true,
            legs: vec![],
            last_valid_block_height: None,
        }
    }
    fn wsol() -> Asset {
        Asset::Token {
            mint: WRAPPED_SOL.into(),
        }
    }
    fn usdc() -> Asset {
        Asset::Token { mint: USDC.into() }
    }

    #[test]
    fn a_setup_swap_is_capital_not_profit() {
        let setup = record(
            1,
            Phase::Finalized,
            Role::Funding,
            5_000,
            &[
                (Asset::Native, -5_000),
                (usdc(), -23_677_975),
                (wsol(), 399_990_000),
            ],
        );
        let results = compute(WRAPPED_SOL, "s", [&setup], None, None);
        assert_eq!(results.capital, 399_985_000);
        assert_eq!((results.trading, results.net, results.funding), (0, 0, 1));
        assert_eq!(results.landed, 0, "funding is not a landed trade");
    }

    #[test]
    fn an_unlabeled_record_in_the_setup_slot_is_funding() {
        let setup = record(1, Phase::Finalized, Role::Trade, 5_000, &[(wsol(), 400)]);
        let results = compute(WRAPPED_SOL, "s", [&setup], None, Some(101));
        assert_eq!(
            (results.capital, results.trading, results.funding),
            (400, 0, 1)
        );
        let elsewhere = compute(WRAPPED_SOL, "s", [&setup], None, Some(7));
        assert_eq!((elsewhere.capital, elsewhere.trading), (0, 400));
    }

    #[test]
    fn a_profitable_round_trip_counts_its_fee_and_tip_in_sol() {
        let trade = record(
            2,
            Phase::Finalized,
            Role::Trade,
            6_000,
            &[(Asset::Native, -26_000), (wsol(), 1_000_000)],
        );
        let results = compute(WRAPPED_SOL, "s", [&trade], None, None);
        assert_eq!(
            (results.trading, results.net, results.landed),
            (974_000, 974_000, 1)
        );
        assert_eq!(results.trade_fee_lamports, 6_000);
    }

    #[test]
    fn a_reverted_send_is_a_failure_cost_and_a_lost_bundle_costs_nothing() {
        let win = record(1, Phase::Finalized, Role::Trade, 5_000, &[(wsol(), 50_000)]);
        let reverted = record(
            2,
            Phase::FinalizedFailed,
            Role::Trade,
            12_000,
            &[(Asset::Native, -12_000)],
        );
        let lost = record(3, Phase::Expired, Role::Trade, 0, &[]);
        let results = compute(WRAPPED_SOL, "s", [&lost, &reverted, &win], None, None);
        assert_eq!(results.failure_cost_lamports, 12_000);
        assert_eq!((results.failed, results.lost, results.landed), (1, 1, 1));
        assert_eq!(results.net, 38_000);
        assert_eq!(results.peak_net, 50_000);
        assert_eq!(
            results.drawdown, 12_000,
            "drawdown measured on net, in order"
        );
    }

    #[test]
    fn a_token_settlement_keeps_fees_beside_its_units() {
        let trade = record(
            1,
            Phase::Finalized,
            Role::Trade,
            5_000,
            &[(Asset::Native, -5_000), (usdc(), 12_345)],
        );
        let failed = record(2, Phase::FinalizedFailed, Role::Trade, 9_000, &[]);
        let results = compute(USDC, "s", [&trade, &failed], None, None);
        assert_eq!((results.trading, results.net), (12_345, 12_345));
        assert_eq!(results.failure_cost_lamports, 9_000);
        assert_eq!(results.decimals, None);
    }

    #[test]
    fn leftover_inventory_is_separate_from_trading() {
        let inventory = InventorySnapshot {
            owner: "w".into(),
            slot: 9,
            native_lamports: 25_000_000,
            tokens: vec![
                TokenHolding {
                    account: "a".into(),
                    mint: WRAPPED_SOL.into(),
                    atoms: 400_000_000,
                    frozen: false,
                    native_backing_and_rent_lamports: 0,
                },
                TokenHolding {
                    account: "b".into(),
                    mint: USDC.into(),
                    atoms: 1_321_301,
                    frozen: false,
                    native_backing_and_rent_lamports: 0,
                },
            ],
        };
        let results = compute(WRAPPED_SOL, "s", [], Some(&inventory), None);
        assert_eq!(results.holding, Some(425_000_000));
        assert_eq!(
            results.leftover,
            vec![Leftover {
                mint: USDC.into(),
                atoms: 1_321_301
            }]
        );
        assert_eq!((results.trading, results.net), (0, 0));
    }

    #[test]
    fn other_strategies_and_pending_sends_never_count() {
        let mut theirs = record(1, Phase::Finalized, Role::Trade, 0, &[(wsol(), 9)]);
        theirs.strategy = "other".into();
        let pending = record(2, Phase::Submitted, Role::Trade, 0, &[]);
        let results = compute(WRAPPED_SOL, "s", [&theirs, &pending], None, None);
        assert_eq!((results.trading, results.pending), (0, 1));
    }

    #[test]
    fn status_carrying_results_reads_back_through_its_flattened_state() {
        let status = crate::control::StrategyStatus {
            trigger_timing: Vec::new(),
            hot_reads: None,
            candidates: None,
            setup: None,
            name: "s".into(),
            state: crate::control::StrategyState::Running,
            symbol: "SOL".into(),
            authority: String::new(),
            cap: 1.0,
            max_drawdown: 1.0,
            steps: 0,
            skipped: 0,
            shadow: false,
            last_step_ms: None,
            sends_landed: 0,
            sends_failed: 0,
            last_send_error: None,
            last_slot: None,
            position: None,
            pnl: None,
            drawdown: None,
            results: Some(compute(
                WRAPPED_SOL,
                "s",
                [],
                Some(&InventorySnapshot {
                    owner: "w".into(),
                    slot: 1,
                    native_lamports: u64::MAX,
                    tokens: vec![],
                }),
                None,
            )),
            since_ms: None,
            family: None,
            component: None,
        };
        let json = serde_json::to_string(&status).unwrap();
        let read: crate::control::StrategyStatus = serde_json::from_str(&json).unwrap();
        assert_eq!(read.results.unwrap().holding, Some(u64::MAX));
    }

    #[test]
    fn results_survive_serialization() {
        let trade = record(1, Phase::Finalized, Role::Trade, 0, &[(wsol(), -3)]);
        let results = compute(WRAPPED_SOL, "s", [&trade], None, None);
        let json = serde_json::to_string(&results).unwrap();
        assert!(json.contains("\"trading\":\"-3\""), "{json}");
        assert_eq!(serde_json::from_str::<Results>(&json).unwrap(), results);
    }
}
