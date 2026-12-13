//! A probe of a Kamino lending session (`bench/checks/kamino`): it deposits
//! 10 SPCX and borrows 300 USDC against it, tries a 1 USDC borrow every 25
//! steps (and repays it), and each step liquidates the first obligation in
//! the market it finds below health 1, from the accounts as the keeper
//! last refreshed them. Its log says what became of every line.
//!
//! It reads the session's reserves and the market's obligations as feeds;
//! the reserves are named by the session's venue metadata.

use mtx_kit::{prelude::*, serde_json};

/// Kamino Lend.
const KLEND: &str = "KLend2g3cP87fffoy8q1mQqGKjrxjC8boSyAYavgmjD";
/// The most reserves a probed session has: a collateral and a debt.
const RESERVES_MAX: usize = 2;
/// The most obligations it looks through: a probed market has a few.
const OBLIGATIONS_MAX: usize = 64;
/// An obligation's account size, where it names its market and owner, and
/// its deposits and borrows (klend's layout).
const OBLIGATION_LEN: u64 = 3344;
const OBLIGATION_MARKET_AT: u32 = 32;
const OBLIGATION_OWNER_AT: usize = 64;
const DEPOSITS_AT: usize = 96;
const DEPOSIT_LEN: usize = 136;
const DEPOSITS_MAX: usize = 8;
const BORROWS_AT: usize = 1208;
const BORROW_LEN: usize = 200;
const BORROWS_MAX: usize = 5;
/// The bytes of a reserve it reads: up to its borrow factor, at 5008.
const RESERVE_LEN_MIN: usize = 5016;
/// Kamino's fixed-point scale, 2^60.
const SF: f64 = (1u64 << 60) as f64;
/// A reserve's units ([`Scale::POOL`]): a billionth of a token per lot.
const LOTS_PER_TOKEN: u64 = 1_000_000_000;
/// What it deposits, borrows and probes with, in whole tokens.
const DEPOSIT_TOKENS: u64 = 10;
const BORROW_TOKENS: u64 = 300;
const PROBE_TOKENS: u64 = 1;
/// Every this many steps it probes a 1 USDC borrow, and repays it the step
/// after.
const PROBE_EVERY_STEPS: u64 = 25;
/// The share of an obligation's debt it repays.
const REPAY_SHARE: f64 = 0.2;

#[derive(Debug, Default)]
pub struct Probe;

/// A reserve of the session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ReserveVenue {
    id: VenueId,
    address: Address,
}

/// The session's reserves (collateral first, debt second), their market,
/// and the probe's own authority.
#[derive(Debug, Clone, Copy, Default)]
pub struct State {
    reserves: [Option<ReserveVenue>; RESERVES_MAX],
    market: Option<Address>,
    authority: Option<Address>,
}

impl Invariant for State {}

mtx_kit::feeds! {
    pub struct Inputs, sources InputsSources {
        reserves: Accounts<Terms, RESERVES_MAX>,
        obligations: Scan<Obligation, OBLIGATIONS_MAX>,
    }
}

impl Strategy for Probe {
    type State = State;
    type Feeds = Inputs;

    fn init(&self, session: &Session) -> (State, InputsSources) {
        let metadata: serde_json::Value = serde_json::from_str(&session.metadata).unwrap_or_default();
        let address = |text: &serde_json::Value| text.as_str().and_then(|t| Address::from_base58(t).ok());
        let mut state = State { authority: session.authority, ..State::default() };
        let named = metadata["reserves"].as_array().into_iter().flatten();
        for (slot, r) in state.reserves.iter_mut().zip(named) {
            *slot = r["id"]
                .as_str()
                .and_then(|id| session.venue(id))
                .zip(address(&r["reserve"]))
                .map(|(id, address)| ReserveVenue { id, address });
            state.market = state.market.or_else(|| address(&r["market"]));
        }
        log(&format!("reserves: {}", state.reserves.iter().flatten().count()));
        (state, sources(&state))
    }

    fn decide(&self, state: &State, market: &Market, feeds: &Inputs, sheet: &mut Sheet) -> State {
        for send in market.sends.iter() {
            log(&format!("step {}: {:?} at {:?}: {:?}", send.step, send.source, send.venue, send.state));
        }
        let (Some(collateral), Some(debt)) = (state.reserves[0], state.reserves[1]) else {
            return *state;
        };
        if let Some(view) = market.venue(debt.id) {
            log(&format!("step {}: lending {:?}", market.clock.step, view.lending));
        }
        let tokens = |count: u64| Lots::new(count * LOTS_PER_TOKEN).expect("a few tokens fit in lots");
        // A refusal is a line the log shows missing; the probe goes on.
        match market.clock.step {
            0 => {
                let _ = sheet.on(collateral.id).deposit(Some(tokens(DEPOSIT_TOKENS)));
                return *state;
            }
            1 => {
                let _ = sheet.on(debt.id).borrow(Some(tokens(BORROW_TOKENS)));
                return *state;
            }
            k if k > 2 && k % PROBE_EVERY_STEPS == 0 => {
                log(&format!("step {k}: probing a 1 USDC borrow"));
                let _ = sheet.on(debt.id).borrow(Some(tokens(PROBE_TOKENS)));
            }
            k if k > 2 && k % PROBE_EVERY_STEPS == 1 => {
                let _ = sheet.on(debt.id).repay(Some(tokens(PROBE_TOKENS)));
            }
            _ => {}
        }
        if let Some((obligation, take, owed)) = liquidatable(state, feeds) {
            log(&format!("step {}: liquidating {}, {owed:.2} owed", market.clock.step, obligation.to_base58()));
            let repay = (owed * REPAY_SHARE * LOTS_PER_TOKEN as f64).floor();
            if let Ok(repay) = Lots::new(repay as u64) {
                let _ = sheet.on(debt.id).liquidate(obligation, take, repay, None);
            }
        }
        *state
    }
}

/// The reserves and the market's obligations.
fn sources(state: &State) -> InputsSources {
    let mut reserves = AccountsSource::default();
    for (index, reserve) in state.reserves.iter().enumerate() {
        reserves.set(index, reserve.map(|r| r.address)).expect("a reserve's place");
    }
    let market = state.market.unwrap_or_default();
    let filters = [
        Filter::DataSize(OBLIGATION_LEN),
        Filter::Memcmp { offset: OBLIGATION_MARKET_AT, bytes: Bytes::of(&market.0).expect("an address fits a filter") },
    ];
    InputsSources {
        reserves,
        obligations: ScanSource::of(Address::from_base58(KLEND).expect("Kamino's address"), &filters)
            .expect("two filters fit a scan"),
    }
}

/// The first obligation of someone else's below health 1, in address
/// order: its address, the reserve to take collateral at, and its debt in
/// the debt asset's units (a dollar).
fn liquidatable(state: &State, feeds: &Inputs) -> Option<(Address, VenueId, f64)> {
    let reserves = feeds.reserves.value.as_ref().ok()?;
    let of = |address: &Address| {
        state.reserves.iter().enumerate().find_map(|(index, reserve)| {
            let reserve = (*reserve)?;
            (reserve.address == *address).then(|| Some((reserve.id, *reserves.get(index)?.as_ref().ok()?)))?
        })
    };
    let obligations = feeds.obligations.value.as_ref().ok()?;
    for (address, obligation) in obligations.found.iter() {
        if Some(obligation.owner) == state.authority {
            continue;
        }
        let (mut threshold, mut debt) = (0.0, 0.0);
        let (mut best_collateral, mut best_debt): ((f64, Option<VenueId>), f64) = ((0.0, None), 0.0);
        for (reserve, amount) in obligation.deposits.iter().flatten() {
            let Some((id, t)) = of(reserve) else { continue };
            let value = *amount as f64 * t.rate * t.price_per_atom;
            threshold += value * t.liquidation;
            if value > best_collateral.0 {
                best_collateral = (value, Some(id));
            }
        }
        for (reserve, borrowed_sf) in obligation.borrows.iter().flatten() {
            let Some((_, t)) = of(reserve) else { continue };
            let value = *borrowed_sf as f64 / SF * t.price_per_atom;
            debt += value * t.borrow_factor;
            best_debt = best_debt.max(value);
        }
        if debt > 0.0 && threshold / debt < 1.0 {
            return Some((*address, best_collateral.1?, best_debt));
        }
    }
    None
}

/// What the probe needs of a reserve: its price per atom, collateral
/// exchange rate, liquidation threshold and borrow factor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Terms {
    price_per_atom: f64,
    rate: f64,
    liquidation: f64,
    borrow_factor: f64,
}

impl Decode for Terms {
    fn decode(_: &Address, data: &[u8]) -> Result<Self, FeedError> {
        if data.len() < RESERVE_LEN_MIN {
            return Err(FeedError::Undecodable);
        }
        let decimals = u64_at(data, 272) as i32;
        let supply = u64_at(data, 224) + sf_at(data, 232) - sf_at(data, 344) - sf_at(data, 360) - sf_at(data, 376);
        let collateral = u64_at(data, 2592);
        Ok(Terms {
            price_per_atom: sf_at(data, 248) / 10f64.powi(decimals),
            rate: if collateral > 0.0 { supply / collateral } else { 1.0 },
            liquidation: f64::from(data[4873]) / 100.0,
            borrow_factor: u64_at(data, 5008) / 100.0,
        })
    }
}

/// An obligation: its owner, deposits (reserve, collateral amount) and
/// borrows (reserve, borrowed amount in 2^60ths).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Obligation {
    owner: Address,
    deposits: [Option<(Address, u64)>; DEPOSITS_MAX],
    borrows: [Option<(Address, u128)>; BORROWS_MAX],
}

impl Decode for Obligation {
    fn decode(_: &Address, data: &[u8]) -> Result<Self, FeedError> {
        if data.len() != OBLIGATION_LEN as usize {
            return Err(FeedError::Undecodable);
        }
        let empty = Address::default();
        let mut deposits = [None; DEPOSITS_MAX];
        for (i, slot) in deposits.iter_mut().enumerate() {
            let at = DEPOSITS_AT + i * DEPOSIT_LEN;
            let reserve = key(data, at);
            if reserve != empty {
                *slot = Some((reserve, u64_at(data, at + 32) as u64));
            }
        }
        let mut borrows = [None; BORROWS_MAX];
        for (i, slot) in borrows.iter_mut().enumerate() {
            let at = BORROWS_AT + i * BORROW_LEN;
            let reserve = key(data, at);
            if reserve != empty {
                *slot = Some((reserve, u128_at(data, at + 88)));
            }
        }
        Ok(Obligation { owner: key(data, OBLIGATION_OWNER_AT), deposits, borrows })
    }
}

fn u64_at(data: &[u8], at: usize) -> f64 {
    u64::from_le_bytes(data[at..at + 8].try_into().expect("8 bytes")) as f64
}

fn u128_at(data: &[u8], at: usize) -> u128 {
    u128::from_le_bytes(data[at..at + 16].try_into().expect("16 bytes"))
}

fn sf_at(data: &[u8], at: usize) -> f64 {
    u128_at(data, at) as f64 / SF
}

fn key(data: &[u8], at: usize) -> Address {
    Address(data[at..at + 32].try_into().expect("32 bytes"))
}

mtx_kit::export!(Probe);
