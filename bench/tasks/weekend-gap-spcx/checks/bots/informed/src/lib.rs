//! The weekend-gap-spcx informed bot, scoring's 1: told the session's
//! latent state as `MTX_REGIME`, which names the wallets of the traders who
//! position into the reopen on information (`wallets.informed`, their
//! signing keys) and the process every session is drawn from (how much of
//! the weekend's move the reopen keeps and give or take what, how far ahead
//! the informed see and how often they are right). Never the session's own
//! draws: the weekend's move, the open, whether a wallet is right this time.
//!
//! What it does with it: the reference's prior (the reopen keeps about four
//! fifths of the weekend's move), and the informed wallets' trades, read on
//! chain every step from their positions, as anyone could who knew which
//! wallets to watch. Each wallet's net flow over the last stretch is a vote
//! on which way the reopen goes, right with the told hit rate; a wallet
//! still silent is evidence too, since it trades only while the gap it sees
//! is past its edge (told, with its view's noise and its pace). It weighs a
//! grid of gaps by the prior and every wallet's record, takes the
//! posterior's mean, and trades it with the reference's mechanics
//! (`reopen.rs`, the same file).

#[path = "../../../../reference/src/reopen.rs"]
pub mod reopen;

use mtx_kit::{
    Pubkey, decide::watch::phoenix::PerpPositions, log, prelude::*, serde_json, venue::PhoenixVenue,
};
use reopen::{
    ACCOUNTS_MAX, Account, Clock, MARKET, Phase, base_units, normal_cdf, position_for,
    trade_toward, usd,
};

/// The most informed wallets it watches: the family seats two.
const WALLETS_MAX: usize = 8;
const _: () = assert!(WALLETS_MAX <= ACCOUNTS_MAX);
/// A position change smaller than this, in SPCX, is no trade: under
/// Phoenix's lot (0.001 SPCX).
const FLOW_MIN: f64 = 0.0005;
/// The most accounts a trader index or active trader buffer spans, as the
/// runtime bounds them.
const ARENA_ACCOUNTS_MAX: usize = 16;
/// The most bytes of a trader account or an arena account a feed holds.
const ACCOUNT_BYTES_MAX: usize = RAW_BYTES_MAX;

/// Up to `N` Phoenix accounts, and where they are read from.
type PhoenixAccounts<const N: usize> = Accounts<RawAccount<ACCOUNT_BYTES_MAX>, N>;
type PhoenixSources<const N: usize> = AccountsSource<N>;

/// One informed wallet: its trader account, its position at the last read
/// and its net flow since it started.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Watched {
    trader: Address,
    position: Option<f64>,
    net_flow: f64,
}

impl Watched {
    /// The way its flow points: +1 buying, -1 selling, 0 none.
    fn vote(&self) -> f64 {
        if self.net_flow.abs() < FLOW_MIN {
            0.0
        } else {
            self.net_flow.signum()
        }
    }
}

mtx_kit::watches! {
    /// What it reads: the market, the informed wallets' trader accounts and
    /// the arenas their live positions are in.
    pub struct InformedWatch, sources InformedSources {
        perp: Perp,
        traders: PhoenixAccounts<WALLETS_MAX>,
        trader_index: PhoenixAccounts<ARENA_ACCOUNTS_MAX>,
        trader_buffer: PhoenixAccounts<ARENA_ACCOUNTS_MAX>,
    }
}

/// The strategy, told the session's latent state, and what it carries from
/// step to step.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Informed {
    scale: Scale,
    clock: Clock,
    cap: f64,
    process: Process,
    /// How positions on the market are read; `None` when the session didn't
    /// tell it what it needs, and it does nothing.
    positions: Option<PerpPositions>,
    watched: [Option<Watched>; WALLETS_MAX],
    start_mid: Option<f64>,
    target: f64,
    account: Account,
}

impl Strategy for Informed {
    type Watch = InformedWatch;

    fn start(&mut self, session: &Session) -> Result<InformedSources, Unresolved> {
        let spcx = session.perp(MARKET)?;
        *self = Informed {
            scale: spcx.scale,
            cap: base_units(&spcx.scale, Position::long(spcx.cap)),
            ..Informed::default()
        };
        // A session that doesn't tell it what it needs is one it sits out,
        // watching the market alone.
        match self.told(session, spcx) {
            Ok(sources) => Ok(sources),
            Err(why) => {
                self.positions = None;
                log(&format!("not trading: {why}"));
                Ok(no_sources(spcx.id))
            }
        }
    }

    fn step(&mut self, now: &Now, watched: &InformedWatch, intents: &mut Intents) {
        // The task's market comes with the host's step: it is always read.
        let Ok(perp) = watched.perp.value.as_ref() else {
            return;
        };
        if let Some(positions) = self.positions {
            // A read that fails skips the rest of the step, as it always has.
            if let Err(why) = self.trade(positions, now.slot, perp, watched, intents) {
                log(&format!("slot {}: {why}", now.slot));
            }
        }
    }

    fn holds(&self) -> bool {
        self.cap >= 0.0 && self.target.abs() <= self.cap && self.account.holds()
    }
}

impl Informed {
    /// Who to watch, the reopen and the market, from what the session told,
    /// and where their accounts are.
    fn told(
        &mut self,
        session: &Session,
        spcx: Listed<'_, PerpId>,
    ) -> Result<InformedSources, String> {
        let regime = session
            .var("MTX_REGIME")
            .ok_or("the informed bot runs told the session's latent state (MTX_REGIME)")?;
        let told = Told::from_regime(regime)?;
        let venue = PhoenixVenue::from_json(&session.metadata)?;
        for (place, authority) in told.wallets.iter().enumerate() {
            self.watched[place] = Some(Watched {
                trader: Address(venue.trader_account(authority).to_bytes()),
                position: None,
                net_flow: 0.0,
            });
        }
        let mut sources = no_sources(spcx.id);
        sources_of(self, session, &mut sources)?;
        self.clock = Clock::from_session(session)?;
        self.process = told.process();
        self.positions =
            Some(PerpPositions::of(&session.metadata, &spcx.symbol).map_err(|e| e.to_string())?);
        log(&format!(
            "watching {} informed wallets, right {:.0}% of the time",
            told.wallets.len(),
            told.hit_rate * 100.0
        ));
        Ok(sources)
    }
}

/// The market, and no account yet.
fn no_sources(spcx: PerpId) -> InformedSources {
    InformedSources {
        perp: spcx,
        traders: PhoenixSources::default(),
        trader_index: PhoenixSources::default(),
        trader_buffer: PhoenixSources::default(),
    }
}

/// Where the watched wallets' trader accounts are, and the arenas their live
/// positions are in, from the session's metadata.
fn sources_of(
    informed: &Informed,
    session: &Session,
    sources: &mut InformedSources,
) -> Result<(), String> {
    for (place, watched) in informed.watched.iter().enumerate() {
        if let Some(watched) = watched {
            sources
                .traders
                .set(place, Some(watched.trader))
                .map_err(|e| e.to_string())?;
        }
    }
    let venue = PhoenixVenue::from_json(&session.metadata)?;
    let keys = &venue.exchange().keys;
    set_all(&mut sources.trader_index, &keys.global_trader_index)?;
    set_all(&mut sources.trader_buffer, &keys.active_trader_buffer)?;
    Ok(())
}

/// Point a source at every account `keys` names, in order.
fn set_all<const N: usize>(source: &mut PhoenixSources<N>, keys: &[String]) -> Result<(), String> {
    if keys.len() > N {
        return Err("the trader arenas span more accounts than the bot reads".into());
    }
    for (place, key) in keys.iter().enumerate() {
        let address = Address::from_base58(key).map_err(|e| format!("{key}: {e}"))?;
        source
            .set(place, Some(address))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Every account a feed read, by place: `None` for one that doesn't exist.
fn accounts<const N: usize>(
    reading: &Reading<PhoenixAccounts<N>>,
) -> Result<Vec<Option<&[u8]>>, String> {
    let accounts = reading.value.as_ref().map_err(|e| e.to_string())?;
    accounts
        .iter()
        .map(|(_, account)| match account {
            Ok(account) => Ok(Some(account.data())),
            Err(FeedError::Missing) => Ok(None),
            Err(why) => Err(why.to_string()),
        })
        .collect()
}

impl Informed {
    fn trade(
        &mut self,
        positions: PerpPositions,
        slot: u64,
        perp: &Perp,
        watched: &InformedWatch,
        intents: &mut Intents,
    ) -> Result<(), String> {
        let scale = self.scale;
        let (Some(bid), Some(ask)) = (perp.best_bid, perp.best_ask) else {
            return Ok(());
        };
        let (bid, ask) = (scale.price(bid), scale.price(ask));
        assert!(bid > 0.0 && ask >= bid);
        let mid = 0.5 * (bid + ask);
        let start_mid = *self.start_mid.get_or_insert(mid);
        let held = base_units(&scale, perp.position);
        if self.account.step(usd(&scale, perp.mark_fine), held) {
            trade_toward(intents, perp, &scale, held, 0.0, mid);
            return Ok(());
        }
        let phase = self.clock.phase(slot);
        if phase != Phase::Hold {
            self.read(positions, watched)?;
        }
        if phase == Phase::Entry {
            let votes: Vec<f64> = self.watched.iter().flatten().map(Watched::vote).collect();
            let weekend_pct = (mid / start_mid - 1.0) * 100.0;
            let stretch_from = self.clock.reopen_slot as f64 - self.process.horizon_slots;
            let elapsed = (slot as f64 - stretch_from).max(0.0);
            let expected = self.process.expected_gap_pct(weekend_pct, &votes, elapsed);
            self.target = position_for(expected, self.cap);
        }
        assert!(self.target.abs() <= self.cap);
        trade_toward(intents, perp, &scale, held, self.target, mid);
        Ok(())
    }

    /// Read every watched wallet's position, and add what it traded since
    /// the last read to its net flow.
    fn read(&mut self, positions: PerpPositions, feeds: &InformedWatch) -> Result<(), String> {
        let traders = accounts(&feeds.traders)?;
        let index: Vec<&[u8]> = arena(&feeds.trader_index)?;
        let buffer: Vec<&[u8]> = arena(&feeds.trader_buffer)?;
        let asked: Vec<(Address, Option<&[u8]>)> = self
            .watched
            .iter()
            .flatten()
            .zip(traders.iter().copied().chain(std::iter::repeat(None)))
            .map(|(watched, account)| (watched.trader, account))
            .collect();
        let read = positions
            .read(&asked, &index, &buffer)
            .map_err(|e| e.to_string())?;
        for (watched, position) in self.watched.iter_mut().flatten().zip(read) {
            // Not onboarded yet: it holds nothing.
            let position = position.map_or(0.0, |p| base_units(&self.scale, p.size));
            if let Some(last) = watched.position {
                watched.net_flow += position - last;
            }
            watched.position = Some(position);
        }
        Ok(())
    }
}

/// An arena's accounts, every one of which must exist.
fn arena<const N: usize>(reading: &Reading<PhoenixAccounts<N>>) -> Result<Vec<&[u8]>, String> {
    accounts(reading)?
        .into_iter()
        .map(|account| account.ok_or_else(|| "a trader arena account is missing".to_string()))
        .collect()
}

/// What the latent state tells: the informed wallets, as the session
/// resolved its roster, how often they are right, and the reopen's process.
#[derive(Debug, PartialEq)]
struct Told {
    wallets: Vec<Pubkey>,
    hit_rate: f64,
    reopen_keep: f64,
    open_residual_sd_pct: f64,
    /// When an informed wallet trades at all: from `horizon_slots` before
    /// the reopen, while the gap it sees (off by a normal `view_noise_bps`)
    /// is past `edge_bps`, about `orders_per_wallet` orders over the stretch.
    horizon_slots: f64,
    edge_bps: f64,
    view_noise_bps: f64,
    orders_per_wallet: f64,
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
        let number = |field: &str| {
            latent[field]
                .as_f64()
                .filter(|v| v.is_finite() && *v > 0.0)
                .ok_or(format!("MTX_REGIME has no `{field}`"))
        };
        let hit_rate = number("hit_rate")?;
        if !(0.5..1.0).contains(&hit_rate) {
            return Err(format!("a hit rate of {hit_rate}: 0.5 to under 1"));
        }
        Ok(Self {
            wallets,
            hit_rate,
            reopen_keep: number("reopen_keep")?,
            open_residual_sd_pct: number("open_residual_sd_pct")?,
            horizon_slots: number("horizon_slots")?,
            edge_bps: number("edge_bps")?,
            view_noise_bps: number("view_noise_bps")?,
            orders_per_wallet: number("orders_per_wallet")?,
        })
    }

    /// The process it is told, without the wallets: what the state keeps.
    fn process(&self) -> Process {
        Process {
            hit_rate: self.hit_rate,
            reopen_keep: self.reopen_keep,
            open_residual_sd_pct: self.open_residual_sd_pct,
            horizon_slots: self.horizon_slots,
            edge_bps: self.edge_bps,
            view_noise_bps: self.view_noise_bps,
            orders_per_wallet: self.orders_per_wallet,
        }
    }

    /// The gap it expects: [`Process::expected_gap_pct`].
    #[cfg(test)]
    fn expected_gap_pct(&self, weekend_pct: f64, votes: &[f64], elapsed_slots: f64) -> f64 {
        self.process()
            .expected_gap_pct(weekend_pct, votes, elapsed_slots)
    }
}

/// How the informed wallets trade, and the reopen's process.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Process {
    hit_rate: f64,
    reopen_keep: f64,
    open_residual_sd_pct: f64,
    horizon_slots: f64,
    edge_bps: f64,
    view_noise_bps: f64,
    orders_per_wallet: f64,
}

impl Process {
    /// The gap it expects, in percent: the posterior mean over a grid of
    /// gaps, from the reopen's prior (normal, around `(keep - 1) × weekend`,
    /// give or take the residual) and each informed wallet's record so far
    /// (`votes`: +1 bought, -1 sold, 0 silent), `elapsed_slots` into its
    /// stretch. A wallet trades only while the gap it sees is past its edge,
    /// so silence is evidence too: of a gap too small to trade, or of no
    /// order drawn yet.
    fn expected_gap_pct(&self, weekend_pct: f64, votes: &[f64], elapsed_slots: f64) -> f64 {
        assert!(votes.len() <= WALLETS_MAX && elapsed_slots >= 0.0);
        let mean = (self.reopen_keep - 1.0) * weekend_pct;
        let sd = self.open_residual_sd_pct;
        let elapsed = elapsed_slots.min(self.horizon_slots);
        let none_drawn = (-self.orders_per_wallet * elapsed / self.horizon_slots).exp();
        let (mut weight_sum, mut gap_sum) = (0.0_f64, 0.0_f64);
        for k in 0..=GRID_POINTS {
            let z = -GRID_SDS + 2.0 * GRID_SDS * k as f64 / GRID_POINTS as f64;
            let gap_pct = mean + sd * z;
            let mut weight = (-0.5 * z * z).exp();
            let gap_bps = gap_pct * 100.0;
            let up = normal_cdf((gap_bps - self.edge_bps) / self.view_noise_bps);
            let down = normal_cdf((-gap_bps - self.edge_bps) / self.view_noise_bps);
            for vote in votes {
                weight *= if *vote > 0.0 {
                    (1.0 - none_drawn) * (up * self.hit_rate + down * (1.0 - self.hit_rate))
                } else if *vote < 0.0 {
                    (1.0 - none_drawn) * (down * self.hit_rate + up * (1.0 - self.hit_rate))
                } else {
                    (1.0 - up - down) + (up + down) * none_drawn
                };
            }
            weight_sum += weight;
            gap_sum += weight * gap_pct;
        }
        assert!(weight_sum > 0.0);
        let expected = gap_sum / weight_sum;
        assert!(expected.is_finite());
        expected
    }
}

/// The posterior's grid: this many intervals over this many standard
/// deviations of the prior either side.
const GRID_POINTS: u32 = 240;
const GRID_SDS: f64 = 6.0;

#[cfg(target_arch = "wasm32")]
mtx_kit::export!(Informed);

#[cfg(test)]
mod tests {
    use reopen::expected_gap_pct;

    use super::*;

    fn told() -> Told {
        Told {
            wallets: vec![Pubkey::new_unique()],
            hit_rate: 0.8,
            reopen_keep: 0.78,
            open_residual_sd_pct: 0.5,
            horizon_slots: 40.0,
            edge_bps: 10.0,
            view_noise_bps: 10.0,
            orders_per_wallet: 3.0,
        }
    }

    #[test]
    fn the_regime_names_the_informed_wallets_and_the_process() {
        let key = Pubkey::new_unique();
        let parsed = Told::from_regime(&format!(
            r#"{{"wallets": {{"informed": ["{key}"]}}, "hit_rate": 0.8, "reopen_keep": 0.78,
                "open_residual_sd_pct": 0.5, "horizon_slots": 40,
                "edge_bps": 10.0, "view_noise_bps": 10.0, "orders_per_wallet": 3.0}}"#
        ))
        .unwrap();
        assert_eq!(parsed.wallets, vec![key]);
        assert_eq!(parsed.hit_rate, 0.8);
        assert!(Told::from_regime("{}").is_err());
        assert!(
            Told::from_regime(&format!(
                r#"{{"wallets": {{"informed": ["{key}"]}}, "hit_rate": 1.0, "reopen_keep": 0.78, "open_residual_sd_pct": 0.5}}"#
            ))
            .is_err()
        );
    }

    #[test]
    fn with_no_record_yet_it_expects_what_the_reference_does() {
        let told = told();
        for weekend in [-2.0, -0.5, 0.3, 1.0, 2.5] {
            // Before the stretch, no wallet has had a chance to trade.
            let expected = told.expected_gap_pct(weekend, &[0.0, 0.0], 0.0);
            assert!(
                (expected - expected_gap_pct(weekend)).abs() < 1e-3,
                "{weekend}"
            );
        }
    }

    #[test]
    fn votes_move_the_expected_gap_their_way() {
        let told = told();
        let prior = told.expected_gap_pct(1.0, &[0.0, 0.0], 0.0);
        assert!(prior < 0.0);
        assert!(told.expected_gap_pct(1.0, &[1.0, 1.0], 32.0) > 0.0);
        assert!(told.expected_gap_pct(1.0, &[-1.0, -1.0], 32.0) < prior);
        assert!(told.expected_gap_pct(1.0, &[1.0, 0.0], 32.0) > prior);
    }

    /// Both informed wallets silent most of the way through their stretch:
    /// the gap is most likely under their edge, so it expects little.
    #[test]
    fn silence_late_in_the_stretch_says_the_gap_is_small() {
        let told = told();
        let prior = told.expected_gap_pct(2.0, &[0.0, 0.0], 0.0);
        let silent = told.expected_gap_pct(2.0, &[0.0, 0.0], 32.0);
        assert!(prior < -0.4, "{prior}");
        assert!(silent.abs() < 0.15, "{silent}");
    }
}
