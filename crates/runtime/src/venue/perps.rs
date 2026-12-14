//! Phoenix Eternal's perpetuals as [`Market`]s: one perp of the snapshot's
//! exchange (`specs/positions/perp.md`), read through Phoenix's Hawkeye
//! views, and seats trading it as the kit's [`Trader`] does. Phoenix offers
//! them ([`super::phoenix`]).

use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
};

use async_trait::async_trait;
use mtx_core::{
    AccountMeter, Holding,
    mandate::{MarketKind, MarketRef},
};
use mtx_kit::{
    Action, BotEnv, Decimal, Phoenix, Planned, Sent, Side, Trader,
    chain::{ExecutionPlan, RpcChainClient},
    core::{Rounding, Side as CoreSide},
    phoenix_rise::types::exchange::ExchangeResponse,
    protocols::phoenix::eternal::{PhoenixEternalMeter, PhoenixOrder},
};
use solana_keypair::Keypair;
use solana_pubkey::Pubkey;

use super::{Market, Seat, SeatResult};
use crate::{
    Error, Result,
    reads::{INTERNAL_RPC_TIMEOUT, patiently},
};

/// The venue every perp session trades on.
pub const VENUE: &str = "phoenix";

/// One perpetual of a Phoenix Eternal exchange.
pub struct PerpMarket {
    instrument: MarketRef,
    phoenix: Phoenix,
    exchange_path: std::path::PathBuf,
    rpc_url: String,
    market: Pubkey,
    /// The fee payer of its Hawkeye reads: an account that exists.
    reader: Pubkey,
}

impl PerpMarket {
    /// `symbol`'s perpetual on the exchange the snapshot holds (its
    /// metadata, and the file it was read from), read through `rpc_url`
    /// with `reader`, an account that exists, as Hawkeye's fee payer.
    pub fn new(
        exchange: ExchangeResponse,
        exchange_path: std::path::PathBuf,
        symbol: &str,
        rpc_url: &str,
        reader: Pubkey,
    ) -> Result<Self> {
        let address = mtx_kit::venue::key(
            &exchange
                .markets
                .iter()
                .find(|m| m.symbol == symbol)
                .ok_or_else(|| Error::UnknownMarket(symbol.into()))?
                .market_pubkey,
        )
        .map_err(Error::InvalidExchangeKey)?;
        Ok(Self {
            instrument: MarketRef {
                venue: VENUE.into(),
                kind: MarketKind::OrderBook(mtx_core::InstrumentKind::Perpetual),
                symbol: symbol.into(),
            },
            phoenix: Phoenix::new(exchange, rpc_url),
            exchange_path,
            rpc_url: rpc_url.to_string(),
            market: address,
            reader,
        })
    }

    /// The kit's trader for `signer` on this market, through `rpc_url`, as
    /// a bot's run loop would make it.
    pub fn trader(&self, signer: Keypair, rpc_url: &str) -> Result<Trader> {
        Ok(Trader::with_keypair(
            &BotEnv {
                rpc_url: rpc_url.to_string(),
                keypair_path: std::path::PathBuf::new(),
                exchange_path: self.exchange_path.clone(),
                symbol: self.instrument.symbol.clone(),
                end_slot: u64::MAX,
                max_position: f64::MAX,
                max_drawdown_usd: f64::MAX,
                mandate_path: None,
            },
            signer,
        )?)
    }
}

#[async_trait]
impl Market for PerpMarket {
    fn market_ref(&self) -> &MarketRef {
        &self.instrument
    }

    fn address(&self) -> Pubkey {
        self.market
    }

    async fn top(&self) -> Result<(Option<f64>, Option<f64>)> {
        let symbol = &self.instrument.symbol;
        let market = self.phoenix.market(symbol)?;
        let hawkeye = self.phoenix.hawkeye(self.reader);
        let bbo = patiently("the book", || hawkeye.view_bbo(symbol))
            .await?
            .value;
        let usd = |ticks| self.phoenix.ticks_to_usd(market, ticks);
        Ok((bbo.best_bid_ticks().map(usd), bbo.best_ask_ticks().map(usd)))
    }

    /// The account's position, as Phoenix's meter reads it.
    async fn holdings(&self, owner: &Pubkey) -> Result<Vec<Holding>> {
        let meter = PhoenixEternalMeter::new(
            self.phoenix.exchange().clone(),
            &self.rpc_url,
            Arc::new(RpcChainClient::with_timeout(
                &self.rpc_url,
                INTERNAL_RPC_TIMEOUT,
            )),
            *owner,
            &self.instrument.symbol,
        )
        .map_err(mtx_kit::Error::from)?;
        let id = self.instrument.id();
        let measured = patiently("the meter", || meter.measure(std::slice::from_ref(&id))).await?;
        Ok(measured
            .holdings
            .into_iter()
            .filter(|(held, _)| *held == id)
            .map(|(_, holding)| holding)
            .collect())
    }

    async fn seat(&self, signer: Keypair, rpc_url: &str) -> Result<Box<dyn Seat>> {
        Ok(Box::new(PerpSeat::new(
            self.instrument.to_string(),
            Arc::new(
                self.trader(signer, rpc_url)?
                    .with_timeout(INTERNAL_RPC_TIMEOUT),
            ),
        )))
    }
}

impl PerpMarket {
    /// A seat for `signer` whose every transaction is unique among its own
    /// ([`UniquePerpSeat`]).
    pub fn unique_seat(&self, signer: Keypair, rpc_url: &str) -> Result<Box<dyn Seat>> {
        let trader = self
            .trader(signer.insecure_clone(), rpc_url)?
            .with_timeout(INTERNAL_RPC_TIMEOUT);
        Ok(Box::new(UniquePerpSeat {
            seat: PerpSeat::new(self.instrument.to_string(), Arc::new(trader)),
            signer,
            sends: AtomicU32::new(0),
            last: std::sync::Mutex::default(),
        }))
    }
}

/// An account on a Phoenix perpetual: the kit's [`Trader`], its orders
/// placed as a bot's run loop places them.
pub struct PerpSeat {
    market: String,
    trader: Arc<Trader>,
    exit_trader: Option<Arc<Trader>>,
    /// The signature of its last market order that landed.
    last: std::sync::Mutex<Option<String>>,
    /// Its trader sends through a chain the host put in place of the
    /// node's RPC (the transaction layer's pool, the live runtime's TPU or
    /// shadow chain): every send, cancels included, must go through its
    /// chain client, never its own RPC client.
    pooled: bool,
    /// Where post-only orders are checked against the book, if not through
    /// the trader's own simulated read ([`PerpSeat::reading_top`]).
    top: Option<Arc<dyn crate::desk::PerpReads>>,
}

impl PerpSeat {
    pub fn new(market: String, trader: Arc<Trader>) -> Self {
        Self {
            market,
            trader,
            exit_trader: None,
            last: std::sync::Mutex::default(),
            pooled: false,
            top: None,
        }
    }

    #[cfg(any(feature = "live", test))]
    pub(crate) fn host_exits(mut self, trader: Option<Arc<Trader>>) -> Self {
        self.exit_trader = trader;
        self
    }

    fn exits(&self) -> &Trader {
        self.exit_trader.as_deref().unwrap_or(&self.trader)
    }

    /// This seat, its sends through the transaction layer's pool if
    /// `pooled`.
    pub fn pooled(self, pooled: bool) -> Self {
        Self { pooled, ..self }
    }

    /// Check post-only orders against the book `reads` holds, not one the
    /// trader simulates: the live runtime's account cache.
    pub fn reading_top(self, reads: Arc<dyn crate::desk::PerpReads>) -> Self {
        Self {
            top: Some(reads),
            ..self
        }
    }

    /// Cancel every resting order through the trader's chain client, not
    /// its blocking RPC client, which would wait for a block the pool has
    /// yet to build.
    async fn cancel_all_planned(&self) -> Sent {
        let trader = &self.trader;
        let instructions = match trader.phoenix.tx().build_cancel_all_orders(
            trader.authority(),
            trader.account,
            &trader.env.symbol,
        ) {
            Ok(instructions) => instructions,
            Err(e) => {
                return Sent {
                    state: mtx_kit::SendState::failed(e.to_string()),
                    sent: false,
                };
            }
        };
        let plan = mtx_kit::chain::ExecutionPlan {
            payer: trader.authority(),
            steps: vec![mtx_kit::chain::TransactionPlan::from_group(
                &mtx_kit::chain::InstructionGroup::new("cancel all", instructions),
                mtx_kit::protocols::phoenix::eternal::COMPUTE_UNIT_LIMIT,
            )],
        };
        let result = if self.pooled {
            trader.inner.execute(&plan, &trader.keypair).await
        } else {
            trader.inner.execute_confirmed(&plan, &trader.keypair).await
        };
        match result {
            Ok(signature) => Sent {
                state: if self.pooled {
                    mtx_kit::SendState::Submitted(signature.to_string())
                } else {
                    mtx_kit::SendState::Landed(signature.to_string())
                },
                sent: true,
            },
            Err(e) => Sent {
                state: mtx_kit::SendState::failed(e.to_string()),
                sent: true,
            },
        }
    }
}

#[async_trait]
impl Seat for PerpSeat {
    fn market(&self) -> &str {
        &self.market
    }

    fn executes(&self, action: &Action) -> bool {
        Trader::executes(action)
    }

    async fn send(&self, planned: &Planned) -> Sent {
        if matches!(planned.action, Action::Book(mtx_kit::BookAction::CancelAll)) {
            return self.cancel_all_planned().await;
        }
        let known_top = match (&self.top, &planned.action) {
            (Some(reads), Action::Book(mtx_kit::BookAction::PostOnly { .. })) => {
                match reads.top().await {
                    Ok(top) => Some(top),
                    Err(error) => {
                        return Sent {
                            state: mtx_kit::SendState::NotSent(format!(
                                "post-only: couldn't read the book to check it: {error}"
                            )),
                            sent: false,
                        };
                    }
                }
            }
            _ => None,
        };
        let mut sent = self.trader.send_planned_at(planned, known_top).await;
        if self.pooled {
            // The trader returns the signature before the pool builds a block.
            // The desk must reconcile it before reporting execution or fees.
            if let mtx_kit::SendState::Landed(signature) = sent.state {
                assert!(
                    sent.sent,
                    "a pooled signature requires a submitted transaction"
                );
                sent.state = mtx_kit::SendState::Submitted(signature);
            }
        }
        sent
    }

    async fn take(&self, side: Side, size: f64, limit: f64) -> SeatResult {
        let signature = self
            .trader
            .place_market(side, size, limit)
            .await
            .map_err(|e| e.to_string())?;
        *lock(&self.last) = Some(signature.to_string());
        Ok(())
    }

    /// The signature of the last market order [`Seat::take`] landed.
    fn last_signature(&self) -> Option<String> {
        lock(&self.last).clone()
    }

    async fn rest(&self, side: Side, price: f64, size: f64) -> SeatResult {
        self.trader
            .place_limit(side, price, size)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    async fn cancel_all(&self) -> SeatResult {
        let plan = self
            .exits()
            .inner
            .plan_cancel_all()
            .map_err(|e| e.to_string())?;
        let signature = self
            .exits()
            .inner
            .execute_confirmed(&plan, &self.exits().keypair)
            .await
            .map_err(|e| e.to_string())?;
        *lock(&self.last) = Some(signature.to_string());
        Ok(())
    }

    async fn verify_flat(&self) -> SeatResult {
        let signature = lock(&self.last)
            .clone()
            .ok_or("no host exit receipt for recovery")?
            .parse()
            .map_err(|_| "invalid recovery signature")?;
        self.exits()
            .inner
            .recovery_after(signature)
            .await?
            .require_flat()
    }

    async fn reduce_position(&self, side: Side, size: f64, limit: f64) -> SeatResult {
        let signature = self
            .exits()
            .reduce_position(side, size, limit)
            .await
            .map_err(|e| e.to_string())?;
        *lock(&self.last) = Some(signature.to_string());
        Ok(())
    }

    /// The book's best bid and ask at the market's exact tick prices.
    async fn top(&self) -> SeatResult<(Option<f64>, Option<f64>)> {
        let trader = &self.trader;
        let bbo = patiently("the seat's book", || trader.inner.bbo())
            .await
            .map_err(|e| e.to_string())?;
        let market = trader.inner.market();
        let usd = |ticks: Option<u64>| {
            ticks.map(|t| {
                market
                    .ticks_to_price(t)
                    .to_string()
                    .parse::<f64>()
                    .unwrap_or(0.0)
            })
        };
        Ok((usd(bbo.best_bid_ticks()), usd(bbo.best_ask_ticks())))
    }

    /// The best resting limit orders of at least `min_size` at their price,
    /// read from the orderbook account. The splines the snapshot's makers
    /// quote through aren't in it, and are never odd lots.
    async fn top_sized(&self, min_size: f64) -> SeatResult<(Option<f64>, Option<f64>)> {
        let inner = &self.trader.inner;
        let market = inner.market();
        let key = inner
            .exchange()
            .metadata()
            .get_market(market.symbol())
            .and_then(|m| m.market_pubkey.parse::<Pubkey>().ok())
            .ok_or_else(|| format!("no orderbook account for {}", market.symbol()))?;
        let account = patiently("the orderbook account", || inner.chain().get_account(&key))
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "the orderbook account is missing".to_string())?;
        let book = phoenix_rise::accounts::owned::Orderbook::try_from_account_bytes(&account.data)
            .map_err(|e| e.to_string())?;
        let sized = |entries: &[phoenix_rise::accounts::owned::OrderbookEntry],
                     best: fn(u64, u64) -> u64| {
            let mut levels: std::collections::BTreeMap<u64, u64> = Default::default();
            for entry in entries {
                *levels
                    .entry(entry.order_id.price_in_ticks.as_inner())
                    .or_default() += entry.order.num_base_lots_remaining;
            }
            levels
                .into_iter()
                .filter(|(_, lots)| {
                    market
                        .base_lots_to_quantity(*lots as i64)
                        .to_string()
                        .parse::<f64>()
                        .is_ok_and(|size| size >= min_size)
                })
                .map(|(ticks, _)| ticks)
                .reduce(best)
                .map(|ticks| {
                    market
                        .ticks_to_price(ticks)
                        .to_string()
                        .parse::<f64>()
                        .unwrap_or(0.0)
                })
        };
        Ok((sized(&book.bids, u64::max), sized(&book.asks, u64::min)))
    }

    /// Phoenix's index price.
    async fn index(&self) -> SeatResult<Option<f64>> {
        let trader = &self.trader;
        patiently("the seat's index", || trader.top())
            .await
            .map(|top| Some(top.index))
            .map_err(|e| e.to_string())
    }

    async fn position(&self) -> SeatResult<f64> {
        let trader = &self.trader;
        patiently("the seat's position", || trader.position())
            .await
            .map(|p| p.size)
            .map_err(|e| e.to_string())
    }

    fn tick(&self) -> f64 {
        self.trader
            .inner
            .market()
            .instrument
            .tick_size
            .to_string()
            .parse()
            .unwrap_or(f64::NAN)
    }

    fn lot(&self) -> f64 {
        self.trader
            .inner
            .market()
            .instrument
            .lot_size
            .to_string()
            .parse()
            .unwrap_or(0.0)
    }
}

/// A [`PerpSeat`] whose transactions are each unique among its own: a
/// library actor's (the grader's `actors::library`), which may send the
/// same order twice in a slot. Two such would otherwise be the same
/// transaction, signed alike, and the second would never land. Its `n`th
/// send asks for `n % 1024 + 1` fewer compute units than Phoenix's plan.
pub struct UniquePerpSeat {
    seat: PerpSeat,
    signer: Keypair,
    sends: AtomicU32,
    last: std::sync::Mutex<Option<String>>,
}

impl UniquePerpSeat {
    async fn execute<E: std::fmt::Display>(
        &self,
        plan: std::result::Result<ExecutionPlan, E>,
    ) -> SeatResult {
        let mut plan = plan.map_err(|e| e.to_string())?;
        let n = self.sends.fetch_add(1, Ordering::Relaxed);
        for step in &mut plan.steps {
            step.compute_unit_limit = step.compute_unit_limit.saturating_sub(1 + n % 1024);
        }
        let signature = self
            .seat
            .trader
            .inner
            .execute(&plan, &self.signer)
            .await
            .map_err(|e| e.to_string())?;
        *lock(&self.last) = Some(signature.to_string());
        Ok(())
    }

    /// `size` base units on the lot grid, and `price` on the tick grid the
    /// way Phoenix's tickets round it: bids down, asks up.
    fn order_terms(
        &self,
        side: Side,
        size: f64,
        price: f64,
    ) -> Result<(CoreSide, Decimal, Decimal)> {
        let trader = &self.seat.trader;
        let instrument = &trader.inner.market().instrument;
        let invalid = |what: String| Error::Transaction {
            label: "an actor's order".into(),
            reason: what,
        };
        let quantity = instrument.lots_to_quantity(trader.lots(size)?);
        let (core, rounding) = match side {
            Side::Bid => (CoreSide::Buy, Rounding::Down),
            Side::Ask => (CoreSide::Sell, Rounding::Up),
        };
        let price: Decimal = price
            .to_string()
            .parse()
            .map_err(|_| invalid(format!("price {price} isn't a number")))?;
        let price = instrument
            .checked_round_price(price, rounding)
            .ok_or_else(|| invalid(format!("price {price} is past the tick grid")))?;
        Ok((core, quantity, price))
    }
}

#[async_trait]
impl Seat for UniquePerpSeat {
    fn market(&self) -> &str {
        self.seat.market()
    }

    fn executes(&self, action: &Action) -> bool {
        self.seat.executes(action)
    }

    async fn send(&self, planned: &Planned) -> Sent {
        self.seat.send(planned).await
    }

    async fn take(&self, side: Side, size: f64, limit: f64) -> SeatResult {
        let (side, quantity, worst) = self
            .order_terms(side, size, limit)
            .map_err(|e| e.to_string())?;
        let order = PhoenixOrder::Market {
            side,
            quantity,
            worst_price: Some(worst),
            all_or_none: false,
        };
        let plan = self.seat.trader.inner.plan(&order).await;
        self.execute(plan).await
    }

    async fn reduce_position(&self, side: Side, size: f64, limit: f64) -> SeatResult {
        self.seat.reduce_position(side, size, limit).await
    }

    async fn rest(&self, side: Side, price: f64, size: f64) -> SeatResult {
        let (side, quantity, price) = self
            .order_terms(side, size, price)
            .map_err(|e| e.to_string())?;
        let order = PhoenixOrder::Limit {
            side,
            price,
            quantity,
        };
        let plan = self.seat.trader.inner.plan(&order).await;
        self.execute(plan).await
    }

    async fn cancel_all(&self) -> SeatResult {
        let plan = self.seat.trader.inner.plan_cancel_all();
        self.execute(plan).await
    }

    async fn top(&self) -> SeatResult<(Option<f64>, Option<f64>)> {
        self.seat.top().await
    }

    async fn top_sized(&self, min_size: f64) -> SeatResult<(Option<f64>, Option<f64>)> {
        self.seat.top_sized(min_size).await
    }

    async fn position(&self) -> SeatResult<f64> {
        self.seat.position().await
    }

    fn tick(&self) -> f64 {
        self.seat.tick()
    }

    fn lot(&self) -> f64 {
        self.seat.lot()
    }

    async fn index(&self) -> SeatResult<Option<f64>> {
        self.seat.index().await
    }

    fn last_signature(&self) -> Option<String> {
        lock(&self.last).clone()
    }
}
/// A seat's last signature, locked. Its holders only copy a string in or
/// out, so a lock a panic poisoned still holds a whole one.
fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod exit_tests {
    use mtx_kit::{
        chain::mock::MockChainClient,
        protocols::phoenix::eternal::{Dispatch, PhoenixOrderOptions},
    };
    use solana_signer::Signer;

    use super::*;

    fn market(key: &Keypair) -> PerpMarket {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../snapshots/phoenix-spcx-2026-10-29/exchange.json");
        let exchange = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        PerpMarket::new(exchange, path, "SPCX", "http://127.0.0.1:1", key.pubkey()).unwrap()
    }
    fn trader(
        market: &PerpMarket,
        key: &Keypair,
        chain: Arc<MockChainClient>,
        dispatch: Dispatch,
    ) -> Arc<Trader> {
        let trader = market
            .trader(key.insecure_clone(), "http://127.0.0.1:1")
            .unwrap();
        Arc::new(Trader {
            inner: trader.inner.with_chain(chain).with_dispatch(dispatch),
            ..trader
        })
    }

    #[tokio::test]
    async fn guest_cancels_use_orders_and_host_exits_use_confirmed_exit_capability() {
        for pooled in [false, true] {
            let key = Keypair::new();
            let market = market(&key);
            let orders = Arc::new(MockChainClient::new());
            let exits = Arc::new(MockChainClient::new());
            let dispatch = if pooled {
                Dispatch::FireAndForget { simulate: false }
            } else {
                Dispatch::Confirm
            };
            let seat = PerpSeat::new(
                "synthetic".into(),
                trader(&market, &key, orders.clone(), dispatch),
            )
            .pooled(pooled)
            .host_exits(Some(trader(
                &market,
                &key,
                exits.clone(),
                Dispatch::FireAndForget { simulate: false },
            )));
            let planned = Planned {
                line: 0,
                venue: None,
                client_id: None,
                action: Action::Book(mtx_kit::BookAction::CancelAll),
                reduce_only: false,
                expires_slot: None,
                tx: None,
            };
            let sent = seat.send(&planned).await;
            assert!(sent.sent);
            assert_eq!(orders.sent().len(), 1);
            assert!(
                exits.sent().is_empty(),
                "a guest cancel cannot select the host capability"
            );
            seat.cancel_all().await.unwrap();
            assert_eq!(exits.confirmation_requests(), 1);
            seat.reduce_position(Side::Ask, 1.0, 140.0).await.unwrap();
            assert_eq!(exits.confirmation_requests(), 2);
            assert_eq!(orders.sent().len(), 1);
            assert_reduce_only(&market, &key, &exits).await;
            exits.push_send_failure(solana_transaction::TransactionError::AccountNotFound);
            assert!(seat.cancel_all().await.is_err());
        }
    }

    #[tokio::test]
    async fn pooled_orders_report_submission_until_reconciled() {
        for pooled in [false, true] {
            let key = Keypair::new();
            let market = market(&key);
            let chain = Arc::new(MockChainClient::new());
            let dispatch = if pooled {
                Dispatch::FireAndForget { simulate: false }
            } else {
                Dispatch::Confirm
            };
            let seat = PerpSeat::new(
                "synthetic".into(),
                trader(&market, &key, chain.clone(), dispatch),
            )
            .pooled(pooled);
            let planned = Planned {
                line: 0,
                venue: None,
                client_id: None,
                action: Action::Book(mtx_kit::BookAction::Market {
                    side: Side::Bid,
                    size: 1.0,
                    limit: 150.0,
                }),
                reduce_only: false,
                expires_slot: None,
                tx: None,
            };
            let sent = seat.send(&planned).await;
            assert!(sent.sent);
            assert_eq!(chain.sent().len(), 1);
            match sent.state {
                mtx_kit::SendState::Submitted(signature) => {
                    assert!(pooled);
                    assert!(!signature.is_empty());
                }
                mtx_kit::SendState::Landed(signature) => {
                    assert!(!pooled);
                    assert!(!signature.is_empty());
                }
                state => panic!("unexpected send outcome: {state:?}"),
            }
            chain.push_send_failure(solana_transaction::TransactionError::AccountNotFound);
            let failed = seat.send(&planned).await;
            assert!(matches!(failed.state, mtx_kit::SendState::Failed { .. }));
        }
    }

    async fn assert_reduce_only(market: &PerpMarket, key: &Keypair, exits: &MockChainClient) {
        // Compare the actual signed message to the SDK's explicit reduce-only
        // IOC, not just to another host helper or a changed byte count.
        let expected = market
            .trader(key.insecure_clone(), "http://127.0.0.1:1")
            .unwrap();
        let plan = expected
            .inner
            .plan_with(
                &PhoenixOrder::Market {
                    side: CoreSide::Sell,
                    quantity: Decimal::from(1),
                    worst_price: Some(Decimal::from(140)),
                    all_or_none: false,
                },
                PhoenixOrderOptions {
                    reduce_only: true,
                    last_valid_slot: None,
                },
            )
            .await
            .unwrap();
        let expected: Vec<_> = plan.steps[0]
            .instructions
            .clone()
            .into_iter()
            .map(|i| i.data)
            .collect();
        let sent = exits.sent();
        let actual: Vec<_> = sent[1]
            .message
            .instructions()
            .iter()
            .map(|i| i.data.clone())
            .collect();
        assert_eq!(actual, expected);
    }
}
