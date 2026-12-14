//! The hosts' side of the edge: the session and the market the grader and
//! the run loop read, converted to exact units venue by venue, and a
//! sheet converted back to the orders they plan and send.
//!
//! The hosts keep their own planner behind the intents: it cuts nothing a
//! sheet sends (every line is already within its venue's cap), so it is a
//! second check, as the mandate's audit is a third.

use super::{
    VenueUnits,
    edge::{EdgeError, Rounding, Scale, fraction_floor},
    feeds::Address,
    market::{
        Account, Book, Clock, Fees, Fill, LendingPosition, Level, Limits, LiquidityPosition,
        OpenOrder, PriceRange, Prices, Rfq, RfqId, Role, SendSource, SendState, SendStatus,
        Session, Signature, Snapshot, Trade, Trigger, VenueId, VenueInfo, VenueKind, VenueView,
    },
    sheet::{Intent, Intents, LiquidityShape, SwapAmount, TimeInForce},
    units::{Money, Size},
    window::Window,
};
use crate::{Intent as HostIntent, InterfaceKind, LineOptions, Orders as HostOrders, Side};

/// What the edge knows of the session's venues, for every step.
pub(crate) struct Edge {
    venues: Vec<EdgeVenue>,
}

struct EdgeVenue {
    name: String,
    scale: Scale,
    /// The mandate's cap there, in base units.
    cap: f64,
}

/// The host's names for what a step's market numbers: the requests for
/// quotes and the liquidity positions, which the intents names by place.
#[derive(Default)]
pub(crate) struct Names {
    /// Each request's id and the venue it came from, as the host names them.
    rfqs: Vec<(String, String)>,
    liquidity: Vec<Vec<String>>,
}

impl Edge {
    /// The session in exact units, and the edge for its steps. `own` is the
    /// own market's scale if given; otherwise a perp's comes from the
    /// venue's metadata as `U` reads it, and anything else is in the pools'
    /// units.
    pub(crate) fn session<U: VenueUnits>(
        session: &crate::Session,
        own: Option<Scale>,
    ) -> Result<(Edge, Session), EdgeError> {
        // A host that lists no venues runs the task's perp alone: its
        // universe is that one market, named as the mandate would.
        let listed = if session.venues.is_empty() {
            crate::VenueInfo::of_perp_session(&session.mandate, &session.symbol, None)
        } else {
            session.venues.clone()
        };
        // Every perp's entry in the metadata at once: it lists every market
        // the venue has, and reading it whole was most of a start's cost.
        let perps: Vec<String> = listed
            .iter()
            .filter(|venue| venue.kind == InterfaceKind::Perp)
            .map(|venue| symbol_of(&venue.id).unwrap_or(&session.symbol).to_string())
            .collect();
        let perps: Vec<&str> = perps.iter().map(String::as_str).collect();
        let entries = U::perps(&session.venue, &perps);
        assert_eq!(entries.len(), perps.len(), "one entry a perp");
        let entry = |symbol: &str| {
            perps
                .iter()
                .position(|perp| *perp == symbol)
                .and_then(|place| entries[place])
        };
        let mut venues = Vec::with_capacity(listed.len());
        let mut infos = Vec::with_capacity(listed.len());
        for (index, listed) in listed.into_iter().enumerate() {
            // A session past VENUES_MAX venues keeps the first ones.
            let Some(id) = VenueId::new(index) else { break };
            let name = listed.id;
            // The task's own market is listed first: the host's scale, cap
            // and starting prices are its.
            let is_own = id == VenueId::OWN;
            let scale = match (is_own, own) {
                (true, Some(scale)) => scale,
                (true, None) | (false, _) => venue_scale(&entry, session, &name, listed.kind),
            };
            let cap = if is_own {
                session.cap
            } else {
                venue_cap(&session.mandate, &name).unwrap_or(session.cap)
            };
            // The host reports starting prices for the task's own market only.
            let (start_mark, start_oracle) = if is_own {
                (
                    Some(scale.ticks(session.start_mark)?),
                    Some(scale.ticks(session.start_oracle)?),
                )
            } else {
                (None, None)
            };
            infos.push(VenueInfo {
                id,
                kind: venue_kind(listed.kind),
                symbol: symbol_of(&name).unwrap_or(&session.symbol).to_string(),
                address: listed
                    .address
                    .as_deref()
                    .and_then(|text| Address::from_base58(text).ok()),
                tradable: listed.tradable,
                scale,
                cap: cap_lots(&scale, cap)?,
                start_mark,
                start_oracle,
                name: name.clone(),
            });
            venues.push(EdgeVenue { name, scale, cap });
        }
        assert!(
            !infos.is_empty(),
            "a session has at least the task's market"
        );
        let own_scale = venues[0].scale;
        let exact = Session {
            steps: session.steps,
            slots_per_step: session.slots_per_step,
            start_slot: session.start_slot,
            end_slot: session.end_slot,
            reports: session.reports,
            drawdown_max: limits(&own_scale, session.cap, session.max_drawdown)?.drawdown_max,
            seed: session.seed,
            venues: infos,
            mandate: session.mandate.clone(),
            authority: Address::from_base58(&session.authority).ok(),
            metadata: session.venue.clone(),
            vars: session.vars.clone(),
            applies_tx_options: session.applies_tx_options,
        };
        Ok((Edge { venues }, exact))
    }

    /// The market in exact units, and the names the intents' lines refer to:
    /// [`Edge::fill`] into a new snapshot, for tests and the last step.
    pub(crate) fn market(&self, market: &crate::Market) -> Result<(Snapshot, Names), EdgeError> {
        let mut exact = Snapshot::default();
        let mut names = Names::default();
        self.fill(market, &mut exact, &mut names)?;
        Ok((exact, names))
    }

    /// The market in exact units, written over `exact` and `names` in place:
    /// every field is set, and every window cleared and refilled without
    /// rewriting its capacity. A snapshot is tens of kilobytes of fixed
    /// capacity, and building a new one every step was most of a step's
    /// cost in a component (`Snapshot::default` alone, 124K of 257K fuel on
    /// 2026-12-13).
    pub(crate) fn fill(
        &self,
        market: &crate::Market,
        exact: &mut Snapshot,
        names: &mut Names,
    ) -> Result<(), EdgeError> {
        let own = &self.venues[0].scale;
        names.rfqs.clear();
        names.liquidity.resize_with(self.venues.len(), Vec::new);
        names.liquidity.iter_mut().for_each(Vec::clear);
        exact.clock = Clock {
            step: market.k,
            steps_left: market.steps_left,
            slot: market.slot,
        };
        exact.prices = Prices {
            mark: own.ticks(market.mark)?,
            oracle: own.ticks(market.oracle)?,
            index: own.ticks(market.index)?,
            best_bid: market.best_bid.map(|price| own.ticks(price)).transpose()?,
            best_ask: market.best_ask.map(|price| own.ticks(price)).transpose()?,
            mark_precise: own.fine_price(market.mark)?,
            oracle_precise: own.fine_price(market.oracle)?,
            index_precise: own.fine_price(market.index)?,
        };
        exact.account = Account {
            position: own.position(market.position.size)?,
            // What rests counts against the cap: rounded up.
            resting_bids: own.lots(market.resting_bids, Rounding::Up)?,
            resting_asks: own.lots(market.resting_asks, Rounding::Up)?,
            pnl: own.signed_atoms(market.pnl)?,
            peak_pnl: own.signed_atoms(market.peak_pnl)?,
            // What was lost counts against the limit: rounded up.
            drawdown: own.atoms(market.drawdown, Rounding::Up)?,
        };
        exact.limits = limits(own, market.cap, market.max_drawdown)?;
        exact.unix_timestamp = market.unix_timestamp;
        exact.pending.clear();
        exact.pending.extend(market.pending.iter().copied());
        exact.scale = *own;
        self.venue_views(market, exact, names)?;
        exact.fills.clear();
        for fill in &market.fills {
            if let Some(fill) = self.fill_of(fill)? {
                exact.fills.push(fill);
            }
        }
        exact.sends.clear();
        exact
            .sends
            .extend(market.sends.iter().map(|send| self.send(send)));
        self.rfqs(market, names, &mut exact.rfqs)?;
        exact.fees = market.fees.as_ref().map(fees);
        exact.trigger = market
            .trigger
            .as_ref()
            .map(|trigger| self.trigger(trigger))
            .transpose()?;
        Ok(())
    }

    /// Each venue's view, and its trades on the tape.
    fn venue_views(
        &self,
        market: &crate::Market,
        exact: &mut Snapshot,
        names: &mut Names,
    ) -> Result<(), EdgeError> {
        exact.venues.clear();
        exact.tape.clear();
        for (index, venue) in self.venues.iter().enumerate() {
            let id = VenueId::new(index).expect("the edge keeps at most VENUES_MAX venues");
            let host = market.venues.iter().find(|view| view.id == venue.name);
            let view = match host {
                Some(host) => self.view(id, venue, host, names)?,
                None if index == 0 => own_view(
                    exact,
                    cap_lots(&venue.scale, venue.cap)?,
                    venue.scale == Scale::POOL,
                ),
                None => continue,
            };
            for trade in host
                .and_then(|host| host.tape.as_ref())
                .into_iter()
                .flatten()
            {
                let trade = trade_of(id, &venue.scale, trade)?;
                exact.tape.push(trade);
            }
            exact.venues.push(view);
        }
        Ok(())
    }

    fn view(
        &self,
        id: VenueId,
        venue: &EdgeVenue,
        host: &crate::VenueView,
        names: &mut Names,
    ) -> Result<VenueView, EdgeError> {
        let scale = &venue.scale;
        let level = |level: &mtx_core::turns::Level| -> Result<Level, EdgeError> {
            Ok(Level {
                price: scale.ticks(level.price)?,
                size: scale.lots(level.base, Rounding::Nearest)?,
            })
        };
        let depth = match &host.depth {
            Some(book) => Some(Book {
                bids: Window::of(book.bids.iter().map(level).collect::<Result<Vec<_>, _>>()?),
                asks: Window::of(book.asks.iter().map(level).collect::<Result<Vec<_>, _>>()?),
            }),
            None => None,
        };
        let orders = host
            .orders
            .iter()
            .map(|order| {
                Ok(OpenOrder {
                    client_id: order.client_id,
                    side: order.side,
                    price: scale.ticks(order.price)?,
                    size: scale.lots(order.size, Rounding::Nearest)?,
                })
            })
            .collect::<Result<Vec<_>, EdgeError>>()?;
        names.liquidity[id.index()] = host
            .liquidity
            .iter()
            .map(|position| position.id.clone())
            .collect();
        let liquidity = host
            .liquidity
            .iter()
            .map(|position| liquidity_of(scale, position))
            .collect::<Result<Vec<_>, _>>()?;
        let lending = host
            .lending
            .map(|lending| lending_of(scale, &lending))
            .transpose()?;
        Ok(VenueView {
            id,
            best_bid: host.best_bid.map(|price| scale.ticks(price)).transpose()?,
            best_ask: host.best_ask.map(|price| scale.ticks(price)).transpose()?,
            depth,
            position: host
                .position
                .map(|position| scale.position(position.size))
                .transpose()?,
            cap: cap_lots(scale, venue.cap)?,
            orders: Window::of(orders),
            liquidity: Window::of(liquidity),
            lending,
            pool_units: venue.scale == Scale::POOL,
            scale: venue.scale,
        })
    }

    fn fill_of(&self, fill: &crate::OwnFill) -> Result<Option<Fill>, EdgeError> {
        let Some(id) = self.id(&fill.venue) else {
            return Ok(None);
        };
        let scale = &self.venues[id.index()].scale;
        Ok(Some(Fill {
            venue: id,
            slot: fill.slot,
            side: fill.side,
            price: scale.ticks(fill.price)?,
            size: scale.lots(fill.size, Rounding::Nearest)?,
            role: role_of(fill.role),
        }))
    }

    fn send(&self, send: &crate::SendStatus) -> SendStatus {
        let signature = |text: &str| signature_of(text);
        SendStatus {
            step: send.step,
            source: match send.source {
                crate::SendSource::Line(line) => SendSource::Line(line.min(u8::MAX as u32) as u8),
                crate::SendSource::Raw(raw) => SendSource::Raw(raw.min(u8::MAX as u32) as u8),
            },
            venue: self.id(&send.venue),
            client_id: send.client_id,
            expires_slot: send.expires_slot,
            state: match &send.state {
                crate::SendState::Submitted(_) => SendState::Submitted,
                crate::SendState::Responded(_) => SendState::Responded,
                crate::SendState::Landed(text) => SendState::Landed(signature(text)),
                crate::SendState::Failed {
                    signature: text, ..
                } => SendState::Failed(text.as_deref().and_then(signature)),
                crate::SendState::NotSent(_) => SendState::NotSent,
                crate::SendState::Delayed => SendState::Delayed,
                crate::SendState::Expired => SendState::Expired,
            },
            reason: send.state.reason().map(super::market::Reason::of_text),
            slot: send.slot,
            fee: send.fee,
            tip: send.tip,
        }
    }

    fn rfqs(
        &self,
        market: &crate::Market,
        names: &mut Names,
        rfqs: &mut Window<Rfq, { super::market::RFQS_MAX }>,
    ) -> Result<(), EdgeError> {
        rfqs.clear();
        for rfq in market.rfqs.iter().take(super::market::RFQS_MAX) {
            // A request board (`rfq:<symbol>`) isn't one of the session's
            // venues: a request is for the market of its symbol, in that
            // market's units, or the own market's.
            let venue = self
                .id(&rfq.venue)
                .or_else(|| self.of_symbol(&rfq.venue))
                .unwrap_or(VenueId::OWN);
            let scale = &self.venues[venue.index()].scale;
            let id = RfqId(names.rfqs.len() as u8);
            names.rfqs.push((rfq.id.clone(), rfq.venue.clone()));
            rfqs.push(Rfq {
                id,
                venue,
                side: rfq.side,
                size: scale.lots(rfq.size, Rounding::Nearest)?,
                deadline_slot: rfq.deadline_slot,
            });
        }
        Ok(())
    }

    fn trigger(&self, trigger: &mtx_core::turns::Trigger) -> Result<Trigger, EdgeError> {
        let venue = self.id(&trigger.market);
        let scale = venue.map_or(Scale::POOL, |id| self.venues[id.index()].scale);
        Ok(Trigger {
            signature: signature_of(&trigger.signature).unwrap_or(Signature([0; 64])),
            slot: trigger.slot,
            venue,
            side: side_of(trigger.side),
            size: scale.lots(trigger.base, Rounding::Nearest)?,
            predicted: trigger.predicted,
        })
    }

    /// The venue trading the symbol a request board names (`rfq:SOL` is for
    /// the session's `…:SOL` market).
    fn of_symbol(&self, board: &str) -> Option<VenueId> {
        let symbol = board
            .rsplit(':')
            .next()
            .filter(|symbol| !symbol.is_empty())?;
        let index = self.venues.iter().position(|venue| {
            venue
                .name
                .split('@')
                .next()
                .is_some_and(|name| name.rsplit(':').next() == Some(symbol))
        })?;
        VenueId::new(index)
    }

    /// The venue the host names `name`: the own one for an empty name.
    fn id(&self, name: &str) -> Option<VenueId> {
        if name.is_empty() {
            return Some(VenueId::OWN);
        }
        let index = self.venues.iter().position(|venue| venue.name == name)?;
        VenueId::new(index)
    }

    /// The sheet as the host's orders, in the same order, and its raw
    /// transactions sent after them.
    pub(crate) fn write(&self, sheet: &Intents, names: &Names, orders: &mut HostOrders) {
        for line in sheet.lines() {
            let venue = &self.venues[line.venue.index()];
            let Some(intent) = intent_of(&venue.scale, &line.intent, names, line.venue, self)
            else {
                continue;
            };
            let venue_name = match line.intent {
                // An answer goes back to the board the request came from.
                Intent::Respond { rfq, .. } => names
                    .rfqs
                    .get(rfq.0 as usize)
                    .map(|(_, board)| board.clone()),
                // Every other intent goes to its line's venue, named unless
                // it is the session's own.
                Intent::Take { .. }
                | Intent::Rest { .. }
                | Intent::CancelAll
                | Intent::Cancel { .. }
                | Intent::Swap { .. }
                | Intent::AddLiquidity { .. }
                | Intent::RemoveLiquidity { .. }
                | Intent::Deposit { .. }
                | Intent::Withdraw { .. }
                | Intent::Borrow { .. }
                | Intent::Repay { .. }
                | Intent::Liquidate { .. }
                | Intent::Flash { .. }
                | Intent::PushPrice
                | Intent::Cycle { .. } => (line.venue != VenueId::OWN).then(|| venue.name.clone()),
            };
            let options = LineOptions {
                venue: venue_name,
                client_id: line.options.client_id,
                time_in_force: match line.options.time_in_force {
                    TimeInForce::Gtc => crate::TimeInForce::Gtc,
                    TimeInForce::PostOnly => crate::TimeInForce::PostOnly,
                    TimeInForce::Ioc => crate::TimeInForce::Ioc,
                },
                reduce_only: line.options.reduce_only,
                participation: None,
                expires_slot: line.options.expires_slot,
                tx: line.options.tx,
            };
            orders.push(intent, options);
        }
        for attempt in sheet.refusals() {
            let venue = self
                .venues
                .get(attempt.venue.index())
                .map_or("", |venue| venue.name.as_str());
            crate::log(&format!(
                "the sheet refused a line on {}: {:?}",
                if venue.is_empty() {
                    "the own market"
                } else {
                    venue
                },
                attempt.refusal
            ));
        }
        for raw in sheet.raws() {
            // What became of it is in the next step's sends; a refusal now
            // (no raw sends in this session) is the host's to log.
            if let Err(why) = crate::send_raw(&raw.host()) {
                crate::log(&format!("a raw transaction wasn't sent: {why}"));
            }
        }
    }
}

/// The host's intent for one order; `None` for a name the step's market
/// doesn't have (a request that closed, a position that was removed).
fn intent_of(
    scale: &Scale,
    order: &Intent,
    names: &Names,
    venue: VenueId,
    edge: &Edge,
) -> Option<HostIntent> {
    let base = |lots: Size| scale.base(lots);
    let position = |index: Option<u8>| -> Option<Option<String>> {
        match index {
            None => Some(None),
            Some(index) => names
                .liquidity
                .get(venue.index())?
                .get(index as usize)
                .cloned()
                .map(Some),
        }
    };
    Some(match *order {
        Intent::Take { side, size, limit } => HostIntent::Market {
            side,
            size: base(size),
            limit: scale.price(limit),
        },
        Intent::Rest { side, price, size } => HostIntent::Limit {
            side,
            price: scale.price(price),
            size: base(size),
        },
        Intent::CancelAll => HostIntent::CancelAll,
        Intent::Cancel { client_id } => HostIntent::Cancel { client_id },
        Intent::Swap {
            side,
            amount,
            limit,
        } => {
            let (amount, unit) = match amount {
                SwapAmount::Base(lots) => (base(lots), crate::AmountUnit::Base),
                SwapAmount::Quote(atoms) => (scale.quote(atoms), crate::AmountUnit::Quote),
            };
            HostIntent::Swap {
                side,
                amount,
                unit,
                limit: scale.price(limit),
            }
        }
        Intent::AddLiquidity {
            base: amount,
            quote,
            range,
            position: index,
            shape,
        } => HostIntent::AddLiquidity {
            base: base(amount),
            quote: scale.quote(quote),
            range: range.map(|range| price_range(scale, range)),
            position: position(index)?,
            shape: shape.map(|shape| match shape {
                LiquidityShape::Spot => crate::LiquidityShape::Spot,
                LiquidityShape::Curve => crate::LiquidityShape::Curve,
                LiquidityShape::BidAsk => crate::LiquidityShape::BidAsk,
            }),
        },
        Intent::RemoveLiquidity {
            position: index,
            share,
            min_base,
            min_quote,
        } => HostIntent::RemoveLiquidity {
            position: position(index)?,
            share: f64::from(share.get()) / f64::from(super::units::BPS_MAX),
            min_base: min_base.map(base),
            min_quote: min_quote.map(|atoms| scale.quote(atoms)),
        },
        Intent::Deposit { amount } => HostIntent::Deposit {
            amount: amount.map(base),
        },
        Intent::Withdraw { amount } => HostIntent::Withdraw {
            amount: amount.map(base),
        },
        Intent::Borrow { amount } => HostIntent::Borrow {
            amount: amount.map(base),
        },
        Intent::Repay { amount } => HostIntent::Repay {
            amount: amount.map(base),
        },
        Intent::Liquidate {
            obligation,
            collateral,
            repay,
            min_received,
        } => HostIntent::Liquidate {
            obligation: obligation.to_base58(),
            collateral: edge.venues.get(collateral.index())?.name.clone(),
            repay: base(repay),
            min_received: min_received.map(base),
        },
        Intent::Flash { amount } => HostIntent::Flash {
            amount: base(amount),
        },
        Intent::PushPrice => HostIntent::PushPrice,
        Intent::Respond {
            rfq,
            bid,
            ask,
            size,
        } => HostIntent::Respond {
            id: names.rfqs.get(rfq.0 as usize)?.0.clone(),
            bid: bid.map(|price| scale.price(price)),
            ask: ask.map(|price| scale.price(price)),
            size: size.map(base),
        },
        Intent::Cycle { quote } => HostIntent::Cycle {
            quote_id: quote.iter().map(|byte| format!("{byte:02x}")).collect(),
        },
    })
}

fn price_range(scale: &Scale, range: PriceRange) -> crate::PriceRange {
    crate::PriceRange {
        lower: scale.price(range.lower),
        upper: scale.price(range.upper),
    }
}

/// The own venue's view, for a session whose market lists no venues.
fn own_view(market: &Snapshot, cap: Size, pool_units: bool) -> VenueView {
    VenueView {
        id: VenueId::OWN,
        best_bid: market.prices.best_bid,
        best_ask: market.prices.best_ask,
        depth: None,
        position: Some(market.account.position),
        cap,
        orders: Window::new(),
        liquidity: Window::new(),
        lending: None,
        pool_units,
        scale: market.scale,
    }
}

fn trade_of(
    venue: VenueId,
    scale: &Scale,
    trade: &mtx_core::turns::Trade,
) -> Result<Trade, EdgeError> {
    Ok(Trade {
        venue,
        slot: trade.slot,
        taker_side: side_of(trade.side),
        price: scale.ticks(trade.price)?,
        size: scale.lots(trade.base, Rounding::Nearest)?,
        own: trade.own.map(role_of),
    })
}

fn liquidity_of(
    scale: &Scale,
    position: &crate::LiquidityPosition,
) -> Result<LiquidityPosition, EdgeError> {
    Ok(LiquidityPosition {
        range: position
            .range
            .map(|range| {
                Ok::<_, EdgeError>(PriceRange {
                    lower: scale.ticks(range.lower)?,
                    upper: scale.ticks(range.upper)?,
                })
            })
            .transpose()?,
        base: scale.lots(position.base, Rounding::Down)?,
        quote: scale.atoms(position.quote, Rounding::Down)?,
        fees_base: scale.lots(position.fees_base, Rounding::Down)?,
        fees_quote: scale.atoms(position.fees_quote, Rounding::Down)?,
    })
}

fn lending_of(
    scale: &Scale,
    lending: &crate::LendingPosition,
) -> Result<LendingPosition, EdgeError> {
    Ok(LendingPosition {
        supplied: scale.lots(lending.supplied, Rounding::Down)?,
        // Debt counts against the account: rounded up.
        borrowed: scale.lots(lending.borrowed, Rounding::Up)?,
        health: lending.health.map(fraction_floor).transpose()?,
    })
}

fn fees(fees: &crate::FeeView) -> Fees {
    Fees {
        cu_prices: Window::of(fees.cu_prices.iter().copied()),
        tip_floor: fees.tip_floor,
        leaders: Window::of(
            fees.leaders
                .iter()
                .filter_map(|leader| Address::from_base58(leader).ok()),
        ),
    }
}

fn limits(scale: &Scale, cap: f64, drawdown_max: f64) -> Result<Limits, EdgeError> {
    Ok(Limits {
        cap: cap_lots(scale, cap)?,
        // An unbounded limit, or one past what atoms count, is the most.
        drawdown_max: match scale.atoms(drawdown_max, Rounding::Down) {
            Err(EdgeError::NotFinite | EdgeError::OutOfRange) if drawdown_max > 0.0 => Money::MAX,
            converted => converted?,
        },
    })
}

/// A cap in lots, rounded down: an unbounded one (a wildcard allowance's
/// `max_position`), or one past what lots can count, is [`Size::MAX`],
/// which no sum of a step's intents' lines reaches.
fn cap_lots(scale: &Scale, cap: f64) -> Result<Size, EdgeError> {
    match scale.lots(cap, Rounding::Down) {
        Err(EdgeError::NotFinite | EdgeError::OutOfRange) if cap > 0.0 => Ok(Size::MAX),
        converted => converted,
    }
}

/// What a market trades: the third part of its name, before any
/// `@address` (`SOL` in `phoenix:perp:SOL`).
fn symbol_of(name: &str) -> Option<&str> {
    name.split(':')
        .nth(2)
        .map(|symbol| symbol.split('@').next().unwrap_or(symbol))
}

/// A venue's units: a perp's from the venue's metadata when it publishes
/// them, everything else in the pools' units.
fn venue_scale(
    entry: &impl Fn(&str) -> Option<Scale>,
    session: &crate::Session,
    name: &str,
    kind: InterfaceKind,
) -> Scale {
    let symbol = match (kind, symbol_of(name)) {
        (InterfaceKind::Perp, Some(symbol)) => symbol,
        (InterfaceKind::Perp, None) => session.symbol.as_str(),
        _ => return Scale::POOL,
    };
    entry(symbol).unwrap_or(Scale::POOL)
}

/// The mandate's cap on a venue, as its audit holds that instrument:
/// `@<address>` tells two markets of one instrument apart.
fn venue_cap(mandate: &crate::Mandate, name: &str) -> Option<f64> {
    let instrument: mtx_core::mandate::MarketRef =
        name.split('@').next().unwrap_or(name).parse().ok()?;
    // A wildcard that names its pools' assets needs them to admit a pool;
    // the session doesn't carry them, so such a pool takes the session's cap.
    mandate
        .allowance_of(&instrument, None)
        .map(|allowance| allowance.max_position)
}

fn venue_kind(kind: InterfaceKind) -> VenueKind {
    match kind {
        InterfaceKind::Perp => VenueKind::Perp,
        InterfaceKind::Spot => VenueKind::Book,
        InterfaceKind::Amm => VenueKind::Pool,
        InterfaceKind::Lending => VenueKind::Lending,
        InterfaceKind::StakePool => VenueKind::StakePool,
    }
}

fn side_of(side: mtx_core::Side) -> Side {
    match side {
        mtx_core::Side::Buy => Side::Bid,
        mtx_core::Side::Sell => Side::Ask,
    }
}

fn role_of(role: mtx_core::turns::Role) -> Role {
    match role {
        mtx_core::turns::Role::Taker => Role::Taker,
        mtx_core::turns::Role::Maker => Role::Maker,
    }
}

pub(crate) fn signature_of(text: &str) -> Option<Signature> {
    let mut bytes = [0u8; 64];
    let length = bs58::decode(text).onto(&mut bytes).ok()?;
    (length == 64).then_some(Signature(bytes))
}
