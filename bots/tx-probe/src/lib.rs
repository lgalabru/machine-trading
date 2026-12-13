//! A probe of the transaction layer (`tx-options` in `mtx:strategy@0.2.0`):
//! at chosen steps it sends a small order with one kind of option, and it
//! logs what became of every send as the session reports it: delayed,
//! then landed, failed or expired, with its slot, fee and tip.
//!
//! Its scenario (`scenario.json`) turns the layer on with a fee spike, a
//! congestion floor of 200,000 micro-lamports per compute unit over steps
//! 20 to 120, and fees counted in PnL, and lets raw sends run the system,
//! token and associated token programs. `just tx-probe` grades it in a
//! session; the grader's tests read its log.

use mtx_kit::{Route, prelude::*};

const SYSTEM: &str = "11111111111111111111111111111111";
const TOKEN: &str = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";
const ASSOCIATED_TOKEN: &str = "ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL";
const USDC: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";

/// What every order trades, in base units.
const SIZE_UNITS: f64 = 1.0;

/// How far from the mark its orders may fill: 5%.
const LIMIT_BAND: Bps = Bps::of(500);

/// A price per compute unit well over the spike's floor.
const OVER_THE_FLOOR: u64 = 400_000;

#[derive(Default)]
struct Probe;

/// Its order size in the session's lots.
#[derive(Clone, Copy)]
struct Size(Lots);

impl Invariant for Size {}

fn options() -> TxOptions {
    TxOptions::default()
}

fn address(text: &str) -> RawKey {
    RawKey::Address(Address::from_base58(text).expect("a program or mint address"))
}

/// A raw send that changes nothing it is judged on: the associated token
/// program's `CreateIdempotent` for the bot's own USDC account.
fn own_usdc_account(tx: TxOptions) -> Result<RawTransaction, Full> {
    let meta = |key, signer, writable| RawMeta {
        key,
        signer,
        writable,
    };
    let mut instruction = RawInstruction {
        program: address(ASSOCIATED_TOKEN),
        accounts: List::default(),
        data: Bytes::of(&[1])?,
    };
    for account in [
        meta(RawKey::Authority, true, true),
        meta(RawKey::Derived(0), false, true),
        meta(RawKey::Authority, false, false),
        meta(address(USDC), false, false),
        meta(address(SYSTEM), false, false),
        meta(address(TOKEN), false, false),
    ] {
        instruction.accounts.push(account)?;
    }
    let mut transaction = RawTransaction {
        tx: Some(tx),
        ..RawTransaction::default()
    };
    transaction.instructions.push(instruction)?;
    transaction.derived.push(RawDerivation::Ata {
        owner: RawKey::Authority,
        mint: address(USDC),
        token_program: address(TOKEN),
    })?;
    Ok(transaction)
}

/// Queue the raw send; the host sends it after the sheet's orders, and its
/// fate is in a later step's sends.
fn send_own_usdc_account(sheet: &mut Sheet, tx: TxOptions, at: &str) {
    let queued = own_usdc_account(tx)
        .map_err(|_| Refusal::Full)
        .and_then(|raw| sheet.raw(raw));
    log(&format!("raw at {at}: {queued:?}"));
}

impl Strategy for Probe {
    type State = Size;
    type Feeds = ();

    fn init(&self, session: &Session) -> (Size, ()) {
        log(&format!(
            "applies tx options {}, fee reports {}",
            session.applies_tx_options, session.reports.fees
        ));
        let size = session
            .scale
            .lots(SIZE_UNITS, Rounding::Nearest)
            .expect("a probe's size is in range");
        (Size(size), ())
    }

    fn decide(&self, size: &Size, market: &Market, _: &(), sheet: &mut Sheet) -> Size {
        log_sends(market);
        let step = market.clock.step;
        if let Some(fees) = &market.fees
            && matches!(step, 0 | 25)
        {
            log(&format!(
                "fees at step {step}: {:?}, tip floor {:?}, {} leaders",
                fees.cu_prices.iter().collect::<Vec<_>>(),
                fees.tip_floor,
                fees.leaders.len()
            ));
        }
        send_for_step(size.0, market, sheet);
        *size
    }
}

fn log_sends(market: &Market) {
    for sent in market.sends.iter() {
        let source = match sent.source {
            SendSource::Line(n) => format!("line {n}"),
            SendSource::Raw(n) => format!("raw {n}"),
        };
        let reason = sent.reason.as_ref().map_or(String::new(), |reason| {
            String::from_utf8_lossy(reason.as_slice()).into_owned()
        });
        let state = match sent.state {
            SendState::Submitted => "submitted".to_string(),
            SendState::Responded => "responded".to_string(),
            SendState::Landed(_) => "landed".to_string(),
            SendState::Failed(_) => format!("failed ({reason})"),
            SendState::NotSent => format!("not sent ({reason})"),
            SendState::Delayed => "delayed".to_string(),
            SendState::Expired => "expired".to_string(),
        };
        log(&format!(
            "step {} {source}: {state}, slot {:?}, fee {:?}, tip {:?}",
            sent.step, sent.slot, sent.fee, sent.tip
        ));
    }
}

/// The step's probe. Every line is small and inside the cap; a refusal is
/// logged by the host as a line that wasn't sent.
fn send_for_step(size: Lots, market: &Market, sheet: &mut Sheet) {
    let mark = market.prices.mark;
    let (buy, sell) = (mark.up_by_floor(LIMIT_BAND), mark.down_by_ceil(LIMIT_BAND));
    let own = VenueId::OWN;
    let _ = match market.clock.step {
        // As sent: no price, the kit's limit.
        1 => sheet.buy(size, buy).map(drop),
        // A price, and a limit from the simulation.
        2 => sheet
            .on(own)
            .tx(TxOptions {
                cu_price: Some(50_000),
                ..options()
            })
            .sell(size, sell)
            .map(drop),
        // Two lines as one bundle, tipped, not to be fronted.
        3 => {
            let bundle = TxOptions {
                bundle: Some(7),
                tip: Some(20_000),
                route: Some(Route::Jito {
                    bundle_only: true,
                    dont_front: true,
                }),
                ..options()
            };
            let _ = sheet.on(own).tx(bundle).buy(size, buy);
            sheet.on(own).tx(bundle).sell(size, sell).map(drop)
        }
        // A bundle whose second transaction fails on chain: neither lands.
        5 => {
            let _ = sheet
                .on(own)
                .tx(TxOptions {
                    bundle: Some(1),
                    tip: Some(10_000),
                    ..options()
                })
                .buy(size, buy);
            let failing = TxOptions {
                bundle: Some(1),
                cu_limit: Some(2_000),
                ..options()
            };
            sheet.on(own).tx(failing).sell(size, sell).map(drop)
        }
        // One that lands and fails: too few compute units. It pays.
        6 => sheet
            .on(own)
            .tx(TxOptions {
                cu_limit: Some(2_000),
                ..options()
            })
            .buy(size, buy)
            .map(drop),
        // A line and a raw send as one bundle: they go in the same step,
        // and they land together.
        8 => {
            let bundle = TxOptions {
                bundle: Some(3),
                ..options()
            };
            let tipped = sheet
                .on(own)
                .tx(TxOptions {
                    tip: Some(40_000),
                    ..bundle
                })
                .buy(size, buy);
            send_own_usdc_account(sheet, bundle, "step 8");
            tipped.map(drop)
        }
        // In the spike: the cheap one waits and expires, the one over the
        // floor lands.
        22 => {
            let _ = sheet.buy(size, buy);
            let over = TxOptions {
                cu_price: Some(OVER_THE_FLOOR),
                cu_limit: Some(400_000),
                ..options()
            };
            sheet.on(own).tx(over).sell(size, sell).map(drop)
        }
        // Cheap again, retried until well after the spike: signed again once
        // its blockhash expires, and landed once.
        24 => {
            let retried = TxOptions {
                retry_until_slot: Some(market.clock.slot + 300),
                ..options()
            };
            sheet.on(own).tx(retried).buy(size, buy).map(drop)
        }
        // The last step's bundled raw send still goes.
        _ if market.clock.is_last() => {
            let flat = sheet.target(SignedLots::ZERO, Pace::default()).map(drop);
            send_own_usdc_account(
                sheet,
                TxOptions {
                    bundle: Some(5),
                    tip: Some(10_000),
                    ..options()
                },
                "the last step",
            );
            flat
        }
        _ => Ok(()),
    };
}

mtx_kit::export!(Probe);
