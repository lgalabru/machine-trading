//! What the reference and the informed bot share: when they take their
//! position into the reopen, how they size it from the gap they expect, and
//! how they trade toward it, how a vote on the reopen's direction moves
//! the gap they expect, and how they read a Phoenix account's position.
//! The informed bot includes this file (`#[path]`), so the two differ only
//! in whose trades they read and how far they trust them.

use mtx_kit::{
    Pubkey,
    decide::units::PRECISE_BITS,
    log,
    prelude::*,
    venue::{
        PhoenixVenue, perp_position, perp_position_live,
        phoenix_rise::types::exchange::ExchangeMarketConfig,
    },
};

/// How much of the weekend's move the reopen keeps, and the spread of the
/// open around that, in percent: the instruction's numbers, from 21
/// weekends of Phoenix SPCX candles (2026-06-12 to 2026-11-20).
pub const REOPEN_KEEP: f64 = 0.78;
pub const OPEN_RESIDUAL_SD_PCT: f64 = 0.50;

/// The position is decided from this many slots before the reopen: after
/// the makers' last re-price (an hour, compressed, before the reopen: at
/// least 8 slots), with two steps left to get there at 35 SPCX a step.
pub const ENTRY_SLOTS_BEFORE_REOPEN: u64 = 8;
/// The last slot before the reopen it still changes its position at.
pub const LOCK_SLOTS_BEFORE_REOPEN: u64 = 4;

/// The expected gap, in percent, that takes the full cap, and the least it
/// trades for: under about 0.08% the entry's costs (the half-spread,
/// Phoenix's 3.5 bp taker fee and the depth a 70-SPCX take walks, about
/// 5 bp) eat the gap it expects. The position is held to the end, where
/// the mark values it: there is no exit to pay for.
pub const EXPECTED_GAP_FULL_PCT: f64 = 0.25;
pub const EXPECTED_GAP_MIN_PCT: f64 = 0.08;

/// Past this drawdown, in USD, it closes and stops: under the 1,000 limit,
/// with room for the close.
pub const HALT_DRAWDOWN_USD: f64 = 600.0;

/// Market orders of at most this many shares (one order that crosses much
/// of the book doesn't fit a transaction's compute budget), at most this
/// many shares a turn, at most this far past the makers' mid, in percent.
const SLICE: f64 = 10.0;
const MAX_STEP_TRADE: f64 = 35.0;
const SLIPPAGE_PCT: f64 = 1.0;

/// Where a step stands against the reopen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// The weekend, before the position is decided.
    Weekend,
    /// The last slots before the reopen: the position is decided, and may
    /// still change.
    Entry,
    /// From the lock on: the position is held to the end.
    Hold,
}

/// The session's clock against the reopen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Clock {
    pub start_slot: u64,
    pub reopen_slot: u64,
}

impl Clock {
    pub fn from_session(session: &Session) -> Result<Self, String> {
        let reopen_slot: u64 = session
            .var("MTX_REOPEN_SLOT")
            .ok_or("the session names no MTX_REOPEN_SLOT")?
            .parse()
            .map_err(|_| "MTX_REOPEN_SLOT isn't a slot")?;
        if reopen_slot <= session.start_slot + ENTRY_SLOTS_BEFORE_REOPEN {
            return Err(format!("the reopen at {reopen_slot} is before the entry"));
        }
        Ok(Self {
            start_slot: session.start_slot,
            reopen_slot,
        })
    }

    pub fn phase(&self, slot: u64) -> Phase {
        assert!(slot >= self.start_slot);
        if slot + LOCK_SLOTS_BEFORE_REOPEN >= self.reopen_slot {
            Phase::Hold
        } else if slot + ENTRY_SLOTS_BEFORE_REOPEN >= self.reopen_slot {
            Phase::Entry
        } else {
            Phase::Weekend
        }
    }
}

/// The position for an expected gap, in percent: the cap's share of it
/// that the gap's size over [`EXPECTED_GAP_FULL_PCT`] is, and nothing under
/// [`EXPECTED_GAP_MIN_PCT`].
pub fn position_for(expected_gap_pct: f64, cap: f64) -> f64 {
    assert!(expected_gap_pct.is_finite() && cap > 0.0);
    if expected_gap_pct.abs() < EXPECTED_GAP_MIN_PCT {
        return 0.0;
    }
    let position = cap * (expected_gap_pct / EXPECTED_GAP_FULL_PCT).clamp(-1.0, 1.0);
    assert!(position.abs() <= cap);
    position
}

/// The gap the reopen is expected to open, in percent of the starting
/// mark, from where the weekend has taken the makers' price.
pub fn expected_gap_pct(weekend_pct: f64) -> f64 {
    (REOPEN_KEEP - 1.0) * weekend_pct
}

/// A position in base units.
pub fn base_units(scale: &Scale, position: SignedLots) -> f64 {
    let magnitude = scale.base(position.magnitude());
    if position.get() < 0 {
        -magnitude
    } else {
        magnitude
    }
}

/// A precise price in dollars: the mark between ticks.
pub fn usd(scale: &Scale, price: PreciseTicks) -> f64 {
    let one_tick = Ticks::new(1).expect("one tick is in range");
    price.bits() as f64 / (1u128 << PRECISE_BITS) as f64 * scale.price(one_tick)
}

/// Its account's value at the mark, its peak and whether it has halted.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Account {
    last_mark: Option<f64>,
    value_usd: f64,
    peak_usd: f64,
    pub halted: bool,
}

impl Account {
    /// Mark the position to `mark`; halt past `halt_usd` below the peak.
    pub fn step(&mut self, mark: f64, held: f64) -> bool {
        if let Some(last) = self.last_mark {
            self.value_usd += held * (mark - last);
        }
        self.last_mark = Some(mark);
        self.peak_usd = self.peak_usd.max(self.value_usd);
        if !self.halted && self.peak_usd - self.value_usd > HALT_DRAWDOWN_USD {
            log("drawdown past the halt; flat from here");
            self.halted = true;
        }
        self.halted
    }

    pub fn holds(&self) -> bool {
        self.value_usd.is_finite() && self.peak_usd >= self.value_usd
    }
}

/// Market orders toward `target`, in slices, at most [`MAX_STEP_TRADE`] a
/// turn: sizes to the nearest lot and limits to the tick on the order's
/// side, as the trader rounds them.
pub fn trade_toward(sheet: &mut Sheet, scale: &Scale, position: f64, target: f64, mid: f64) {
    assert!(mid > 0.0 && target.is_finite());
    let mut left = (target - position).clamp(-MAX_STEP_TRADE, MAX_STEP_TRADE);
    let mut slices = 0;
    while left.abs() >= 0.5 {
        let size = left.abs().min(SLICE);
        let (side, reach) = if left > 0.0 {
            (Side::Bid, 1.0 + SLIPPAGE_PCT / 100.0)
        } else {
            (Side::Ask, 1.0 - SLIPPAGE_PCT / 100.0)
        };
        let (Ok(lots), Ok(limit)) = (
            scale.lots(size, Rounding::Nearest),
            scale.precise_ticks(mid * reach),
        ) else {
            // A size or a price the units can't hold: nothing to send.
            return;
        };
        let limit = match side {
            Side::Bid => limit.floor(),
            Side::Ask => limit.ceil(),
        };
        // A refusal (no room under the cap) is a step with less to do.
        let _ = sheet.on(VenueId::OWN).take(side, lots, limit);
        left -= size * left.signum();
        slices += 1;
        assert!(slices <= (MAX_STEP_TRADE / SLICE).ceil() as u32 + 1);
    }
}

/// The gap it expects, in percent: the reopen's process for the prior
/// (normal, around `(keep - 1) × weekend`, give or take `sd_pct`), the
/// votes' odds for whether it opens up or down (each vote right with
/// `hit_rate`; `votes` is their sum, +1 up, -1 down), and the mean of the
/// prior on that side.
pub fn expected_gap_given_votes(
    weekend_pct: f64,
    keep: f64,
    sd_pct: f64,
    votes: f64,
    hit_rate: f64,
) -> f64 {
    assert!(sd_pct > 0.0 && (0.5..1.0).contains(&hit_rate));
    assert!(votes.abs() <= VOTES_MAX);
    let mean = (keep - 1.0) * weekend_pct;
    let z = mean / sd_pct;
    let up = normal_cdf(z).clamp(1e-9, 1.0 - 1e-9);
    let density = normal_pdf(z);
    let mean_up = mean + sd_pct * density / up;
    let mean_down = mean - sd_pct * density / (1.0 - up);
    let odds = (hit_rate / (1.0 - hit_rate)).ln();
    let logit = (up / (1.0 - up)).ln() + votes * odds;
    let posterior_up = 1.0 / (1.0 + (-logit).exp());
    let expected = posterior_up * mean_up + (1.0 - posterior_up) * mean_down;
    assert!(expected.is_finite());
    expected
}

/// The most votes a bot sums: one a watched account.
pub const VOTES_MAX: f64 = ACCOUNTS_MAX as f64;
/// The most accounts it watches.
pub const ACCOUNTS_MAX: usize = 16;
/// The most accounts a trader index or active trader buffer spans, as the
/// runtime bounds them.
const ARENA_ACCOUNTS_MAX: usize = 16;

fn normal_pdf(z: f64) -> f64 {
    (-0.5 * z * z).exp() / (2.0 * std::f64::consts::PI).sqrt()
}

/// The standard normal's distribution function, through Abramowitz and
/// Stegun's 7.1.26 for the error function (error under 1.5e-7).
pub fn normal_cdf(z: f64) -> f64 {
    let x = z.abs() / std::f64::consts::SQRT_2;
    let t = 1.0 / (1.0 + 0.327_591_1 * x);
    let poly = t
        * (0.254_829_592
            + t * (-0.284_496_736
                + t * (1.421_413_741 + t * (-1.453_152_027 + t * 1.061_405_429))));
    let erf = 1.0 - poly * (-x * x).exp();
    if z >= 0.0 {
        0.5 * (1.0 + erf)
    } else {
        0.5 * (1.0 - erf)
    }
}

/// The most bytes of a trader account, or of one arena account, a feed
/// holds: the kit's bound on a raw feed.
pub const ACCOUNT_BYTES_MAX: usize = RAW_BYTES_MAX;

/// A feed of up to `N` Phoenix accounts.
pub type PhoenixAccounts<const N: usize> = Accounts<RawAccount<ACCOUNT_BYTES_MAX>, N>;

/// Where up to `N` Phoenix accounts are read from.
pub type PhoenixSources<const N: usize> = AccountsSource<RawAccount<ACCOUNT_BYTES_MAX>, N>;

/// The trader arenas' feeds: the global trader index and the active trader
/// buffer, as many accounts as the runtime bounds them to.
pub type Arena = PhoenixAccounts<ARENA_ACCOUNTS_MAX>;
pub type ArenaSources = PhoenixSources<ARENA_ACCOUNTS_MAX>;

/// Point the arenas' feeds at the venue's trader index and buffer.
pub fn watch_arenas(
    venue: &PhoenixVenue,
    index: &mut ArenaSources,
    buffer: &mut ArenaSources,
) -> Result<(), String> {
    let keys = &venue.exchange().keys;
    if keys.global_trader_index.len() > ARENA_ACCOUNTS_MAX
        || keys.active_trader_buffer.len() > ARENA_ACCOUNTS_MAX
    {
        return Err("the trader arenas span more accounts than the bot reads".into());
    }
    for (place, key) in keys.global_trader_index.iter().enumerate() {
        index
            .set(place, Some(address(key)?))
            .map_err(|e| e.to_string())?;
    }
    for (place, key) in keys.active_trader_buffer.iter().enumerate() {
        buffer
            .set(place, Some(address(key)?))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// The address a base58 key names.
pub fn address(key: &str) -> Result<Address, String> {
    Address::from_base58(key).map_err(|e| format!("{key}: {e}"))
}

/// The trader account of `authority`, as a feed address.
pub fn trader_address(venue: &PhoenixVenue, authority: &Pubkey) -> Address {
    Address(venue.trader_account(authority).to_bytes())
}

/// Each authority's position on the market, in base units (0 for an account
/// not onboarded yet), from their trader accounts' bytes, in the same order
/// (`None` for one that doesn't exist yet), and the arenas' feeds.
pub fn read_positions(
    market: &ExchangeMarketConfig,
    authorities: &[(Pubkey, Pubkey)],
    traders: &[Option<&[u8]>],
    index: &Reading<Arena>,
    buffer: &Reading<Arena>,
) -> Result<Vec<f64>, String> {
    assert!(authorities.len() <= ACCOUNTS_MAX && traders.len() == authorities.len());
    let index = arenas_of(index)?;
    let buffer = arenas_of(buffer)?;
    let mut positions = Vec::with_capacity(authorities.len());
    for ((_, trader), account) in authorities.iter().zip(traders) {
        let live = perp_position_live(market, trader, &index, &buffer)?;
        positions.push(match (live, account) {
            (Some(position), _) => position.size,
            (None, Some(data)) => perp_position(market, data)?.size,
            // Not onboarded yet: it holds nothing.
            (None, None) => 0.0,
        });
    }
    assert_eq!(positions.len(), authorities.len());
    Ok(positions)
}

/// The first `count` trader accounts a feed read, by place: `None` for one
/// that doesn't exist yet. A read that failed is an error.
pub fn trader_accounts<const N: usize>(
    traders: &Reading<PhoenixAccounts<N>>,
    count: usize,
) -> Result<Vec<Option<&[u8]>>, String> {
    let accounts = traders
        .value
        .as_ref()
        .map_err(|e| format!("the trader accounts: {e}"))?;
    (0..count)
        .map(|place| match accounts.get(place) {
            Some(Ok(account)) => Ok(Some(account.data())),
            Some(Err(FeedError::Missing)) | None => Ok(None),
            Some(Err(why)) => Err(format!("a trader account: {why}")),
        })
        .collect()
}

/// Each arena account's data: every one the feed names must exist.
fn arenas_of(reading: &Reading<Arena>) -> Result<Vec<&[u8]>, String> {
    let accounts = reading
        .value
        .as_ref()
        .map_err(|e| format!("the trader arenas: {e}"))?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_expected_gap_fades_a_fifth_of_the_weekend() {
        assert!((expected_gap_pct(1.0) + 0.22).abs() < 1e-9);
        assert!((expected_gap_pct(-2.0) - 0.44).abs() < 1e-9);
        assert_eq!(position_for(0.05, 70.0), 0.0);
        assert_eq!(position_for(-0.5, 70.0), -70.0);
        assert!((position_for(0.125, 70.0) - 35.0).abs() < 1e-9);
    }

    #[test]
    fn without_votes_the_expected_gap_is_the_prior_and_votes_move_it() {
        for weekend in [-2.0, -0.5, 0.3, 1.0, 2.5] {
            let expected = expected_gap_given_votes(weekend, 0.78, 0.5, 0.0, 0.8);
            assert!(
                (expected - expected_gap_pct(weekend)).abs() < 1e-6,
                "{weekend}"
            );
        }
        let prior = expected_gap_given_votes(1.0, 0.78, 0.5, 0.0, 0.8);
        assert!(expected_gap_given_votes(1.0, 0.78, 0.5, 2.0, 0.8) > 0.0);
        assert!(expected_gap_given_votes(1.0, 0.78, 0.5, -1.0, 0.8) < prior);
        let trusted = expected_gap_given_votes(1.0, 0.78, 0.5, 1.0, 0.8);
        let doubted = expected_gap_given_votes(1.0, 0.78, 0.5, 1.0, 0.65);
        assert!(prior < doubted && doubted < trusted);
    }

    #[test]
    fn the_normal_distribution_is_right_to_a_few_decimals() {
        assert!((normal_cdf(0.0) - 0.5).abs() < 1e-7);
        assert!((normal_cdf(1.96) - 0.975).abs() < 1e-4);
        assert!((normal_cdf(-1.0) - 0.158_655).abs() < 1e-5);
    }

    #[test]
    fn the_clock_decides_late_and_locks_before_the_reopen() {
        let clock = Clock {
            start_slot: 100,
            reopen_slot: 600,
        };
        assert_eq!(clock.phase(100), Phase::Weekend);
        assert_eq!(clock.phase(591), Phase::Weekend);
        assert_eq!(clock.phase(592), Phase::Entry);
        assert_eq!(clock.phase(596), Phase::Hold);
        assert_eq!(clock.phase(700), Phase::Hold);
    }
}
