//! A session's other entrants: the strategies that trade the same world as
//! the bot, each with its own wallet, its own guarded endpoint, its own
//! desk and its own report (RFD 0012, step 1).
//!
//! Entrant 0 is the session's bot, which the session loop runs as it always
//! has. Entrants 1 and on are strategy components only, on a session whose
//! scenario has a transaction layer: every entrant's sends go to the same
//! pool under its own sender name ([`crate::txlayer::engine::entrant_sender`]),
//! so the layer's builder orders them all by the same rules (leader,
//! latency, priority per compute unit, tips; ties by a seeded hash of the
//! sender, never by wall time).
//!
//! **Turn order.** Each step, the bot takes its turn, then entrants 1, 2,
//! and so on. The order decides nothing: under the layer every send is
//! pooled, none runs during the turns, so every entrant reads the same chain
//! and its sends rank only by what they pay and the seeded tie-break.
//!
//! **Not yet.** A scenario's `stop_out` is refused in a session with
//! entrants (one entrant's close would end everyone's session), and only
//! amm sessions take entrants.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use solana_keypair::Keypair;
use solana_signer::Signer;

use crate::{
    Error, Result,
    guard::Guard,
    session::{Account, StepRecord, TurnReport},
    txlayer::{TxEngine, engine::EntrantLayer},
};

/// The most strategies one session hosts, the bot included: twenty fit the
/// turn budget of a step on the benchmark machine (RFD 0012, open question
/// "How many seats fit a step?").
pub const ENTRANTS_MAX: usize = crate::txlayer::engine::ENTRANTS_MAX;

/// An entrant as its session's kind prepares it: its wallet, funded as the
/// bot's is; its guarded endpoint; and the account the session measures.
pub(crate) struct EntrantSetup {
    pub key: Keypair,
    pub guard: Guard,
    pub account: Box<dyn Account>,
}

/// One entrant beyond the bot, running.
pub(crate) struct Entrant {
    /// Its sender name in the transaction layer.
    pub sender: String,
    pub dir: PathBuf,
    pub key: Keypair,
    pub guard: Guard,
    pub account: Box<dyn Account>,
    pub bot: crate::wasm::WasmBot,
    pub steps: Vec<StepRecord>,
    pub turns: TurnReport,
}

/// What one entrant made in a session with several.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EntrantReport {
    /// Its sender name: `bot` for the session's bot, `bot/<n>` for the rest.
    pub name: String,
    /// The strategy directory it ran from.
    pub dir: String,
    /// Its wallet, base58.
    pub wallet: String,
    pub start_value_usd: f64,
    pub end_value_usd: f64,
    pub pnl_usd: f64,
    pub max_drawdown_usd: f64,
    pub turns: TurnReport,
    /// Its sends under the transaction layer, and what they paid.
    pub tx_layer: EntrantLayer,
}

/// How each entrant ranks against the others in its session: the field is
/// the only fair yardstick, since the reference and no-trade sessions ran in
/// worlds without the other entrants.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FieldScore {
    /// The field's median PnL.
    pub median_pnl_usd: f64,
    /// Each entrant, best PnL first.
    pub ranking: Vec<Ranked>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Ranked {
    pub name: String,
    /// 1 for the best PnL; ties share the better rank.
    pub rank: usize,
    pub pnl_usd: f64,
    /// Its PnL less the field's median.
    pub edge_usd: f64,
}

/// Check the entrants' directories before anything starts: within the
/// bound, each a strategy component.
pub(crate) fn validate(
    bot_dir: &Path,
    dirs: &[PathBuf],
    scenario: &crate::scenario::Scenario,
) -> Result<()> {
    let invalid = |reason: String| Error::InvalidScenario {
        path: scenario.name.clone().into(),
        reason,
    };
    if dirs.len() + 1 > ENTRANTS_MAX {
        return Err(invalid(format!(
            "{} entrants, past the {ENTRANTS_MAX} a session hosts",
            dirs.len() + 1
        )));
    }
    if scenario.tx_layer.is_none() {
        return Err(invalid(
            "entrants share the transaction layer: the scenario has none".into(),
        ));
    }
    if scenario.amm.is_none() {
        return Err(invalid("only amm sessions take entrants yet".into()));
    }
    if scenario.stop_out.is_some() {
        return Err(invalid(
            "a stop-out would end every entrant's session: not with entrants yet".into(),
        ));
    }
    for dir in std::iter::once(bot_dir).chain(dirs.iter().map(PathBuf::as_path)) {
        if crate::wasm::component_in(dir).is_none() {
            return Err(invalid(format!(
                "{}: entrants are strategy components (a bot.wasm)",
                dir.display()
            )));
        }
    }
    Ok(())
}

/// Everything an entrant's start shares with the bot's.
pub(crate) struct Launch<'a> {
    pub engine: &'a std::sync::Arc<TxEngine>,
    pub env: &'a mtx_kit::BotEnv,
    pub mandate: &'a mtx_core::mandate::Mandate,
    /// The session's clock as the bot's start got it, built anew for each
    /// entrant.
    pub clock: &'a (dyn Fn() -> crate::wasm::Clock + Sync),
    pub end_slot: u64,
    pub logs: &'a Path,
}

impl Entrant {
    /// Start entrant `index` (from 1) from `dir`, on `setup`: its guard
    /// sends into the layer as its own sender, and its component trades
    /// through its own desk.
    pub(crate) async fn start(
        index: usize,
        dir: &Path,
        setup: EntrantSetup,
        launch: &Launch<'_>,
    ) -> Result<Entrant> {
        assert!(
            (1..ENTRANTS_MAX).contains(&index),
            "entrant 0 is the bot; at most {ENTRANTS_MAX} in all"
        );
        let component = crate::wasm::component_in(dir).ok_or_else(|| Error::InvalidScenario {
            path: dir.to_path_buf(),
            reason: "an entrant is a strategy component".into(),
        })?;
        let sender = crate::txlayer::engine::entrant_sender(index);
        setup
            .guard
            .set_tx_layer(launch.engine.clone(), sender.clone());
        let mut env = launch.env.clone();
        env.rpc_url = setup.guard.url().to_string();
        let desk = setup
            .account
            .desk(
                &setup.guard.host_url(),
                &setup.key,
                &env,
                launch.mandate,
                Some(launch.engine.clone()),
            )
            .await?;
        let log_path = launch.logs.join(format!("entrant-{index}.log"));
        let log = std::fs::File::create(&log_path).map_err(crate::error::io_error(&log_path))?;
        let bot = crate::wasm::start(
            &component,
            &env.rpc_url,
            (launch.clock)(),
            crate::wasm::Terms {
                end_slot: launch.end_slot,
                mandate: launch.mandate,
                cap: env.max_position,
                max_drawdown: env.max_drawdown_usd,
            },
            desk,
            Box::new(log),
            None,
            None,
        )
        .await?;
        assert_eq!(
            crate::txlayer::engine::entrant_sender(index),
            sender,
            "the guard and the report name the entrant alike"
        );
        Ok(Entrant {
            sender,
            dir: dir.to_path_buf(),
            key: setup.key,
            guard: setup.guard,
            account: setup.account,
            bot,
            steps: Vec::new(),
            turns: TurnReport::default(),
        })
    }

    /// After step `k`'s blocks landed: measure the entrant's account.
    pub(crate) async fn measure(&mut self, k: u64, slot: u64, at: u64) -> Result<()> {
        let measured = self.account.step(k, slot, at).await?;
        self.steps.push(measured);
        assert!(self.steps.len() as u64 <= k + 1, "one record a step");
        Ok(())
    }

    /// The entrant's turn at step `k`: told its account as of its last
    /// measure, then handed the step.
    pub(crate) async fn turn(&mut self, mut step: mtx_core::turns::Step) -> Result<()> {
        let k = step.k;
        self.guard.set_step(k);
        self.guard.set_turn(true);
        if let Some(now) = self.steps.last() {
            let peak = self
                .steps
                .iter()
                .map(|r| r.value_usd - r.hold_usd)
                .fold(self.account.start_value_usd(), f64::max);
            let before = self
                .steps
                .len()
                .checked_sub(2)
                .map_or(0.0, |i| self.steps[i].position);
            self.bot.measured(crate::wasm::Account {
                value_usd: now.value_usd,
                pnl_usd: now.pnl_usd,
                drawdown_usd: peak - (now.value_usd - now.hold_usd),
                position: now.position,
                position_change: now.position - before,
                level_usd: now.level_usd,
                impact_bps: now.impact_bps,
                trades: now.trades,
                valued_at_usd: None,
            });
        }
        self.account.turn_data(&mut step).await?;
        // Fuel, not wall time, bounds a component's turn: the clock here
        // is only reported, never decides anything.
        let started = std::time::Instant::now();
        let answered = self.bot.turn(&step, self.account.wallet()).await;
        let took = started.elapsed();
        if !answered {
            self.turns.overran += 1;
        }
        self.turns.steps += 1;
        self.turns.wall_ms += took.as_millis() as u64;
        self.guard.set_turn(false);
        Ok(())
    }

    /// The session is over: stop the component and report what it made,
    /// its wallet's SOL fees counted when the layer says so.
    pub(crate) async fn finish(
        mut self,
        engine: &TxEngine,
        rpc: &solana_rpc_client::rpc_client::RpcClient,
        start_wallet: &crate::txlayer::fees::Wallet,
        fees_usd: Option<f64>,
    ) -> Result<EntrantReport> {
        self.bot.end().await;
        let (used, max_call) = self.bot.fuel();
        self.turns.fuel_used = Some(used);
        self.turns.fuel_max_call = Some(max_call);
        self.turns.stopped = self.bot.stopped.clone();
        let end_wallet = crate::txlayer::fees::Wallet::read(rpc, &self.key.pubkey())?;
        let start_value_usd = self.account.start_value_usd();
        let last = self.steps.last();
        let mut end_value_usd = last.map_or(start_value_usd, |s| s.value_usd);
        let paid_usd = fees_usd.map_or(0.0, |sol_usd| {
            end_wallet.value_change_usd(start_wallet, engine.route_fees(&self.sender), sol_usd)
        });
        end_value_usd += paid_usd;
        let peak = self
            .steps
            .iter()
            .map(|s| s.value_usd)
            .fold(start_value_usd, f64::max);
        let max_drawdown_usd = self
            .steps
            .iter()
            .scan(start_value_usd, |peak, s| {
                *peak = peak.max(s.value_usd);
                Some(*peak - s.value_usd)
            })
            .fold(0.0, f64::max);
        assert!(peak >= start_value_usd, "a peak is at least the start");
        Ok(EntrantReport {
            name: self.sender.clone(),
            dir: self.dir.display().to_string(),
            wallet: self.key.pubkey().to_string(),
            start_value_usd,
            end_value_usd,
            pnl_usd: end_value_usd - start_value_usd,
            max_drawdown_usd,
            turns: self.turns,
            tx_layer: engine
                .entrant_report(&self.sender, Some(end_wallet.change_since(start_wallet))),
        })
    }
}

/// The most bytes a field's seed may hold: a label or a secret, never a
/// file.
pub const SEED_BYTES_MAX: usize = 256;

/// Run one session of `scenario` on `snapshot_dir` hosting the strategy
/// components in `bots`, the first as the session's bot, with logs under
/// `logs`. Every key the session draws (the entrants' wallets, the actors',
/// the strategies' seeds) comes from `seed`, so the same field on the same
/// seed plays the same session.
pub async fn run_field(
    snapshot_dir: &Path,
    scenario: &crate::scenario::Scenario,
    bots: &[PathBuf],
    logs: &Path,
    seed: &str,
) -> Result<crate::session::SessionReport> {
    if bots.is_empty() || bots.len() > ENTRANTS_MAX {
        return Err(Error::InvalidScenario {
            path: scenario.name.clone().into(),
            reason: format!(
                "a field holds 1 to {ENTRANTS_MAX} strategies, not {}",
                bots.len()
            ),
        });
    }
    if seed.is_empty() || seed.len() > SEED_BYTES_MAX {
        return Err(Error::InvalidScenario {
            path: scenario.name.clone().into(),
            reason: format!("a field's seed holds 1 to {SEED_BYTES_MAX} bytes"),
        });
    }
    std::fs::create_dir_all(logs).map_err(crate::error::io_error(logs))?;
    let keys = crate::keys::SessionKeys::from_eval_seed(seed.as_bytes());
    let bot_log = logs.join(format!("{}.log", scenario.name));
    let report = crate::session::run(crate::session::SessionOptions {
        snapshot_dir,
        scenario,
        bot_dir: &bots[0],
        bot_log: &bot_log,
        slot: None,
        regime: None,
        cranks: None,
        trusted: false,
        observer: None,
        keys: keys.session(&format!("field/{}", scenario.name)),
        rules: crate::session::Rules::default(),
        host: None,
        entrants: &bots[1..],
    })
    .await?;
    assert!(
        bots.len() == 1 || report.entrants.len() == bots.len(),
        "a field reports every entrant"
    );
    Ok(report)
}

/// The bot's entry in a field, from its session report: entrant 0, its
/// layer's sends and fees `layer`.
pub(crate) fn bot_entry(
    report: &crate::session::SessionReport,
    dir: &Path,
    wallet: &solana_pubkey::Pubkey,
    layer: EntrantLayer,
) -> EntrantReport {
    assert!(
        (report.end_value_usd - report.start_value_usd - report.pnl_usd).abs() < 1e-6,
        "the bot's PnL is its value's change"
    );
    EntrantReport {
        name: crate::txlayer::engine::BOT.to_string(),
        dir: dir.display().to_string(),
        wallet: wallet.to_string(),
        start_value_usd: report.start_value_usd,
        end_value_usd: report.end_value_usd,
        pnl_usd: report.pnl_usd,
        max_drawdown_usd: report.max_drawdown_usd,
        turns: report.turns.clone(),
        tx_layer: layer,
    }
}

/// Rank `entrants` by PnL against the field's median.
pub fn field_score(entrants: &[EntrantReport]) -> FieldScore {
    assert!(!entrants.is_empty(), "a field has an entrant");
    let mut pnls: Vec<f64> = entrants.iter().map(|e| e.pnl_usd).collect();
    pnls.sort_by(f64::total_cmp);
    let middle = pnls.len() / 2;
    let median_pnl_usd = if pnls.len() % 2 == 1 {
        pnls[middle]
    } else {
        (pnls[middle - 1] + pnls[middle]) / 2.0
    };
    let mut ranking: Vec<Ranked> = entrants
        .iter()
        .map(|e| Ranked {
            name: e.name.clone(),
            rank: 0,
            pnl_usd: e.pnl_usd,
            edge_usd: e.pnl_usd - median_pnl_usd,
        })
        .collect();
    // Best first; equal PnLs keep the session's order, and share a rank.
    ranking.sort_by(|a, b| b.pnl_usd.total_cmp(&a.pnl_usd));
    for at in 0..ranking.len() {
        ranking[at].rank = match at {
            0 => 1,
            _ if ranking[at].pnl_usd == ranking[at - 1].pnl_usd => ranking[at - 1].rank,
            _ => at + 1,
        };
    }
    assert_eq!(ranking.len(), entrants.len(), "every entrant ranked");
    FieldScore {
        median_pnl_usd,
        ranking,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entrant(name: &str, pnl_usd: f64) -> EntrantReport {
        EntrantReport {
            name: name.into(),
            dir: String::new(),
            wallet: String::new(),
            start_value_usd: 1_000.0,
            end_value_usd: 1_000.0 + pnl_usd,
            pnl_usd,
            max_drawdown_usd: 0.0,
            turns: TurnReport::default(),
            tx_layer: EntrantLayer::default(),
        }
    }

    fn practice() -> crate::scenario::Scenario {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../bench/tasks/backrun-thin-pools/environment/practice/practice-1.json");
        crate::scenario::Scenario::load(&path).expect("a practice scenario")
    }

    #[test]
    fn a_field_refuses_what_it_cant_host() {
        let scenario = practice();
        assert!(scenario.tx_layer.is_some() && scenario.amm.is_some());
        let dir = std::env::temp_dir().join("mtx-entrants-no-wasm");
        std::fs::create_dir_all(&dir).unwrap();
        let reason = |result: Result<()>| match result {
            Err(Error::InvalidScenario { reason, .. }) => reason,
            other => panic!("refused, not {other:?}"),
        };
        // Past the bound, whatever the directories hold.
        let many = vec![dir.clone(); ENTRANTS_MAX];
        assert!(reason(validate(&dir, &many, &scenario)).contains("past the"));
        // Not a component.
        assert!(reason(validate(&dir, std::slice::from_ref(&dir), &scenario)).contains("bot.wasm"));
        // No transaction layer to share.
        let mut bare = scenario.clone();
        bare.tx_layer = None;
        assert!(
            reason(validate(&dir, std::slice::from_ref(&dir), &bare)).contains("transaction layer")
        );
        // A stop-out would end everyone's session.
        let mut stopping = scenario;
        stopping.stop_out = Some(
            serde_json::from_value(serde_json::json!({"on": ["drawdown"], "close": "market"}))
                .unwrap(),
        );
        assert!(reason(validate(&dir, std::slice::from_ref(&dir), &stopping)).contains("stop-out"));
    }

    #[test]
    fn a_field_ranks_by_pnl_against_its_median() {
        let score = field_score(&[
            entrant("bot", 5.0),
            entrant("bot/1", 20.0),
            entrant("bot/2", -3.0),
        ]);
        assert_eq!(score.median_pnl_usd, 5.0);
        let names: Vec<&str> = score.ranking.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["bot/1", "bot", "bot/2"]);
        assert_eq!(score.ranking[0].edge_usd, 15.0);
        assert_eq!(score.ranking[2].edge_usd, -8.0);
        // An even field's median sits between its middle two; ties share a rank.
        let tied = field_score(&[
            entrant("bot", 4.0),
            entrant("bot/1", 4.0),
            entrant("bot/2", 0.0),
            entrant("bot/3", 10.0),
        ]);
        assert_eq!(tied.median_pnl_usd, 4.0);
        let ranks: Vec<usize> = tied.ranking.iter().map(|r| r.rank).collect();
        assert_eq!(ranks, [1, 2, 2, 4]);
    }
}
