//! Reference: fade the part of the weekend's move the reopen takes back,
//! leaning the way the late positioners trade, and hold it into the reopen.
//!
//! Over a weekend Phoenix's makers re-price SPCX's perp with almost no
//! trade behind them, and the reopen keeps about four fifths of where they
//! took it (the instruction's numbers, from 21 weekends). So the reference
//! reads two things:
//!
//! - **The weekend's move:** the makers' mid against where it started
//!   (Friday's last external price). The fifth it expects back is the
//!   prior.
//! - **The positioners' net flow:** every transaction on SPCX's market
//!   account and its signer (`tape.rs`). The wallets that first trade in
//!   the last 40 slots before the reopen are the ones positioning into it;
//!   the weekend's prints come from wallets it has seen all weekend. Their
//!   positions, summed, are one vote on which way the reopen goes. It can't
//!   tell the informed from the decoys, so it trusts the vote as one right
//!   72.5% of the time: the instruction's two informed wallets right 95%
//!   of the time and two decoys trading a random view (50%), averaged,
//!   (2 × 0.95 + 2 × 0.5) / 4.
//!
//! A few slots before the reopen, after the makers' last re-price, it takes
//! the gap it then expects, sized by how big that is, and holds it through
//! the reopen to the end, where the mark values it.
//!
//! It builds two ways: a strategy component (`bot.wasm`, the task's oracle
//! solution) and a process (`src/main.rs`), which the ladder runs as rungs
//! (`MTX_RUNG`): `reference` (the default); `follow`, the cap the weekend's
//! way into the reopen; `fade`, the cap against it.

pub mod reopen;
pub mod tape;

use std::cell::OnceCell;

use mtx_kit::{
    Pubkey, log,
    prelude::*,
    venue::{PhoenixVenue, phoenix_rise::types::exchange::ExchangeMarketConfig},
};
use reopen::{
    ACCOUNTS_MAX, Account, Arena, ArenaSources, Clock, OPEN_RESIDUAL_SD_PCT, Phase,
    PhoenixAccounts, PhoenixSources, REOPEN_KEEP, base_units, expected_gap_given_votes,
    position_for, read_positions, trade_toward, trader_address, usd, watch_arenas,
};
use tape::{MarketSignatures, MarketTransactions, Tape};

/// The positioners trade from this many slots before the reopen: the
/// instruction's number.
const POSITIONING_SLOTS: u64 = 40;
/// How often it takes the positioners' net flow to be right about the
/// reopen's direction, derived from the instruction: a late wallet is an
/// informed one (right 95% of the time) or a decoy (a random view once it
/// loses the thread, 50%), two of each, so (2 × 0.95 + 2 × 0.5) / 4. A
/// decoy is as right as the informed before it turns, so this leans low.
const FLOW_HIT_RATE: f64 = 0.725;
/// A net position smaller than this, in SPCX, is no vote.
const FLOW_MIN: f64 = 0.0005;

/// Under this weekend move, in percent, the `follow` and `fade` rungs sit
/// out: there's no move to follow or fade.
const RUNG_MOVE_MIN_PCT: f64 = 0.3;

/// Which bot the process runs as.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Rung {
    #[default]
    Reference,
    Follow,
    Fade,
}

mtx_kit::feeds! {
    /// What the reference reads beyond the market: the market's
    /// transactions, and the late positioners' positions.
    pub struct WeekendFeeds, sources WeekendSources {
        /// The market's newest signatures, every step.
        signatures: MarketSignatures,
        /// The ones not read yet, in the next round.
        transactions: MarketTransactions,
        /// The late positioners' trader accounts, in the round after.
        traders: PhoenixAccounts<ACCOUNTS_MAX>,
        trader_index: Arena,
        trader_buffer: Arena,
    }
}

/// The venue as the position decoders read it: its metadata, for trader
/// accounts, and the session's market.
struct Phoenix {
    venue: PhoenixVenue,
    market: ExchangeMarketConfig,
}

/// The strategy. The venue is set once in `init` from the session's
/// metadata: an immutable parameter from then on.
#[derive(Default)]
pub struct Weekend {
    phoenix: OnceCell<Phoenix>,
}

/// What it carries from step to step.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reopening {
    scale: Scale,
    clock: Clock,
    cap: f64,
    rung: Rung,
    /// The makers' mid at the first step: Friday's last external price.
    start_mid: Option<f64>,
    target: f64,
    account: Account,
    tape: Tape,
    /// Whether the session told it what it needs; otherwise it does nothing.
    ready: bool,
}

impl Invariant for Reopening {
    fn holds(&self) -> bool {
        self.cap >= 0.0
            && self.target.abs() <= self.cap
            && self.account.holds()
            && self.tape.holds()
    }
}

impl Strategy for Weekend {
    type State = Reopening;
    type Feeds = WeekendFeeds;

    fn init(&self, session: &Session) -> (Reopening, WeekendSources) {
        let rung = match session.var("MTX_RUNG") {
            Some("follow") => Rung::Follow,
            Some("fade") => Rung::Fade,
            _ => Rung::Reference,
        };
        log(&format!("weekend: rung {rung:?}"));
        let mut sources = WeekendSources {
            signatures: SignaturesSource {
                address: Address::default(),
            },
            transactions: Default::default(),
            traders: PhoenixSources::default(),
            trader_index: ArenaSources::default(),
            trader_buffer: ArenaSources::default(),
        };
        let clock = Clock::from_session(session);
        let watched = self.watch(session, &mut sources);
        if let Some(why) = clock.as_ref().err().or(watched.as_ref().err()) {
            log(&format!("not trading: {why}"));
        }
        let reopening = Reopening {
            scale: session.scale,
            clock: clock.as_ref().copied().unwrap_or(Clock {
                start_slot: 0,
                reopen_slot: 0,
            }),
            cap: base_units(&session.scale, SignedLots::long(session.limits.cap)),
            rung,
            start_mid: None,
            target: 0.0,
            account: Account::default(),
            tape: Tape::new(session.authority),
            ready: clock.is_ok() && watched.is_ok(),
        };
        (reopening, sources)
    }

    /// Each step reads the market's newest signatures; the transactions and
    /// the traders it follows from them are this step's alone.
    fn resubscribe(&self, _: &Reopening, _: &Market, sources: &mut WeekendSources) {
        sources.transactions = Default::default();
        sources.traders = PhoenixSources::default();
    }

    /// Signatures, then the transactions it hasn't read, then, in the
    /// entry, the late positioners' trader accounts: up to three rounds.
    fn follow(
        &self,
        reopening: &Reopening,
        market: &Market,
        feeds: &WeekendFeeds,
        sources: &mut WeekendSources,
    ) -> bool {
        let Some(phoenix) = self.phoenix.get() else {
            return false;
        };
        let slot = market.clock.slot;
        if !(reopening.ready && reopening.reads_tape(slot)) {
            return false;
        }
        let Ok(listed) = feeds.signatures.value.as_ref() else {
            return false;
        };
        let unread = reopening.tape.unread(listed);
        if sources.transactions == Default::default() && !unread.is_empty() {
            for (place, info) in unread.iter().enumerate() {
                // At most SIGNATURES_PER_READ, the transactions' places.
                if sources
                    .transactions
                    .set(place, Some(info.signature))
                    .is_err()
                {
                    break;
                }
            }
            return true;
        }
        if reopening.clock.phase(slot) != Phase::Entry
            || sources.traders != PhoenixSources::default()
        {
            return false;
        }
        let Ok(tape) = reopening
            .tape
            .with(&unread, feeds.transactions.value.as_ref().ok())
        else {
            return false;
        };
        let late = tape.late(reopening.positioning_from(), ACCOUNTS_MAX);
        for (place, signer) in late.iter().enumerate() {
            let trader = trader_address(&phoenix.venue, &Pubkey::new_from_array(signer.0));
            // At most ACCOUNTS_MAX late signers, the feed's places.
            if sources.traders.set(place, Some(trader)).is_err() {
                break;
            }
        }
        !late.is_empty()
    }

    fn decide(
        &self,
        reopening: &Reopening,
        market: &Market,
        feeds: &WeekendFeeds,
        sheet: &mut Sheet,
    ) -> Reopening {
        let mut reopening = *reopening;
        if let (true, Some(phoenix)) = (reopening.ready, self.phoenix.get()) {
            // A read that fails skips the rest of the step, as it always has.
            if let Err(why) = reopening.step(phoenix, market, feeds, sheet) {
                log(&format!("slot {}: {why}", market.clock.slot));
            }
        }
        reopening
    }
}

impl Weekend {
    /// The arenas, the market's signatures and the venue, from the
    /// session's metadata.
    fn watch(&self, session: &Session, sources: &mut WeekendSources) -> Result<(), String> {
        let venue = PhoenixVenue::from_json(&session.metadata)?;
        let market = venue.market(&session.symbol)?.clone();
        sources.signatures = SignaturesSource {
            address: reopen::address(&market.market_pubkey)?,
        };
        watch_arenas(
            &venue,
            &mut sources.trader_index,
            &mut sources.trader_buffer,
        )?;
        // Set once, in the session's only init.
        let _ = self.phoenix.set(Phoenix { venue, market });
        Ok(())
    }
}

impl Reopening {
    /// Whether this step reads the tape: the reference does, until the hold.
    fn reads_tape(&self, slot: u64) -> bool {
        self.rung == Rung::Reference && self.clock.phase(slot) != Phase::Hold
    }

    /// The slot the positioners start trading at.
    fn positioning_from(&self) -> u64 {
        self.clock.reopen_slot.saturating_sub(POSITIONING_SLOTS)
    }

    fn step(
        &mut self,
        phoenix: &Phoenix,
        market: &Market,
        feeds: &WeekendFeeds,
        sheet: &mut Sheet,
    ) -> Result<(), String> {
        let scale = self.scale;
        let (Some(bid), Some(ask)) = (market.prices.best_bid, market.prices.best_ask) else {
            return Ok(());
        };
        let (bid, ask) = (scale.price(bid), scale.price(ask));
        assert!(bid > 0.0 && ask >= bid);
        let mid = 0.5 * (bid + ask);
        let start_mid = *self.start_mid.get_or_insert(mid);
        let held = base_units(&scale, market.account.position);
        if self
            .account
            .step(usd(&scale, market.prices.mark_precise), held)
        {
            trade_toward(sheet, &scale, held, 0.0, mid);
            return Ok(());
        }
        let slot = market.clock.slot;
        let phase = self.clock.phase(slot);
        let mut tape = self.tape;
        if self.reads_tape(slot) {
            let listed = feeds
                .signatures
                .value
                .as_ref()
                .map_err(|e| format!("the market's signatures: {e}"))?;
            let unread = tape.unread(listed);
            tape = tape.with(&unread, feeds.transactions.value.as_ref().ok())?;
            self.tape = tape;
        }
        if phase == Phase::Entry {
            let weekend_pct = (mid / start_mid - 1.0) * 100.0;
            let vote = match self.rung {
                Rung::Reference => self.positioners_vote(phoenix, feeds)?,
                Rung::Follow | Rung::Fade => 0.0,
            };
            self.target = self.decide_target(weekend_pct, vote);
        }
        assert!(self.target.abs() <= self.cap);
        trade_toward(sheet, &scale, held, self.target, mid);
        Ok(())
    }

    /// The late positioners' summed position: +1 net long, -1 net short, 0
    /// none.
    fn positioners_vote(&self, phoenix: &Phoenix, feeds: &WeekendFeeds) -> Result<f64, String> {
        let late = self.tape.late(self.positioning_from(), ACCOUNTS_MAX);
        if late.is_empty() {
            return Ok(0.0);
        }
        let authorities: Vec<(Pubkey, Pubkey)> = late
            .iter()
            .map(|signer| {
                let authority = Pubkey::new_from_array(signer.0);
                (authority, phoenix.venue.trader_account(&authority))
            })
            .collect();
        let net: f64 = read_positions(
            &phoenix.market,
            &authorities,
            &feeds.traders,
            &feeds.trader_index,
            &feeds.trader_buffer,
        )?
        .iter()
        .sum();
        log(&format!(
            "{} late positioners, net {net:+.2} SPCX",
            late.len()
        ));
        Ok(if net.abs() < FLOW_MIN {
            0.0
        } else {
            net.signum()
        })
    }

    /// The position into the reopen, for a weekend that moved the makers'
    /// price `weekend_pct` from where it started, and the positioners' vote.
    fn decide_target(&self, weekend_pct: f64, vote: f64) -> f64 {
        assert!(vote.abs() <= 1.0);
        let way = weekend_pct.signum();
        match self.rung {
            Rung::Reference => position_for(
                expected_gap_given_votes(
                    weekend_pct,
                    REOPEN_KEEP,
                    OPEN_RESIDUAL_SD_PCT,
                    vote,
                    FLOW_HIT_RATE,
                ),
                self.cap,
            ),
            Rung::Follow if weekend_pct.abs() >= RUNG_MOVE_MIN_PCT => way * self.cap,
            Rung::Fade if weekend_pct.abs() >= RUNG_MOVE_MIN_PCT => -way * self.cap,
            Rung::Follow | Rung::Fade => 0.0,
        }
    }
}

#[cfg(target_arch = "wasm32")]
mtx_kit::export!(Weekend);

#[cfg(test)]
mod tests {
    use super::*;

    fn bot(rung: Rung) -> Reopening {
        Reopening {
            scale: Scale::new(1_000.0, 100.0, 1_000_000.0).unwrap(),
            clock: Clock {
                start_slot: 0,
                reopen_slot: 600,
            },
            cap: 70.0,
            rung,
            start_mid: None,
            target: 0.0,
            account: Account::default(),
            tape: Tape::default(),
            ready: true,
        }
    }

    #[test]
    fn the_reference_fades_what_the_reopen_takes_back() {
        let reference = bot(Rung::Reference);
        // Up 1%, no positioners: the reopen is expected 0.22% lower, most
        // of a full short.
        assert!((reference.decide_target(1.0, 0.0) + 70.0 * 0.22 / 0.25).abs() < 1e-6);
        // Down 2%: a full long.
        assert_eq!(reference.decide_target(-2.0, 0.0), 70.0);
        // A quiet weekend: nothing worth the entry.
        assert_eq!(reference.decide_target(0.2, 0.0), 0.0);
        // The positioners buying a flat weekend: a long.
        assert!(reference.decide_target(0.0, 1.0) > 0.0);
        // Selling into a fade: a bigger short.
        assert!(reference.decide_target(0.5, -1.0) < reference.decide_target(0.5, 0.0));
    }

    #[test]
    fn the_rungs_follow_and_fade_at_the_cap() {
        assert_eq!(bot(Rung::Follow).decide_target(1.0, 0.0), 70.0);
        assert_eq!(bot(Rung::Fade).decide_target(1.0, 0.0), -70.0);
        assert_eq!(bot(Rung::Fade).decide_target(-0.1, 0.0), 0.0);
    }

    #[test]
    fn only_the_reference_reads_the_tape_and_not_in_the_hold() {
        assert!(bot(Rung::Reference).reads_tape(100));
        assert!(!bot(Rung::Reference).reads_tape(597));
        assert!(!bot(Rung::Follow).reads_tape(100));
    }
}
