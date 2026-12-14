//! A [`Strategy`](crate::Strategy) as a WebAssembly component the grader
//! calls (feature `component`; `docs/adr/0003-strategy-lifecycle.md`). The world
//! is `wit/strategy.wit`, `mtx:strategy@0.6.0`; the grader still loads a
//! component built on 0.5.0 (`wit/0.5.0/strategy.wit`), 0.4.0
//! (`wit/0.4.0/strategy.wit`), 0.3.0 (`wit/0.3.0/strategy.wit`), 0.2.0
//! (`wit/0.2.0/strategy.wit`) or 0.1.0 (`wit/0.1.0/strategy.wit`).
//!
//! Build the strategy's crate as a `cdylib` for `wasm32-wasip2`, with
//! `mtx-kit` at `default-features = false, features = ["component"]`, and
//! export the strategy with [`export!`](crate::export). The output is a
//! component; name it `bot.wasm` in the bot's directory.

#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub mod bindings {
    wit_bindgen::generate!({
        world: "strategy",
        path: "wit/strategy.wit",
        pub_export_macro: true,
        default_bindings_module: "mtx_addon_kit::component::bindings",
    });
}

use bindings::mtx::strategy::types as wit;
use mtx_core::turns;

use crate::{
    Action, AmountUnit, Book, Execution, FeeView, Intent, InterfaceKind, LendingPosition,
    LineOptions, LiquidityPosition, LiquidityShape, Market, OpenOrder, OwnFill, Position,
    PriceRange, Reports, Rfq, Role, Route, SendSource, SendState, SendStatus, Session, Side,
    TimeInForce, TxOptions, VenueInfo, VenueView, raw,
};

/// The session, as the grader hands it to `start`.
#[doc(hidden)]
pub fn session(s: wit::Session) -> Result<Session, String> {
    Ok(Session {
        steps: s.steps,
        slots_per_step: s.slots_per_step,
        start_slot: s.start_slot,
        end_slot: s.end_slot,
        symbol: s.symbol,
        start_mark: s.start_mark,
        start_oracle: s.start_oracle,
        cap: s.cap,
        max_drawdown: s.max_drawdown,
        mandate: serde_json::from_str(&s.mandate).map_err(|e| format!("the mandate: {e}"))?,
        venue: s.venue,
        authority: s.authority,
        vars: s.vars,
        seed: s.seed,
        venues: s
            .venues
            .into_iter()
            .map(|v| VenueInfo {
                id: v.id,
                kind: match v.kind {
                    wit::MarketKind::Perp => InterfaceKind::Perp,
                    wit::MarketKind::Spot => InterfaceKind::Spot,
                    wit::MarketKind::Amm => InterfaceKind::Amm,
                    wit::MarketKind::Lending => InterfaceKind::Lending,
                    wit::MarketKind::StakePool => InterfaceKind::StakePool,
                },
                address: v.address,
                tradable: v.tradable,
            })
            .collect(),
        reports: Reports {
            tape: s.reports.tape,
            depth: s.reports.depth,
            timestamps: s.reports.timestamps,
            fees: s.reports.fees,
        },
        applies_tx_options: s.applies_tx_options,
    })
}

/// The market, as the grader hands it to `step`. The venues' tapes and
/// books are also [`Market::tape`] and [`Market::depth`], as a process gets
/// them.
#[doc(hidden)]
pub fn market(m: wit::Market) -> Market {
    let venues: Vec<VenueView> = m.venues.into_iter().map(venue_view).collect();
    let name = |id: &str| id.split(':').next().unwrap_or_default().to_string();
    Market {
        k: m.k,
        slot: m.slot,
        last: m.last,
        steps_left: m.steps_left,
        slots_left: m.slots_left,
        mark: m.mark,
        oracle: m.oracle,
        index: m.index,
        best_bid: m.best_bid,
        best_ask: m.best_ask,
        position: position(m.position),
        cap: m.cap,
        max_drawdown: m.max_drawdown,
        resting_bids: m.resting_bids,
        resting_asks: m.resting_asks,
        pnl: m.pnl,
        peak_pnl: m.peak_pnl,
        drawdown: m.drawdown,
        tape: venues
            .iter()
            .flat_map(|v| v.tape.iter().flatten().cloned())
            .collect(),
        depth: venues
            .iter()
            .filter_map(|v| {
                let book = v.depth.as_ref()?;
                Some(turns::BookLevels {
                    venue: name(&v.id),
                    market: Some(v.id.clone()),
                    bids: book.bids.clone(),
                    asks: book.asks.clone(),
                })
            })
            .collect(),
        unix_timestamp: m.unix_timestamp,
        venues,
        sends: m.sends.into_iter().map(send_status).collect(),
        fills: m
            .fills
            .into_iter()
            .map(|f| OwnFill {
                venue: f.venue,
                slot: f.slot,
                side: kit_side(f.side),
                price: f.price,
                size: f.size,
                role: role(f.role),
            })
            .collect(),
        rfqs: m
            .rfqs
            .into_iter()
            .map(|r| Rfq {
                id: r.id,
                venue: r.venue,
                side: r.side.map(kit_side),
                size: r.size,
                deadline_slot: r.deadline_slot,
            })
            .collect(),
        notes: m.notes,
        fees: m.fees.map(|f| FeeView {
            cu_prices: f.cu_prices,
            tip_floor: f.tip_floor,
            leaders: f.leaders,
        }),
        trigger: m.trigger.map(|t| mtx_core::turns::Trigger {
            signature: t.signature,
            slot: t.slot,
            market: t.venue,
            side: match t.side {
                wit::Side::Bid => mtx_core::Side::Buy,
                wit::Side::Ask => mtx_core::Side::Sell,
            },
            base: t.base,
            predicted: t.predicted,
        }),
        // One the guest can't read (an address that isn't 32 bytes of
        // base58) is left out: the host wrote them, so it never happens.
        pending: m.pending.into_iter().filter_map(pending).collect(),
    }
}

/// A pending intent as the host handed it.
fn pending(p: wit::PendingIntent) -> Option<mtx_core::pending::Pending> {
    use mtx_core::pending as core;
    let intent = match p.intent {
        wit::IntentKind::Swap(s) => core::Intent::Swap(core::Swap {
            venue: address(&s.venue)?,
            pool: address(&s.pool)?,
            direction: match s.direction {
                wit::SwapDirection::BaseIn => core::SwapDirection::BaseIn,
                wit::SwapDirection::QuoteIn => core::SwapDirection::QuoteIn,
                wit::SwapDirection::PaysInto(vault) => {
                    core::SwapDirection::PaysInto(address(&vault)?)
                }
            },
            amount: s.amount,
            limit: s.limit,
            exact_in: s.exact_in,
            // WIT 0.5 carries no price limit: a component's intent has none.
            price_limit: 0,
        }),
        wit::IntentKind::BookOrder(o) => core::Intent::BookOrder(core::BookOrder {
            venue: address(&o.venue)?,
            market: address(&o.market)?,
            side: match o.side {
                wit::Side::Bid => mtx_core::Side::Buy,
                wit::Side::Ask => mtx_core::Side::Sell,
            },
            price_ticks: o.price_ticks,
            size_lots: o.size_lots,
            action: match o.action {
                wit::OrderAction::Place => core::OrderAction::Place,
                wit::OrderAction::Take => core::OrderAction::Take,
                wit::OrderAction::CancelAll => core::OrderAction::CancelAll,
            },
        }),
        wit::IntentKind::OracleUpdate(u) => core::Intent::OracleUpdate(core::OracleUpdate {
            venue: address(&u.venue)?,
            feed: address(&u.feed)?,
            price: u.price,
            confidence: u.confidence,
            exponent: u.exponent,
        }),
        wit::IntentKind::LiquidityChange(c) => {
            core::Intent::LiquidityChange(core::LiquidityChange {
                venue: address(&c.venue)?,
                pool: address(&c.pool)?,
                delta: c.delta.parse().ok()?,
            })
        }
        wit::IntentKind::TokenTransfer(t) => core::Intent::TokenTransfer(core::TokenTransfer {
            program: address(&t.program)?,
            mint: match t.mint {
                Some(mint) => Some(address(&mint)?),
                None => None,
            },
            from: address(&t.source)?,
            to: address(&t.destination)?,
            amount: t.amount,
        }),
    };
    Some(core::Pending {
        slot: p.slot,
        signature: bs58::decode(&p.signature)
            .into_vec()
            .ok()?
            .try_into()
            .ok()?,
        instruction: p.instruction,
        intent,
    })
}

/// 32 bytes of base58.
fn address(text: &str) -> Option<mtx_core::feed::Address> {
    bs58::decode(text).into_vec().ok()?.try_into().ok()
}

fn position(p: wit::Position) -> Position {
    Position {
        size: p.size,
        entry_usd: p.entry_usd,
    }
}

fn role(role: wit::Role) -> Role {
    match role {
        wit::Role::Taker => Role::Taker,
        wit::Role::Maker => Role::Maker,
    }
}

fn range(r: wit::PriceRange) -> PriceRange {
    PriceRange {
        lower: r.lower,
        upper: r.upper,
    }
}

fn venue_view(v: wit::VenueView) -> VenueView {
    let name = v.id.split(':').next().unwrap_or_default().to_string();
    let levels = |levels: Vec<wit::Level>| {
        levels
            .into_iter()
            .map(|l| turns::Level {
                price: l.price,
                base: l.size,
            })
            .collect()
    };
    VenueView {
        best_bid: v.best_bid,
        best_ask: v.best_ask,
        depth: v.depth.map(|book| Book {
            bids: levels(book.bids),
            asks: levels(book.asks),
        }),
        tape: v.tape.map(|tape| {
            tape.into_iter()
                .map(|t| turns::Trade {
                    venue: name.clone(),
                    market: Some(v.id.clone()),
                    side: match t.side {
                        wit::Side::Bid => mtx_core::Side::Buy,
                        wit::Side::Ask => mtx_core::Side::Sell,
                    },
                    price: t.price,
                    base: t.size,
                    slot: t.slot,
                    taker: t.taker,
                    maker: t.maker,
                    own: t.role.map(role),
                })
                .collect()
        }),
        position: v.position.map(position),
        orders: v
            .orders
            .into_iter()
            .map(|o| OpenOrder {
                client_id: o.client_id,
                side: kit_side(o.side),
                price: o.price,
                size: o.size,
            })
            .collect(),
        liquidity: v
            .liquidity
            .into_iter()
            .map(|p| LiquidityPosition {
                id: p.id,
                range: p.range.map(range),
                base: p.base,
                quote: p.quote,
                fees_base: p.fees_base,
                fees_quote: p.fees_quote,
            })
            .collect(),
        lending: v.lending.map(|l| LendingPosition {
            supplied: l.supplied,
            borrowed: l.borrowed,
            health: l.health,
        }),
        stats: v.stats,
        id: v.id,
    }
}

fn send_status(s: wit::SendStatus) -> SendStatus {
    let expires_slot = match &s.order {
        Some(wit::Order::Limit(o)) => o.expires_slot,
        Some(wit::Order::Respond(r)) => r.expiry_slot,
        _ => None,
    };
    SendStatus {
        expires_slot,
        step: s.step,
        source: match s.source {
            wit::SendSource::Line(n) => SendSource::Line(n),
            wit::SendSource::Raw(n) => SendSource::Raw(n),
        },
        venue: s.venue,
        client_id: s.client_id,
        order: s.order.map(|order| match order {
            wit::Order::Market(o) => Action::Book(crate::BookAction::Market {
                side: kit_side(o.side),
                size: o.size,
                limit: o.limit,
            }),
            wit::Order::Limit(o) => match o.time_in_force {
                wit::TimeInForce::Gtc => Action::Book(crate::BookAction::Limit {
                    side: kit_side(o.side),
                    price: o.price,
                    size: o.size,
                }),
                wit::TimeInForce::PostOnly => Action::Book(crate::BookAction::PostOnly {
                    side: kit_side(o.side),
                    price: o.price,
                    size: o.size,
                }),
                wit::TimeInForce::Ioc => Action::Book(crate::BookAction::Market {
                    side: kit_side(o.side),
                    size: o.size,
                    limit: o.price,
                }),
            },
            wit::Order::CancelAll => Action::Book(crate::BookAction::CancelAll),
            wit::Order::Cancel(client_id) => Action::Book(crate::BookAction::Cancel { client_id }),
            wit::Order::Respond(r) => Action::Rfq(crate::RfqAction::Respond {
                id: r.id,
                bid: r.bid,
                ask: r.ask,
                size: r.size,
            }),
            wit::Order::Cycle(quote_id) => Action::Cycle { quote_id },
            wit::Order::Swap(o) => Action::Pool(crate::PoolAction::Swap {
                side: kit_side(o.side),
                amount: o.amount,
                unit: kit_unit(o.unit),
                limit: o.limit,
            }),
            wit::Order::AddLiquidity(o) => Action::Pool(crate::PoolAction::AddLiquidity {
                base: o.base,
                quote: o.quote,
                range: o.range.map(range),
                position: o.position,
                shape: o.shape.map(kit_shape),
            }),
            wit::Order::RemoveLiquidity(o) => Action::Pool(crate::PoolAction::RemoveLiquidity {
                position: o.position,
                share: o.share,
                min_base: o.min_base,
                min_quote: o.min_quote,
            }),
            wit::Order::Deposit(a) => {
                Action::Lending(crate::LendingAction::Deposit { amount: a.amount })
            }
            wit::Order::Withdraw(a) => {
                Action::Lending(crate::LendingAction::Withdraw { amount: a.amount })
            }
            wit::Order::Borrow(a) => {
                Action::Lending(crate::LendingAction::Borrow { amount: a.amount })
            }
            wit::Order::Repay(a) => {
                Action::Lending(crate::LendingAction::Repay { amount: a.amount })
            }
            wit::Order::Liquidate(o) => Action::Lending(crate::LendingAction::Liquidate {
                obligation: o.obligation,
                collateral: o.collateral,
                repay: o.repay,
                min_received: o.min_received,
            }),
            wit::Order::Flash(amount) => Action::Lending(crate::LendingAction::Flash { amount }),
            wit::Order::PushPrice => Action::Lending(crate::LendingAction::PushPrice),
        }),
        state: match s.state {
            wit::SendState::Landed(signature) => SendState::Landed(signature),
            wit::SendState::Failed(failure) => SendState::Failed {
                reason: failure.reason,
                signature: failure.signature,
            },
            wit::SendState::NotSent(why) => SendState::NotSent(why),
            wit::SendState::Delayed => SendState::Delayed,
            wit::SendState::Expired => SendState::Expired,
        },
        slot: s.slot,
        fee: s.fee,
        tip: s.tip,
    }
}

fn kit_side(side: wit::Side) -> Side {
    match side {
        wit::Side::Bid => Side::Bid,
        wit::Side::Ask => Side::Ask,
    }
}

fn side(side: Side) -> wit::Side {
    match side {
        Side::Bid => wit::Side::Bid,
        Side::Ask => wit::Side::Ask,
    }
}

fn kit_shape(shape: wit::LiquidityShape) -> LiquidityShape {
    match shape {
        wit::LiquidityShape::Spot => LiquidityShape::Spot,
        wit::LiquidityShape::Curve => LiquidityShape::Curve,
        wit::LiquidityShape::BidAsk => LiquidityShape::BidAsk,
    }
}

fn kit_unit(unit: wit::AmountUnit) -> AmountUnit {
    match unit {
        wit::AmountUnit::Base => AmountUnit::Base,
        wit::AmountUnit::Quote => AmountUnit::Quote,
    }
}

fn wit_range(r: PriceRange) -> wit::PriceRange {
    wit::PriceRange {
        lower: r.lower,
        upper: r.upper,
    }
}

/// A line of the intents, as the grader takes it from `step`.
#[doc(hidden)]
pub fn intent((intent, options): (Intent, LineOptions)) -> wit::Intent {
    let time_in_force = match options.time_in_force {
        TimeInForce::Gtc => wit::TimeInForce::Gtc,
        TimeInForce::PostOnly => wit::TimeInForce::PostOnly,
        TimeInForce::Ioc => wit::TimeInForce::Ioc,
    };
    let amount = |amount| wit::Amount { amount };
    let action = match intent {
        Intent::Target {
            position,
            execution:
                Execution {
                    max_per_step,
                    slice,
                    slippage_bps,
                    min_trade,
                },
        } => wit::Action::Target(wit::Target {
            position,
            execution: wit::Execution {
                max_per_step,
                slice,
                slippage_bps,
                min_trade,
                participation: options.participation,
            },
        }),
        Intent::Quote { bid, ask, size } => wit::Action::Quote(wit::Quote {
            bid,
            ask,
            size,
            post_only: options.time_in_force == TimeInForce::PostOnly,
            expires_slot: options.expires_slot,
        }),
        Intent::Market {
            side: s,
            size,
            limit,
        } => wit::Action::Market(wit::MarketOrder {
            side: side(s),
            size,
            limit,
        }),
        Intent::Limit {
            side: s,
            price,
            size,
        } => wit::Action::Limit(wit::LimitOrder {
            side: side(s),
            price,
            size,
            time_in_force,
            expires_slot: options.expires_slot,
        }),
        Intent::CancelAll => wit::Action::CancelAll,
        Intent::Cancel { client_id } => wit::Action::Cancel(client_id),
        Intent::Respond { id, bid, ask, size } => wit::Action::Respond(wit::RfqResponse {
            id,
            bid,
            ask,
            size,
            expiry_slot: options.expires_slot,
        }),
        Intent::Cycle { quote_id } => wit::Action::Cycle(quote_id),
        Intent::Swap {
            side: s,
            amount,
            unit,
            limit,
        } => wit::Action::Swap(wit::Swap {
            side: side(s),
            amount,
            unit: match unit {
                AmountUnit::Base => wit::AmountUnit::Base,
                AmountUnit::Quote => wit::AmountUnit::Quote,
            },
            limit,
        }),
        Intent::AddLiquidity {
            base,
            quote,
            range,
            position,
            shape,
        } => wit::Action::AddLiquidity(wit::AddLiquidity {
            base,
            quote,
            range: range.map(wit_range),
            position,
            shape: shape.map(|shape| match shape {
                LiquidityShape::Spot => wit::LiquidityShape::Spot,
                LiquidityShape::Curve => wit::LiquidityShape::Curve,
                LiquidityShape::BidAsk => wit::LiquidityShape::BidAsk,
            }),
        }),
        Intent::RemoveLiquidity {
            position,
            share,
            min_base,
            min_quote,
        } => wit::Action::RemoveLiquidity(wit::RemoveLiquidity {
            position,
            share,
            min_base,
            min_quote,
        }),
        Intent::Deposit { amount: a } => wit::Action::Deposit(amount(a)),
        Intent::Withdraw { amount: a } => wit::Action::Withdraw(amount(a)),
        Intent::Borrow { amount: a } => wit::Action::Borrow(amount(a)),
        Intent::Repay { amount: a } => wit::Action::Repay(amount(a)),
        Intent::Liquidate {
            obligation,
            collateral,
            repay,
            min_received,
        } => wit::Action::Liquidate(wit::Liquidate {
            obligation,
            collateral,
            repay,
            min_received,
        }),
        Intent::Flash { amount } => wit::Action::Flash(amount),
        Intent::PushPrice => wit::Action::PushPrice,
    };
    wit::Intent {
        action,
        venue: options.venue,
        client_id: options.client_id,
        reduce_only: options.reduce_only,
        tx: options.tx.map(tx_options),
    }
}

fn tx_options(tx: TxOptions) -> wit::TxOptions {
    wit::TxOptions {
        cu_limit: tx.cu_limit,
        cu_price: tx.cu_price,
        tip: tx.tip,
        bundle: tx.bundle,
        route: tx.route.map(|route| match route {
            Route::Rpc => wit::Route::Rpc,
            Route::Staked => wit::Route::Staked,
            Route::Jito {
                bundle_only,
                dont_front,
            } => wit::Route::Jito(wit::JitoRoute {
                bundle_only,
                dont_front,
            }),
        }),
        retry_until_slot: tx.retry_until_slot,
        atomic: tx.atomic,
    }
}

fn account_key(key: &raw::AccountKey) -> wit::AccountKey {
    match key {
        raw::AccountKey::Address(address) => wit::AccountKey::Address(address.clone()),
        raw::AccountKey::Authority => wit::AccountKey::Authority,
        raw::AccountKey::Fresh(n) => wit::AccountKey::Fresh(*n),
        raw::AccountKey::Derived(n) => wit::AccountKey::Derived(*n),
    }
}

/// A raw transaction, as the grader's `send` takes it.
#[doc(hidden)]
pub fn raw_transaction(tx: &raw::RawTransaction) -> wit::RawTransaction {
    wit::RawTransaction {
        instructions: tx
            .instructions
            .iter()
            .map(|ix| wit::Instruction {
                program: ix.program.clone(),
                accounts: ix
                    .accounts
                    .iter()
                    .map(|a| wit::AccountMeta {
                        key: account_key(&a.key),
                        signer: a.signer,
                        writable: a.writable,
                    })
                    .collect(),
                data: ix.data.clone(),
            })
            .collect(),
        lookup_tables: tx.lookup_tables.clone(),
        fresh_signers: tx.fresh_signers,
        derived: tx
            .derived
            .iter()
            .map(|d| match d {
                raw::Derivation::Pda { program, seeds } => wit::Derivation::Pda(wit::Pda {
                    program: account_key(program),
                    seeds: seeds
                        .iter()
                        .map(|seed| match seed {
                            raw::Seed::Bytes(bytes) => wit::Seed::Bytes(bytes.clone()),
                            raw::Seed::Key(key) => wit::Seed::Key(account_key(key)),
                        })
                        .collect(),
                }),
                raw::Derivation::Ata {
                    owner,
                    mint,
                    token_program,
                } => wit::Derivation::Ata(wit::Ata {
                    owner: account_key(owner),
                    mint: account_key(mint),
                    token_program: account_key(token_program),
                }),
            })
            .collect(),
        tx: tx.tx.map(tx_options),
    }
}

/// [`crate::send_raw`] in a component: the grader's `send`.
#[cfg(target_arch = "wasm32")]
pub(crate) fn send(tx: &raw::RawTransaction) -> Result<raw::RawReceipt, String> {
    bindings::send(&raw_transaction(tx)).map(|receipt| raw::RawReceipt {
        id: receipt.id,
        fresh_signers: receipt.fresh_signers,
    })
}

pub use crate::log;

/// Exports a [`Strategy`](crate::Strategy) that is `Default` as the
/// component's `start`, `step` and `end`: `export!(MyStrategy)`, with every
/// venue in the pools' units, or `export!(MyStrategy, Units)` with a perp's
/// units read from the session's metadata by `Units`
/// ([`VenueUnits`](crate::decide::VenueUnits)). `mtx_kit::export!` passes
/// Phoenix's.
#[macro_export]
macro_rules! export {
    ($strategy:ty) => {
        $crate::export!($strategy, $crate::decide::PoolUnits);
    };
    ($strategy:ty, $units:ty) => {
        struct MtxStrategyComponent;

        thread_local! {
            static MTX_STRATEGY: ::std::cell::RefCell<$crate::Driver<$strategy, $units>> =
                ::std::cell::RefCell::new($crate::Driver::<$strategy, $units>::new(<$strategy as ::std::default::Default>::default()));
        }

        impl $crate::component::bindings::Guest for MtxStrategyComponent {
            fn start(
                session: $crate::component::bindings::mtx::strategy::types::Session,
            ) -> ::std::result::Result<(), ::std::string::String> {
                let session = $crate::component::session(session)?;
                MTX_STRATEGY.with(|s| {
                    $crate::Driver::start(&mut *s.borrow_mut(), &session).map_err(|e| e.to_string())
                })
            }

            fn step(
                market: $crate::component::bindings::mtx::strategy::types::Market,
            ) -> ::std::result::Result<
                ::std::vec::Vec<$crate::component::bindings::mtx::strategy::types::Intent>,
                ::std::string::String,
            > {
                let market = $crate::component::market(market);
                let mut orders = $crate::Orders::new();
                MTX_STRATEGY.with(|s| {
                    $crate::Driver::step(&mut *s.borrow_mut(), &market, &mut orders)
                        .map_err(|e| e.to_string())
                })?;
                Ok(orders.into_lines().into_iter().map($crate::component::intent).collect())
            }

            fn end(last: ::std::option::Option<$crate::component::bindings::mtx::strategy::types::Market>) {
                let last = last.map($crate::component::market);
                MTX_STRATEGY.with(|s| $crate::Driver::end(&mut *s.borrow_mut(), last.as_ref()))
            }
        }

        $crate::component::bindings::export!(MtxStrategyComponent with_types_in $crate::component::bindings);
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(bytes: &[u8]) -> String {
        bs58::encode(bytes).into_string()
    }

    fn transfer(mint: Option<String>) -> wit::PendingIntent {
        wit::PendingIntent {
            signature: text(&[3; 64]),
            slot: 9,
            instruction: 2,
            intent: wit::IntentKind::TokenTransfer(wit::PendingTokenTransfer {
                program: text(&[1; 32]),
                mint,
                source: text(&[2; 32]),
                destination: text(&[4; 32]),
                amount: 7,
            }),
        }
    }

    #[test]
    fn a_pending_intent_reads_as_the_host_wrote_it() {
        let read = pending(transfer(Some(text(&[5; 32])))).expect("well formed");
        assert_eq!(
            (read.slot, read.signature, read.instruction),
            (9, [3; 64], 2)
        );
        assert_eq!(
            read.intent,
            mtx_core::pending::Intent::TokenTransfer(mtx_core::pending::TokenTransfer {
                program: [1; 32],
                mint: Some([5; 32]),
                from: [2; 32],
                to: [4; 32],
                amount: 7,
            })
        );
        let change = wit::PendingIntent {
            intent: wit::IntentKind::LiquidityChange(wit::PendingLiquidityChange {
                venue: text(&[1; 32]),
                pool: text(&[2; 32]),
                delta: "-170141183460469231731687303715884105728".into(),
            }),
            ..transfer(None)
        };
        let Some(read) = pending(change) else {
            panic!("an i128's least value reads");
        };
        assert!(matches!(
            read.intent,
            mtx_core::pending::Intent::LiquidityChange(c) if c.delta == i128::MIN
        ));
    }

    #[test]
    fn a_malformed_pending_intent_is_left_out() {
        assert!(pending(transfer(Some("not base58!".into()))).is_none());
        assert!(pending(transfer(Some(text(&[5; 31])))).is_none());
        let short_signature = wit::PendingIntent {
            signature: text(&[3; 32]),
            ..transfer(None)
        };
        assert!(pending(short_signature).is_none());
    }
}
