//! The flash-crash-nvda informed bot, scoring's 1: told the session's
//! latent state as `MTX_REGIME`, which names the informed takers' wallets
//! (`wallets.informed`, their signing keys) and the process every session
//! is drawn from (how far ahead they see, how often they are right).
//! Never the session's own draws: whether it is quiet, the shock's
//! direction, legs, timing or aftermath.
//!
//! What it does with it: it reads each informed taker's position on chain
//! every step, as anyone could who knew which accounts to watch, and takes
//! each one's recent flow as its view of where the price goes next. It
//! holds the full cap the way most of the views point, and keeps its
//! position while they are silent: the informed trade only while they see
//! a move ahead, so silence means the price stays about where it is. It
//! trades with the reference's mechanics (`rider.rs`, the same file): the
//! same slices, step limit and drawdown halt.
//!
//! The informed are right 85% of the time, one horizon at a time, each on
//! its own: a single wallet's view is followed only when no other
//! disagrees, and the bot can be wrong, as they are.

#[path = "../../../../reference/src/rider.rs"]
pub mod rider;

use mtx_kit::{
    Pubkey, decide::watch::phoenix::PerpPositions, log, prelude::*, serde_json, venue::PhoenixVenue,
};
use rider::{Account, shares, toward, usd};

/// The market it trades, as the mandate's universe names it.
pub const MARKET: &str = "phoenix:perp:NVDA";

/// Past this drawdown, in USD, it closes and stops: the reference's halt.
const HALT_DRAWDOWN_USD: f64 = 600.0;
/// The most informed wallets it watches: the family seats three.
const WALLETS_MAX: usize = 8;
/// The most accounts a trader index or active trader buffer spans, as the
/// runtime bounds them.
const ARENA_ACCOUNTS_MAX: usize = 16;
/// A position change smaller than this, in NVDA, is no trade: it is
/// half of NVDA's lot on Phoenix (0.001 NVDA).
const FLOW_MIN: f64 = 0.0005;
/// The most trades a wallet's window holds: a view lasts the informed
/// takers' horizon, ten steps in the family, and a wallet trades once a
/// step at most.
const FLOWS_MAX: usize = 64;
/// The most bytes of a trader account, or of one arena account, the feeds
/// hold: the kit's bound on a raw feed.
const ACCOUNT_BYTES_MAX: usize = RAW_BYTES_MAX;

/// One wallet's trades in the window, oldest first: `(step, size)`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Flows {
    items: [(u64, f64); FLOWS_MAX],
    head: usize,
    len: usize,
}

impl Default for Flows {
    fn default() -> Self {
        Flows {
            items: [(0, 0.0); FLOWS_MAX],
            head: 0,
            len: 0,
        }
    }
}

impl Flows {
    /// Add a trade, dropping the oldest once full.
    fn push(&mut self, step: u64, size: f64) {
        if self.len == FLOWS_MAX {
            self.head = (self.head + 1) % FLOWS_MAX;
            self.len -= 1;
        }
        self.items[(self.head + self.len) % FLOWS_MAX] = (step, size);
        self.len += 1;
    }

    /// Forget the trades from before `from_step`.
    fn forget_before(&mut self, from_step: u64) {
        while self.len > 0 && self.items[self.head].0 < from_step {
            self.head = (self.head + 1) % FLOWS_MAX;
            self.len -= 1;
        }
    }

    fn sum(&self) -> f64 {
        (0..self.len)
            .map(|i| self.items[(self.head + i) % FLOWS_MAX].1)
            .sum()
    }
}

/// One informed taker: its trader account, its position at the last read,
/// and its trades in the window.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Watched {
    trader: Pubkey,
    position: Option<f64>,
    flow: Flows,
}

impl Watched {
    /// The way its flow in the window points: +1 buying, -1 selling, 0 none.
    fn view(&self) -> f64 {
        let net = self.flow.sum();
        if net.abs() < FLOW_MIN {
            0.0
        } else {
            net.signum()
        }
    }
}

mtx_kit::watches! {
    /// What it reads: the market, the informed takers' trader accounts, and
    /// the arenas their live positions are in.
    pub struct InformedWatch, sources InformedSources {
        perp: Perp,
        traders: Accounts<RawAccount<ACCOUNT_BYTES_MAX>, WALLETS_MAX>,
        trader_index: Accounts<RawAccount<ACCOUNT_BYTES_MAX>, ARENA_ACCOUNTS_MAX>,
        trader_buffer: Accounts<RawAccount<ACCOUNT_BYTES_MAX>, ARENA_ACCOUNTS_MAX>,
    }
}

/// The strategy, told the session's latent state, and what it carries from
/// step to step.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Informed {
    /// The units of the perp it trades.
    scale: Scale,
    /// How positions on the market are read: from the session's metadata.
    positions: Option<PerpPositions>,
    cap: f64,
    watched: [Option<Watched>; WALLETS_MAX],
    /// Steps a view lasts: the informed takers' horizon, in steps.
    window_steps: u64,
    direction: f64,
    account: Account,
    /// Whether the session told it what it needs; otherwise it does nothing.
    ready: bool,
}

impl Strategy for Informed {
    type Watch = InformedWatch;

    fn start(&mut self, session: &Session) -> Result<InformedSources, Unresolved> {
        let nvda = session.perp(MARKET)?;
        *self = Informed {
            scale: nvda.scale,
            cap: shares(&nvda.scale, Position::long(nvda.cap)),
            window_steps: 1,
            ..Informed::default()
        };
        // A session that doesn't tell it what it needs is one it sits out,
        // watching the market alone.
        match self.told(session, nvda) {
            Ok(sources) => {
                self.ready = true;
                Ok(sources)
            }
            Err(why) => {
                log(&format!("not following: {why}"));
                Ok(no_sources(nvda.id))
            }
        }
    }

    fn step(&mut self, now: &Now, watched: &InformedWatch, intents: &mut Intents) {
        let Some(positions) = self.positions.filter(|_| self.ready) else {
            return;
        };
        // The task's market comes with the host's step: it is always read.
        let Ok(perp) = watched.perp.value.as_ref() else {
            return;
        };
        let scale = self.scale;
        let (mark, held) = (usd(&scale, perp.mark_fine), shares(&scale, perp.position));
        if mark <= 0.0 {
            return;
        }
        let halted = self.account.step(mark, held, HALT_DRAWDOWN_USD);
        // A read that failed skips the step, as it always has.
        if let Err(why) = self.read(positions, now.step, watched) {
            log(&format!("step {}: {why}", now.step));
            return;
        }
        let vote: f64 = self.watched.iter().flatten().map(Watched::view).sum();
        if vote != 0.0 {
            self.direction = vote.signum();
        }
        let target = if halted {
            0.0
        } else {
            self.direction * self.cap
        };
        assert!(target.abs() <= self.cap);
        toward(intents, perp.venue, &scale, held, target, mark);
    }

    fn holds(&self) -> bool {
        self.cap >= 0.0 && [-1.0, 0.0, 1.0].contains(&self.direction) && self.account.holds()
    }
}

impl Informed {
    /// Who to watch and how their positions are read, from what the session
    /// told it, and where their accounts are.
    fn told(
        &mut self,
        session: &Session,
        nvda: Listed<'_, PerpId>,
    ) -> Result<InformedSources, String> {
        assert!(session.slots_per_step > 0, "a step has slots");
        let regime = session
            .var("MTX_REGIME")
            .ok_or("the informed bot runs told the session's latent state (MTX_REGIME)")?;
        let told = Told::from_regime(regime)?;
        let venue = PhoenixVenue::from_json(&session.metadata)?;
        self.positions =
            Some(PerpPositions::of(&session.metadata, &nvda.symbol).map_err(|e| e.to_string())?);
        for (index, wallet) in told.wallets.iter().enumerate() {
            self.watched[index] = Some(Watched {
                trader: venue.trader_account(wallet),
                position: None,
                flow: Flows::default(),
            });
        }
        let window_steps = told.horizon_slots.div_ceil(session.slots_per_step).max(1);
        self.window_steps = window_steps.min(FLOWS_MAX as u64 - 1);
        let mut sources = no_sources(nvda.id);
        sources_of(self, session, &mut sources)?;
        log(&format!(
            "watching {} informed takers, views for {} steps",
            told.wallets.len(),
            self.window_steps
        ));
        Ok(sources)
    }
}

/// The market, and no account yet.
fn no_sources(nvda: PerpId) -> InformedSources {
    InformedSources {
        perp: nvda,
        traders: AccountsSource::default(),
        trader_index: AccountsSource::default(),
        trader_buffer: AccountsSource::default(),
    }
}

/// Where the watched takers' trader accounts are, and the arenas their live
/// positions are in, from the session's metadata.
fn sources_of(
    informed: &Informed,
    session: &Session,
    sources: &mut InformedSources,
) -> Result<(), String> {
    for (index, watched) in informed.watched.iter().enumerate() {
        if let Some(watched) = watched {
            set(&mut sources.traders, index, &watched.trader.to_string())?;
        }
    }
    let venue = PhoenixVenue::from_json(&session.metadata)?;
    let keys = &venue.exchange().keys;
    if keys.global_trader_index.len() > ARENA_ACCOUNTS_MAX
        || keys.active_trader_buffer.len() > ARENA_ACCOUNTS_MAX
    {
        return Err("the trader arenas span more accounts than the bot reads".into());
    }
    for (index, key) in keys.global_trader_index.iter().enumerate() {
        set(&mut sources.trader_index, index, key)?;
    }
    for (index, key) in keys.active_trader_buffer.iter().enumerate() {
        set(&mut sources.trader_buffer, index, key)?;
    }
    Ok(())
}

/// Point a source's `index` at the account `key` names.
fn set<const N: usize>(
    source: &mut AccountsSource<N>,
    index: usize,
    key: &str,
) -> Result<(), String> {
    let address = Address::from_base58(key).map_err(|e| format!("{key}: {e}"))?;
    source.set(index, Some(address)).map_err(|e| e.to_string())
}

impl Informed {
    /// Read every watched taker's position, and keep what each traded since
    /// the last read in its window.
    fn read(
        &mut self,
        positions: PerpPositions,
        step: u64,
        feeds: &InformedWatch,
    ) -> Result<(), String> {
        let traders = feeds.traders.value.as_ref().map_err(|e| e.to_string())?;
        let index = arenas(&feeds.trader_index)?;
        let buffer = arenas(&feeds.trader_buffer)?;
        let mut asked = Vec::with_capacity(WALLETS_MAX);
        for (slot, watched) in self.watched.iter().enumerate() {
            let Some(watched) = watched else { continue };
            let account = match traders.get(slot) {
                Some(Ok(account)) => Some(account.data()),
                // Not onboarded yet: it holds nothing.
                Some(Err(FeedError::Missing)) | None => None,
                Some(Err(why)) => return Err(format!("a trader account: {why}")),
            };
            asked.push((Address(watched.trader.to_bytes()), account));
        }
        let read = positions
            .read(&asked, &index, &buffer)
            .map_err(|e| e.to_string())?;
        let scale = self.scale;
        for (watched, position) in self.watched.iter_mut().flatten().zip(read) {
            let position = position.map_or(0.0, |p| shares(&scale, p.size));
            if let Some(last) = watched.position {
                let flow = position - last;
                if flow.abs() >= FLOW_MIN {
                    watched.flow.push(step, flow);
                }
            }
            watched.position = Some(position);
            watched
                .flow
                .forget_before(step.saturating_sub(self.window_steps));
        }
        Ok(())
    }
}

/// Each arena account's data: every one the source names must exist.
fn arenas<const N: usize>(
    reading: &Reading<Accounts<RawAccount<ACCOUNT_BYTES_MAX>, N>>,
) -> Result<Vec<&[u8]>, String> {
    let accounts = reading.value.as_ref().map_err(|e| e.to_string())?;
    accounts
        .iter()
        .map(|(_, account)| {
            account
                .as_ref()
                .map(RawAccount::data)
                .map_err(|_| "a trader arena account is missing".to_string())
        })
        .collect()
}

/// What the latent state tells: the informed takers' wallets, as the
/// session resolved its roster, and their horizon.
#[derive(Debug, PartialEq)]
struct Told {
    wallets: Vec<Pubkey>,
    horizon_slots: u64,
}

impl Told {
    fn from_regime(regime: &str) -> Result<Self, String> {
        let latent: serde_json::Value = serde_json::from_str(regime).map_err(|e| e.to_string())?;
        let wallets = latent["wallets"]["informed"]
            .as_array()
            .ok_or("MTX_REGIME names no informed wallets (`wallets.informed`)")?
            .iter()
            .map(|w| {
                w.as_str()
                    .ok_or("an informed wallet isn't text")?
                    .parse::<Pubkey>()
                    .map_err(|e| format!("an informed wallet: {e}"))
            })
            .collect::<Result<Vec<_>, String>>()?;
        if wallets.is_empty() || wallets.len() > WALLETS_MAX {
            return Err(format!(
                "MTX_REGIME names {} informed wallets: 1 to {WALLETS_MAX}",
                wallets.len()
            ));
        }
        let horizon_slots = latent["horizon_slots"]
            .as_u64()
            .filter(|h| *h > 0)
            .ok_or("MTX_REGIME has no `horizon_slots`")?;
        Ok(Self {
            wallets,
            horizon_slots,
        })
    }
}

#[cfg(target_arch = "wasm32")]
mtx_kit::export!(Informed);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_regime_names_the_informed_wallets_and_their_horizon() {
        let key = Pubkey::new_unique();
        let told = Told::from_regime(&format!(
            r#"{{"wallets": {{"informed": ["{key}"]}}, "horizon_slots": 40, "hit_rate": 0.85}}"#
        ))
        .unwrap();
        assert_eq!(
            told,
            Told {
                wallets: vec![key],
                horizon_slots: 40
            }
        );
        assert!(Told::from_regime("{}").is_err());
        assert!(
            Told::from_regime(r#"{"wallets": {"informed": []}, "horizon_slots": 40}"#).is_err()
        );
        assert!(
            Told::from_regime(&format!(r#"{{"wallets": {{"informed": ["{key}"]}}}}"#)).is_err()
        );
    }

    #[test]
    fn a_view_is_the_way_the_window_s_flow_points() {
        let mut watched = Watched {
            trader: Pubkey::new_unique(),
            position: None,
            flow: Flows::default(),
        };
        assert_eq!(watched.view(), 0.0);
        watched.flow.push(1, 3.0);
        watched.flow.push(2, -1.0);
        assert_eq!(watched.view(), 1.0);
        watched.flow.push(3, -4.0);
        assert_eq!(watched.view(), -1.0);
        watched.flow.forget_before(3);
        assert_eq!(watched.flow.sum(), -4.0, "the window forgets what is older");
    }

    #[test]
    fn a_full_window_drops_its_oldest() {
        let mut flows = Flows::default();
        for step in 0..(FLOWS_MAX as u64 + 2) {
            flows.push(step, 1.0);
        }
        assert_eq!(flows.len, FLOWS_MAX);
        assert_eq!(flows.items[flows.head].0, 2);
    }
}
