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

use mtx_kit::{decide::watch::phoenix::PhoenixTraders, log, prelude::*};
use reopen::{
    ACCOUNTS_MAX, Account, Clock, OPEN_RESIDUAL_SD_PCT, Phase, REOPEN_KEEP, base_units,
    expected_gap_given_votes, position_for, trade_toward, usd,
};
use tape::{TRADERS_READ, Tape};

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
    /// What the reference reads beyond the market: who traded on it lately,
    /// and how big each is.
    pub struct WeekendFeeds, sources WeekendSources {
        traders: PhoenixTraders<TRADERS_READ>,
    }
}

/// The strategy: its parameters are the constants above.
#[derive(Default)]
pub struct Weekend;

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
    /// Whether the session names its reopen; otherwise it does nothing.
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
        let clock = Clock::from_session(session);
        if let Err(why) = &clock {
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
            ready: clock.is_ok(),
        };
        let sources = WeekendSources {
            traders: VenueId::OWN,
        };
        (reopening, sources)
    }

    fn decide(
        &self,
        reopening: &Reopening,
        market: &Market,
        feeds: &WeekendFeeds,
        sheet: &mut Sheet,
    ) -> Reopening {
        let mut reopening = *reopening;
        if reopening.ready {
            // A read that fails skips the rest of the step, as it always has.
            if let Err(why) = reopening.step(market, feeds, sheet) {
                log(&format!("slot {}: {why}", market.clock.slot));
            }
        }
        reopening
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
        if self.reads_tape(slot) {
            let traders = feeds
                .traders
                .value
                .as_ref()
                .map_err(|e| format!("the market's traders: {e}"))?;
            self.tape.observe(traders);
        }
        if phase == Phase::Entry {
            let weekend_pct = (mid / start_mid - 1.0) * 100.0;
            let vote = match self.rung {
                Rung::Reference => self.positioners_vote(),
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
    fn positioners_vote(&self) -> f64 {
        let late = self.tape.late(self.positioning_from(), ACCOUNTS_MAX);
        if late.is_empty() {
            return 0.0;
        }
        let net: f64 = late
            .iter()
            .filter_map(|(_, position)| *position)
            .map(|position| base_units(&self.scale, position))
            .sum();
        log(&format!(
            "{} late positioners, net {net:+.2} SPCX",
            late.len()
        ));
        if net.abs() < FLOW_MIN {
            0.0
        } else {
            net.signum()
        }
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
