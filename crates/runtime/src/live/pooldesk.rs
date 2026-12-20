//! What a strategy on pools is shown each step (`AddStrategy::pools`): the
//! bench's atomic arbitrage bots, hosted on the chain in shadow.
//!
//! A session measures its bot's wallet and tells it of each large swap as
//! a trigger. Here nothing settles and nobody lands swaps for the bot, so:
//!
//! - the wallet is on paper ([`PoolsSpec::paper_base`]): a strategy sizes
//!   its routes on what it holds, and a shadow key holds nothing;
//! - each pool is read from the node every step, for its price each way
//!   and the paper wallet's value;
//! - a pool whose price moved [`PoolsSpec::trigger_bps`] since the last
//!   step is the step's trigger, as a session's large swap is. Its size
//!   isn't known, only its side;
//! - with [`PoolsSpec::predict_from_deshred`], a step with no such move
//!   may still have a trigger: a swap seen before replay that would move a
//!   pool that much (`live::pending`'s predictors), marked predicted.
//!
//! Its routes go nowhere: the shadow chain writes each transaction down
//! (`live::shadow`).

use std::sync::Arc;

use mtx_core::{
    Side,
    control::PoolsSpec,
    mandate::MarketRef,
    session::{VenueReading, Wallet},
    turns::Trigger,
};
use mtx_kit::{chain::ChainClient, protocols::USDC_MINT};
use solana_pubkey::Pubkey;

use crate::venue::amm;

/// Pools one strategy trades at most: the bench's reference bots list 12,
/// and every one is read from the node each step.
pub const POOLS_MAX: usize = 12;

const WRAPPED_SOL_MINT: Pubkey =
    solana_pubkey::pubkey!("So11111111111111111111111111111111111111112");

/// Whether `spec` can be hosted: pools to trade, something to trade with,
/// a trigger that is a move.
pub fn validate(spec: &PoolsSpec) -> Result<(), String> {
    if !(2..=POOLS_MAX).contains(&spec.venues.len()) {
        return Err(format!(
            "{} pools: a route needs two, and {POOLS_MAX} are read a step at most",
            spec.venues.len()
        ));
    }
    let mut seen: Vec<&MarketRef> = spec.venues.iter().collect();
    seen.sort();
    if seen.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err("a pool named twice".into());
    }
    if !(spec.paper_base.is_finite() && spec.paper_base > 0.0) {
        return Err(format!("paper_base {}: above zero", spec.paper_base));
    }
    if !(spec.trigger_bps.is_finite() && spec.trigger_bps > 0.0) {
        return Err(format!("trigger_bps {}: above zero", spec.trigger_bps));
    }
    if let Some(bundle) = &spec.bundle {
        if spec.roundtrip.is_none() {
            return Err("bundle delivery tips round trips only: it needs `roundtrip`".into());
        }
        bundle.validate()?;
    }
    if let Some(reactive) = &spec.reactive {
        let Some(policy) = &spec.roundtrip else {
            return Err("reactive round trips need `roundtrip`".into());
        };
        if policy.settlement_mint.as_deref() != Some(&WRAPPED_SOL_MINT.to_string()) {
            return Err(
                "reactive round trips settle in WSOL, whose atoms price fees exactly".into(),
            );
        }
        reactive.validate()?;
    }
    Ok(())
}

/// `venues` read once from `chain` for what never changes about each.
pub async fn pools(
    chain: &dyn ChainClient,
    venues: &[MarketRef],
) -> Result<Vec<amm::Pool>, String> {
    assert!(
        venues.len() <= POOLS_MAX,
        "validated: the pools are bounded"
    );
    let mut pools = Vec::with_capacity(venues.len());
    for instrument in venues {
        pools.push(
            amm::Pool::read(chain, instrument)
                .await
                .map_err(|e| e.to_string())?,
        );
    }
    Ok(pools)
}

/// The venue metadata a pool strategy's `start` is handed, as a session's:
/// each pool's id, address, program and mints.
pub fn metadata(pools: &[amm::Pool]) -> String {
    let listed: Vec<serde_json::Value> = pools
        .iter()
        .map(|pool| {
            serde_json::json!({
                "id": pool.instrument.to_string(),
                "address": pool.address.to_string(),
                "program": pool.program.id().to_string(),
                "base_mint": pool.base.mint.to_string(),
                "base_decimals": pool.base.asset.decimals,
                "quote_mint": pool.quote.mint.to_string(),
                "quote_decimals": pool.quote.asset.decimals,
            })
        })
        .collect();
    serde_json::json!({ "pools": listed }).to_string()
}

/// One pool as a step shows it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Top {
    /// Quote per base, before fees.
    pub mid: f64,
    /// A small swap's price each way, fees included.
    pub best_bid: Option<f64>,
    pub best_ask: Option<f64>,
}

/// SOL's price in dollars from `tops`: the first pool of SOL against USDC,
/// either way round. `None` if no pool is one.
pub fn sol_usd(pools: &[amm::Pool], tops: &[Top]) -> Option<f64> {
    assert_eq!(pools.len(), tops.len(), "a top a pool");
    pools.iter().zip(tops).find_map(|(pool, top)| {
        let (base, quote) = (pool.base.mint, pool.quote.mint);
        if (base, quote) == (WRAPPED_SOL_MINT, USDC_MINT) {
            Some(top.mid)
        } else if (base, quote) == (USDC_MINT, WRAPPED_SOL_MINT) && top.mid > 0.0 {
            Some(1.0 / top.mid)
        } else {
            None
        }
    })
}

/// The paper wallet at `tops`: `paper_base` of SOL, valued at `price_usd`,
/// and each pool's prices.
pub fn wallet(pools: &[amm::Pool], tops: &[Top], paper_base: f64, price_usd: f64) -> Wallet {
    assert_eq!(pools.len(), tops.len(), "a top a pool");
    Wallet {
        base: paper_base,
        quote: 0.0,
        price_usd,
        value_usd: paper_base * price_usd,
        venues: pools
            .iter()
            .zip(tops)
            .map(|(pool, top)| VenueReading {
                id: pool.instrument.to_string(),
                best_bid: top.best_bid,
                best_ask: top.best_ask,
                ..VenueReading::default()
            })
            .collect(),
    }
}

/// Value inventory through the declared bridge, rejecting unusable marks.
fn inventory_price(
    pools: &[amm::Pool],
    tops: &[Top],
    profile: &mtx_core::control::InventoryProfile,
    bridge_price_usd: f64,
) -> Result<f64, String> {
    assert_eq!(pools.len(), tops.len());
    let mint = Pubkey::new_from_array(profile.cycle.inventory_mint);
    let bridge = Pubkey::new_from_array(profile.bridge_mint);
    let price = pools
        .iter()
        .zip(tops)
        .find_map(|(pool, top)| {
            if (pool.base.mint, pool.quote.mint) == (mint, bridge) {
                Some(top.mid * bridge_price_usd)
            } else if (pool.base.mint, pool.quote.mint) == (bridge, mint) && top.mid > 0.0 {
                Some(bridge_price_usd / top.mid)
            } else {
                None
            }
        })
        .ok_or("inventory valuation pool missing")?;
    if !price.is_finite() || price <= 0.0 {
        return Err("inventory valuation invalid".into());
    }
    Ok(price)
}

/// The pool that moved the most since `before`, if it moved `trigger_bps`
/// or more, as the step's trigger. A price that fell was sold into.
pub fn trigger(
    pools: &[amm::Pool],
    before: &[Option<f64>],
    tops: &[Top],
    trigger_bps: f64,
    slot: u64,
) -> Option<Trigger> {
    assert!(pools.len() == tops.len() && before.len() == tops.len());
    let moved = |at: usize| -> Option<f64> {
        let was = before[at].filter(|was| *was > 0.0)?;
        Some((tops[at].mid / was).ln() * 10_000.0)
    };
    let (at, move_bps) = (0..pools.len())
        .filter_map(|at| Some((at, moved(at)?)))
        .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))?;
    // A move that isn't a number (a price of nothing) triggers nothing.
    let is_trigger = move_bps.abs() >= trigger_bps;
    is_trigger.then(|| Trigger {
        // The swap itself isn't known here, only what it did to the price.
        signature: String::new(),
        slot,
        market: pools[at].instrument.to_string(),
        side: if move_bps < 0.0 {
            Side::Sell
        } else {
            Side::Buy
        },
        base: 0.0,
        predicted: false,
    })
}

/// `pool` as a step shows it, from its observed `state`.
fn top(pool: &amm::Pool, state: &amm::State) -> Top {
    let (best_bid, best_ask) = state.top(pool);
    Top {
        mid: state.mid(pool),
        best_bid,
        best_ask,
    }
}

/// A pool strategy's pools, read each step.
pub struct PoolReads {
    pools: Arc<Vec<amm::Pool>>,
    /// The node the pools are read from.
    chain: Arc<dyn ChainClient>,
    spec: PoolsSpec,
    /// Each pool's price at the last step: observed, never predicted.
    mids: Vec<Option<f64>>,
    live: Option<(Pubkey, Arc<std::sync::Mutex<super::risk::Authority>>)>,
    /// The deshred feed a predicting desk reads, and where it is in it.
    deshreds: Option<DeshredCursor>,
    /// The floor its reads share with the component's and its seats' own
    /// ([`PoolReads::reading_fresh`]); `None` reads at `confirmed`.
    fresh: Option<mtx_kit::chain::FreshReads>,
}

struct DeshredCursor {
    watch: Arc<super::feed::Watch>,
    /// What decodes the feed and predicts from it.
    registry: Arc<super::pending::Registry>,
    /// `None` until the first step: nothing from before the desk started.
    next: Option<u64>,
}

impl PoolReads {
    pub fn new(pools: Arc<Vec<amm::Pool>>, chain: Arc<dyn ChainClient>, spec: PoolsSpec) -> Self {
        assert!(pools.len() <= POOLS_MAX, "validated: the pools are bounded");
        Self {
            live: None,
            deshreds: None,
            fresh: None,
            mids: vec![None; pools.len()],
            pools,
            chain,
            spec,
        }
    }

    /// Note that `chain` reads at `processed` behind `fresh`'s floor
    /// ([`mtx_kit::chain::RpcChainClient::with_fresh_reads`]), so the floor
    /// can be handed to everything else that quotes in the strategy's steps.
    pub fn reading_fresh(mut self, fresh: mtx_kit::chain::FreshReads) -> Self {
        self.fresh = Some(fresh);
        self
    }

    /// The floor its reads share, if it reads fresh.
    pub fn fresh(&self) -> Option<&mtx_kit::chain::FreshReads> {
        self.fresh.as_ref()
    }

    pub fn funded(
        mut self,
        wallet: Pubkey,
        risk: Arc<std::sync::Mutex<super::risk::Authority>>,
    ) -> Self {
        self.live = Some((wallet, risk));
        self
    }

    /// Predict triggers from the deshred feed `watch` holds
    /// ([`PoolsSpec::predict_from_deshred`]). The pools must be watched, or
    /// the plugin keeps none of their swaps.
    pub fn predicting(
        mut self,
        watch: Arc<super::feed::Watch>,
        registry: Arc<super::pending::Registry>,
    ) -> Self {
        assert!(
            self.spec.predict_from_deshred,
            "only a desk that opted in predicts"
        );
        assert!(
            self.pools
                .iter()
                .all(|pool| watch.has(&pool.address.to_bytes())),
            "a predicting desk's pools are watched"
        );
        self.deshreds = Some(DeshredCursor {
            watch,
            registry,
            next: None,
        });
        self
    }

    /// Every pool's state now, from the node.
    async fn states(&self) -> Result<Vec<amm::State>, String> {
        let mut states = Vec::with_capacity(self.pools.len());
        for pool in self.pools.iter() {
            states.push(
                amm::State::read(&*self.chain, pool)
                    .await
                    .map_err(|e| e.to_string())?,
            );
        }
        Ok(states)
    }

    /// The trigger the deshredded swaps since the last step predict, on
    /// `states` observed now: from transactions of `slot` on, which the
    /// read can't have replayed yet. `None` if the desk doesn't predict.
    fn predicted(&mut self, states: &[amm::State], tops: &[Top], slot: u64) -> Option<Trigger> {
        let cursor = self.deshreds.as_mut()?;
        let (read, next) = cursor.watch.deshreds.since(cursor.next);
        cursor.next = Some(next);
        if read.missed > 0 {
            tracing::warn!(
                counter.mtx_pool_desk_deshreds_missed = read.missed,
                missed = read.missed,
                "a predicting desk fell behind the deshred feed"
            );
        }
        let ahead: Vec<_> = read
            .transactions
            .into_iter()
            .filter(|transaction| transaction.slot >= slot)
            // A candidate is acted on once its verified copy follows
            // (`live::deshred`); a forged one never is.
            .filter(|transaction| transaction.is_verified())
            .collect();
        if ahead.is_empty() {
            return None;
        }
        let pending = cursor.registry.decode(&ahead);
        let mids: Vec<f64> = tops.iter().map(|top| top.mid).collect();
        let observed = super::pending::Observed::Pools(super::pending::PoolsView {
            pools: &self.pools,
            states,
            mids: &mids,
            trigger_bps: self.spec.trigger_bps,
        });
        let prediction = cursor.registry.predict(&observed, &pending)?;
        Some(prediction.into_trigger())
    }

    /// The step at `slot`: the paper wallet at the pools' prices now, and
    /// the trigger, if a pool moved enough since the last step.
    pub async fn step(&mut self, slot: u64) -> Result<(Wallet, Option<Trigger>), String> {
        let started = std::time::Instant::now();
        let states = self.states().await?;
        let tops: Vec<Top> = self
            .pools
            .iter()
            .zip(&states)
            .map(|(pool, state)| top(pool, state))
            .collect();
        let sol_price_usd = sol_usd(&self.pools, &tops)
            .filter(|price| price.is_finite() && *price > 0.0)
            .ok_or("no valid SOL/USDC reference price")?;
        let price_usd = match &self.spec.inventory {
            Some(profile) => inventory_price(&self.pools, &tops, profile, sol_price_usd)?,
            None => sol_price_usd,
        };
        let observed = trigger(&self.pools, &self.mids, &tops, self.spec.trigger_bps, slot);
        // Read every step, so a swap is never predicted twice; an observed
        // move wins over a predicted one.
        let predicted = self.predicted(&states, &tops, slot);
        let trigger = observed.or(predicted);
        self.mids = tops.iter().map(|top| Some(top.mid)).collect();
        let is_predicted = trigger.as_ref().is_some_and(|trigger| trigger.predicted);
        tracing::info!(
            histogram.mtx_pool_desk_read_us =
                u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
            counter.mtx_pool_desk_triggers = u64::from(trigger.is_some()),
            counter.mtx_pool_desk_predicted_triggers = u64::from(is_predicted),
            pools = self.pools.len(),
            read_slot = self
                .fresh
                .as_ref()
                .map_or(0, mtx_kit::chain::FreshReads::floor),
            "a pool strategy's pools were read"
        );
        let mut wallet = wallet(&self.pools, &tops, self.spec.paper_base, price_usd);
        if let (Some((owner, risk)), Some(profile)) = (&self.live, &self.spec.inventory) {
            let now = super::roundtrip::now_ms()?;
            let risk = risk.lock().expect("risk poisoned");
            let mint = Pubkey::new_from_array(profile.cycle.inventory_mint);
            let decimals = self
                .pools
                .iter()
                .flat_map(|pool| [&pool.base, &pool.quote])
                .find(|token| token.mint == mint)
                .ok_or("inventory token metadata missing")?
                .asset
                .decimals;
            wallet.base = risk.inventory_balance(*owner, mint, now)? as f64
                / 10_f64.powi(i32::from(decimals));
            wallet.quote = risk.inventory_balance(*owner, USDC_MINT, now)? as f64 / 1_000_000.0;
            let bridge =
                risk.inventory_balance(*owner, WRAPPED_SOL_MINT, now)? as f64 / 1_000_000_000.0;
            wallet.value_usd = wallet.base * price_usd + wallet.quote + bridge * sol_price_usd;
        } else if let Some((owner, risk)) = &self.live {
            let amounts = risk
                .lock()
                .expect("risk poisoned")
                .pool_inventory(*owner, super::roundtrip::now_ms()?)?;
            wallet.base = amounts[0] as f64 / 1_000_000_000.0;
            wallet.quote = amounts[1] as f64 / 1_000_000.0;
            wallet.value_usd = wallet.base * price_usd + wallet.quote;
        }
        Ok((wallet, trigger))
    }
}

/// A pool strategy's own account reads (its `rpc` import), held to the
/// floor its desk and seats read at: a `processed` read of accounts asks
/// the node for no older a bank than any read before it, and raises the
/// floor to the bank it answered from. So what the component quotes on is
/// never older than its step's trigger, and the seat that checks and
/// builds what it decided reads at least that bank.
///
/// Reads at another commitment, and every other method, pass as asked.
pub struct FreshComponentReads {
    pub inner: Box<dyn crate::host::Reads>,
    pub fresh: mtx_kit::chain::FreshReads,
}

/// The account reads a floor applies to.
const FRESH_METHODS: [&str; 2] = ["getMultipleAccounts", "getAccountInfo"];

#[async_trait::async_trait]
impl crate::host::Reads for FreshComponentReads {
    async fn rpc(
        &mut self,
        method: &str,
        mut params: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let config = params.get_mut(1).filter(|config| config.is_object());
        let processed = config
            .as_ref()
            .is_some_and(|config| config["commitment"] == "processed");
        if !(FRESH_METHODS.contains(&method) && processed) {
            return self.inner.rpc(method, params).await;
        }
        let mut attempt = 0_u32;
        loop {
            let floor = self.fresh.floor();
            if floor > 0 {
                params[1]["minContextSlot"] = serde_json::json!(floor);
            }
            match self.inner.rpc(method, params.clone()).await {
                Ok(answer) => {
                    let slot = answer["context"]["slot"]
                        .as_u64()
                        .ok_or("an account read answered without its bank's slot")?;
                    if slot < floor {
                        return Err(format!(
                            "an account read answered from slot {slot}, below its floor {floor}"
                        ));
                    }
                    self.fresh.observed(slot);
                    return Ok(answer);
                }
                Err(error) if is_retried(&error, attempt) => {
                    attempt += 1;
                    tokio::time::sleep(mtx_kit::chain::FRESH_READ_RETRY_WAIT).await;
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// The accounts as `inner` reads them, at the floor or past it, as
    /// [`Self::rpc`] reads them: retried while the node is below the floor,
    /// and the floor raised to the bank they were read from.
    async fn accounts(
        &mut self,
        keys: &[solana_pubkey::Pubkey],
        read_at: &[u64],
        min_context_slot: u64,
    ) -> Result<mtx_kit::AccountReads, String> {
        let mut attempt = 0_u32;
        loop {
            let floor = self.fresh.floor().max(min_context_slot);
            match self.inner.accounts(keys, read_at, floor).await {
                Ok(reads) => {
                    if reads.slot < floor {
                        return Err(format!(
                            "an account read answered from slot {}, below its floor {floor}",
                            reads.slot
                        ));
                    }
                    self.fresh.observed(reads.slot);
                    return Ok(reads);
                }
                Err(error) if is_retried(&error, attempt) => {
                    attempt += 1;
                    tokio::time::sleep(mtx_kit::chain::FRESH_READ_RETRY_WAIT).await;
                }
                Err(error) => return Err(error),
            }
        }
    }
}

/// Whether a read refused as `error` on its `attempt`th retry is tried
/// again: only while the node hasn't reached the floor, a few times.
fn is_retried(error: &str, attempt: u32) -> bool {
    error.contains(super::chain_reads::BELOW_MIN_CONTEXT_SLOT)
        && attempt < mtx_kit::chain::FRESH_READ_RETRIES_MAX
}

#[cfg(test)]
mod tests {

    /// A node answering account reads from `slots` in turn; 0 refuses one
    /// as below its `minContextSlot`. What each read asked is kept.
    struct Banks {
        slots: Vec<u64>,
        asked: Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    }

    #[async_trait::async_trait]
    impl crate::host::Reads for Banks {
        async fn rpc(
            &mut self,
            _method: &str,
            params: serde_json::Value,
        ) -> Result<serde_json::Value, String> {
            self.asked.lock().unwrap().push(params.clone());
            match self.slots.remove(0) {
                0 => Err("Minimum context slot has not been reached".into()),
                slot => Ok(serde_json::json!({"context":{"slot":slot},"value":[null]})),
            }
        }
    }

    fn fresh_reads(
        slots: Vec<u64>,
    ) -> (
        FreshComponentReads,
        Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    ) {
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let reads = FreshComponentReads {
            inner: Box::new(Banks {
                slots,
                asked: asked.clone(),
            }),
            fresh: mtx_kit::chain::FreshReads::new(),
        };
        (reads, asked)
    }

    fn processed() -> serde_json::Value {
        serde_json::json!([["11111111111111111111111111111111"], {"commitment":"processed"}])
    }

    #[tokio::test]
    async fn a_components_reads_never_see_an_older_bank_than_its_desks() {
        use crate::host::Reads as _;
        let (mut reads, asked) = fresh_reads(vec![41, 42]);
        // The desk read the step's pools at 40.
        reads.fresh.observed(40);
        reads.rpc("getMultipleAccounts", processed()).await.unwrap();
        assert_eq!(
            reads.fresh.floor(),
            41,
            "its read raises the floor the seats check at"
        );
        reads.rpc("getAccountInfo", processed()).await.unwrap();
        let asked = asked.lock().unwrap();
        assert_eq!(asked[0][1]["minContextSlot"], 40);
        assert_eq!(asked[1][1]["minContextSlot"], 41);
    }

    #[tokio::test]
    async fn a_read_the_node_cant_answer_at_the_floor_is_retried_then_refused() {
        use crate::host::Reads as _;
        let (mut reads, asked) = fresh_reads(vec![0, 0, 50]);
        reads.fresh.observed(50);
        reads.rpc("getMultipleAccounts", processed()).await.unwrap();
        assert_eq!(asked.lock().unwrap().len(), 3);

        let never = vec![0; 1 + mtx_kit::chain::FRESH_READ_RETRIES_MAX as usize];
        let (mut reads, asked) = fresh_reads(never);
        reads.fresh.observed(50);
        assert!(reads.rpc("getMultipleAccounts", processed()).await.is_err());
        assert_eq!(
            asked.lock().unwrap().len(),
            1 + mtx_kit::chain::FRESH_READ_RETRIES_MAX as usize,
            "its retries are bounded"
        );
    }

    #[tokio::test]
    async fn an_answer_from_an_older_bank_is_refused_and_other_reads_pass() {
        use crate::host::Reads as _;
        let (mut reads, asked) = fresh_reads(vec![49, 30]);
        reads.fresh.observed(50);
        assert!(reads.rpc("getMultipleAccounts", processed()).await.is_err());
        assert_eq!(reads.fresh.floor(), 50);
        // A `confirmed` read is the component's choice: no floor is put on it.
        let confirmed =
            serde_json::json!([["11111111111111111111111111111111"], {"commitment":"confirmed"}]);
        reads.rpc("getMultipleAccounts", confirmed).await.unwrap();
        assert!(asked.lock().unwrap()[1][1].get("minContextSlot").is_none());
        assert_eq!(reads.fresh.floor(), 50, "only floored reads move it");
    }

    /// `accounts`, through the default JSON read of a source that has no
    /// other: the same floor as `rpc`, retried the same way.
    #[tokio::test]
    async fn a_components_account_reads_take_the_floor_as_its_rpc_reads_do() {
        use crate::host::Reads as _;
        let key = [solana_pubkey::Pubkey::new_from_array([1; 32])];
        let (mut reads, asked) = fresh_reads(vec![0, 41, 39]);
        reads.fresh.observed(40);
        let answer = reads.accounts(&key, &[0], 0).await.unwrap();
        assert_eq!(answer.slot, 41);
        assert_eq!(answer.accounts, [mtx_kit::AccountRead::Absent]);
        assert_eq!(reads.fresh.floor(), 41, "raised to the bank read");
        {
            let asked = asked.lock().unwrap();
            assert_eq!(asked.len(), 2, "retried once below the floor");
            assert_eq!(asked[0][1]["minContextSlot"], 40);
            assert_eq!(asked[0][1]["commitment"], "processed");
        }
        // An answer from below the floor is refused, and moves nothing.
        assert!(reads.accounts(&key, &[41], 0).await.is_err());
        assert_eq!(reads.fresh.floor(), 41);
        assert_eq!(asked.lock().unwrap()[2][1]["minContextSlot"], 41);
    }
    use mtx_core::{Asset, mandate::MarketKind};

    use super::*;

    fn pool(address: Pubkey, base: Pubkey, quote: Pubkey) -> amm::Pool {
        let token = |mint: Pubkey| amm::Token {
            mint,
            token_program: Pubkey::default(),
            vault: Pubkey::default(),
            asset: Asset::new(mint.to_string(), "T", 9).expect("an asset"),
        };
        amm::Pool {
            instrument: MarketRef {
                venue: "orca".into(),
                kind: MarketKind::Amm,
                symbol: address.to_string(),
            },
            address,
            program: amm::Program::Whirlpool,
            base: token(base),
            quote: token(quote),
        }
    }

    fn top(mid: f64) -> Top {
        Top {
            mid,
            best_bid: Some(mid * 1.0004),
            best_ask: Some(mid * 0.9996),
        }
    }

    #[test]
    fn inventory_marks_both_pool_orientations_and_refuses_invalid_prices() {
        use mtx_core::{control::InventoryProfile, inventory_cycle::Policy};
        let mint = Pubkey::new_from_array([2; 32]);
        let profile = InventoryProfile {
            context_path: None,
            opening: None,
            cycle: Policy {
                wallet: [1; 32],
                inventory_mint: mint.to_bytes(),
                settlement_mint: USDC_MINT.to_bytes(),
                buy_input_units_max: 100,
                buy_reserved_units_max: 100,
                buy_attempts_max: 1,
                quote_age_ms_max: 1000,
            },
            bridge_mint: WRAPPED_SOL_MINT.to_bytes(),
            lookup_tables: vec![],
        };
        let direct = pool(Pubkey::new_unique(), mint, WRAPPED_SOL_MINT);
        let inverse = pool(Pubkey::new_unique(), WRAPPED_SOL_MINT, mint);
        let top = |mid| Top {
            mid,
            best_bid: None,
            best_ask: None,
        };
        assert_eq!(
            inventory_price(
                std::slice::from_ref(&direct),
                &[top(0.002)],
                &profile,
                100.0
            )
            .unwrap(),
            0.2
        );
        assert_eq!(
            inventory_price(
                std::slice::from_ref(&inverse),
                &[top(500.0)],
                &profile,
                100.0
            )
            .unwrap(),
            0.2
        );
        for price in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(
                inventory_price(
                    std::slice::from_ref(&direct),
                    &[top(price)],
                    &profile,
                    100.0
                )
                .is_err()
            );
            assert!(
                inventory_price(
                    std::slice::from_ref(&inverse),
                    &[top(price)],
                    &profile,
                    100.0
                )
                .is_err()
            );
        }
    }

    fn spec(venues: usize) -> PoolsSpec {
        PoolsSpec {
            roundtrip: None,
            inventory: None,
            venues: (0..venues)
                .map(|_| MarketRef {
                    venue: "orca".into(),
                    kind: MarketKind::Amm,
                    symbol: Pubkey::new_unique().to_string(),
                })
                .collect(),
            paper_base: 10.0,
            trigger_bps: 10.0,
            predict_from_deshred: false,
            bundle: None,
            reactive: None,
        }
    }

    #[test]
    fn a_bundle_tips_round_trips_only_within_its_bounds() {
        let bundle = mtx_core::roundtrip::BundleDelivery {
            jito: Some(mtx_core::tip::TipPolicy::share_of_profit(
                5_000, 1_000, 100_000,
            )),
            harmonic: None,
            otherwise: mtx_core::roundtrip::NonBundleLeader::Skip,
            blockhash: None,
            inclusion: None,
        };
        let without_roundtrip = PoolsSpec {
            bundle: Some(bundle),
            ..spec(2)
        };
        assert!(validate(&without_roundtrip).is_err());
        let parsed: PoolsSpec = serde_json::from_value(serde_json::json!({
            "venues": [], "paper_base": 1.0,
            "bundle": {"jito": {"strategy": {"kind": "share_of_profit", "bps": 0},
                       "lamports_min": 1000, "lamports_max": 2000, "profit_bps_max": 9000}}
        }))
        .unwrap();
        assert!(parsed.bundle.unwrap().validate().is_err());
    }

    #[test]
    fn a_spec_is_bounded() {
        assert_eq!(validate(&spec(2)), Ok(()));
        assert!(validate(&spec(1)).is_err());
        assert!(validate(&spec(POOLS_MAX + 1)).is_err());
        let mut twice = spec(2);
        twice.venues[1] = twice.venues[0].clone();
        assert!(validate(&twice).is_err());
        for (paper_base, trigger_bps) in [(0.0, 10.0), (f64::NAN, 10.0), (1.0, 0.0), (1.0, -1.0)] {
            let bad = PoolsSpec {
                roundtrip: None,
                inventory: None,
                paper_base,
                trigger_bps,
                ..spec(2)
            };
            assert!(validate(&bad).is_err(), "{paper_base} {trigger_bps}");
        }
    }

    #[test]
    fn sol_is_valued_on_a_usdc_pool_either_way_round() {
        let jto = Pubkey::new_unique();
        let pools = [
            pool(Pubkey::new_unique(), jto, WRAPPED_SOL_MINT),
            pool(Pubkey::new_unique(), WRAPPED_SOL_MINT, USDC_MINT),
        ];
        let tops = [top(0.003), top(72.0)];
        assert_eq!(sol_usd(&pools, &tops), Some(72.0));
        let flipped = [pool(Pubkey::new_unique(), USDC_MINT, WRAPPED_SOL_MINT)];
        assert_eq!(sol_usd(&flipped, &[top(1.0 / 72.0)]), Some(72.0));
        assert_eq!(sol_usd(&pools[..1], &tops[..1]), None);
        let wallet = wallet(&pools, &tops, 10.0, 72.0);
        assert_eq!(
            (wallet.base, wallet.quote, wallet.value_usd),
            (10.0, 0.0, 720.0)
        );
        assert_eq!(wallet.venues.len(), 2);
        assert_eq!(wallet.venues[1].id, pools[1].instrument.to_string());
        assert_eq!(wallet.venues[1].best_bid, tops[1].best_bid);
    }

    #[test]
    fn the_pool_that_moved_the_most_is_the_trigger_past_the_threshold() {
        let pools = [
            pool(Pubkey::new_unique(), WRAPPED_SOL_MINT, USDC_MINT),
            pool(Pubkey::new_unique(), WRAPPED_SOL_MINT, USDC_MINT),
        ];
        let before = [Some(72.0), Some(72.0)];
        // Nothing read before: no move to speak of.
        assert_eq!(
            trigger(&pools, &[None, None], &[top(72.0), top(73.0)], 10.0, 5),
            None
        );
        // 5 bp: under the threshold.
        assert_eq!(
            trigger(&pools, &before, &[top(72.0), top(72.036)], 10.0, 5),
            None
        );
        // The second fell 30 bp, the first rose 12: the second, sold into.
        let found = trigger(&pools, &before, &[top(72.0864), top(71.784)], 10.0, 5).unwrap();
        assert_eq!(found.market, pools[1].instrument.to_string());
        // An observed move: no signature, never marked predicted.
        assert!(found.signature.is_empty() && !found.predicted);
        assert_eq!((found.side, found.slot), (Side::Sell, 5));
        // A rise was bought into.
        let found = trigger(&pools, &before, &[top(72.3), top(72.0)], 10.0, 6).unwrap();
        assert_eq!(
            (found.market, found.side),
            (pools[0].instrument.to_string(), Side::Buy)
        );
    }

    #[test]
    fn the_metadata_names_each_pool_as_a_session_s_does() {
        let pools = [pool(Pubkey::new_unique(), WRAPPED_SOL_MINT, USDC_MINT)];
        let metadata: serde_json::Value = serde_json::from_str(&metadata(&pools)).unwrap();
        let listed = &metadata["pools"][0];
        assert_eq!(listed["id"], pools[0].instrument.to_string());
        assert_eq!(listed["address"], pools[0].address.to_string());
        assert_eq!(listed["program"], amm::Program::Whirlpool.id().to_string());
        assert_eq!(listed["base_mint"], WRAPPED_SOL_MINT.to_string());
        assert_eq!(listed["quote_mint"], USDC_MINT.to_string());
    }

    /// A desk on the kit's Orca SOL/USDC fixture, read from a fake node,
    /// predicting from `watch` if `predicts`.
    async fn desk(
        predicts: bool,
        watch: &Arc<super::super::feed::Watch>,
    ) -> (PoolReads, amm::State) {
        use crate::venue::amm::tests::{ORCA, chain_of};
        let (chain, instrument) = chain_of(ORCA.0, ORCA.1);
        let pool = amm::Pool::read(&*chain, &instrument).await.expect("pool");
        let state = amm::State::read(&*chain, &pool).await.expect("state");
        watch
            .add(pool.address.to_bytes(), crate::live::feed::Holder::Strategy)
            .expect("watched");
        let spec = PoolsSpec {
            venues: vec![instrument],
            trigger_bps: 1.0,
            predict_from_deshred: predicts,
            bundle: None,
            ..spec(2)
        };
        let reads = PoolReads::new(Arc::new(vec![pool]), chain, spec);
        let reads = if predicts {
            reads.predicting(watch.clone(), Arc::default())
        } else {
            reads
        };
        (reads, state)
    }

    #[tokio::test]
    async fn a_deshredded_swap_is_a_predicted_trigger_and_moves_nothing_observed() {
        use super::super::pending::amm::tests::{compiled, swap_v2};
        let watch = Arc::new(super::super::feed::Watch::new([]));
        let (mut predicting, state) = desk(true, &watch).await;
        let (mut observing, _) = desk(false, &watch).await;
        let pool = predicting.pools[0].clone();
        assert_eq!(predicting.step(100).await.unwrap().1, None);
        assert_eq!(observing.step(100).await.unwrap().1, None);
        let swap = |direction, mark, slot| {
            let instruction = swap_v2(
                &pool,
                &state,
                direction,
                amm::Mode::ExactIn,
                200_000_000_000,
                0,
            );
            compiled(&[instruction], slot, mark)
        };
        // A buy from a slot the read has replayed, then a sell from one it
        // hasn't: only the sell is ahead of the read.
        watch.deshreds.push(swap(amm::Direction::QuoteIn, 1, 100));
        watch.deshreds.push(swap(amm::Direction::BaseIn, 3, 101));
        let (predicted_wallet, trigger) = predicting.step(101).await.unwrap();
        let trigger = trigger.expect("the sell is predicted");
        assert!(trigger.predicted);
        assert_eq!(
            trigger.signature,
            solana_transaction::Signature::from([3; 64]).to_string()
        );
        assert_eq!(
            (trigger.slot, trigger.side, trigger.base),
            (101, Side::Sell, 200.0)
        );
        assert_eq!(trigger.market, pool.instrument.to_string());
        // What the strategy holds and the prices it is marked at are
        // observed: the same as a desk that doesn't predict sees.
        let (observed_wallet, observed) = observing.step(101).await.unwrap();
        assert_eq!(observed, None, "opted out: no prediction");
        assert_eq!(predicted_wallet, observed_wallet);
        assert_eq!(predicting.mids, observing.mids);
        // Each swap is predicted once.
        assert_eq!(predicting.step(102).await.unwrap().1, None);
    }

    #[tokio::test]
    #[should_panic(expected = "only a desk that opted in predicts")]
    async fn a_desk_that_did_not_opt_in_cannot_predict() {
        let watch = Arc::new(super::super::feed::Watch::new([]));
        let (reads, _) = desk(false, &watch).await;
        let _ = reads.predicting(watch, Arc::default());
    }
}
