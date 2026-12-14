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

use mtx_kit::prelude::*;

const SYSTEM: &str = "11111111111111111111111111111111";
const TOKEN: &str = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";
const ASSOCIATED_TOKEN: &str = "ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL";
const USDC: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";

/// What every order trades, in base units.
const SIZE_UNITS: f64 = 1.0;

/// How far from the mark its orders may fill: 5%.
const LIMIT_BAND: Bps = pct(5);

/// A price per compute unit well over the spike's floor.
const OVER_THE_FLOOR: u64 = 400_000;

/// The probe: its order size in the perp's lots.
#[derive(Clone, Copy, Default)]
struct Probe {
    size: Size,
}

impl Strategy for Probe {
    type Watch = Perp;

    // The task's own perp: a probe, run on whichever perp its check names.
    fn start(&mut self, session: &Session) -> Result<PerpId, Unresolved> {
        let perp = session.task_perp()?;
        log(&format!(
            "applies tx options {}, fee reports {}",
            session.applies_tx_options, session.reports.fees
        ));
        self.size = perp.units(SIZE_UNITS);
        Ok(perp.id)
    }

    fn step(&mut self, now: &Now, perp: &Perp, intents: &mut Intents) {
        log_sends(now);
        if let Some(fees) = &now.fees
            && matches!(now.step, 0 | 25)
        {
            log(&format!(
                "fees at step {}: {:?}, tip floor {:?}, {} leaders",
                now.step,
                fees.cu_prices.iter().collect::<Vec<_>>(),
                fees.tip_floor,
                fees.leaders.len()
            ));
        }
        self.send_for_step(now, perp, intents);
    }
}

impl Probe {
    /// The step's probe. Every line is small and inside the cap; a refusal
    /// is logged.
    fn send_for_step(&self, now: &Now, perp: &Perp, intents: &mut Intents) {
        let (size, here) = (self.size, perp.venue);
        let (buy, sell) = (
            perp.mark.up_by_floor(LIMIT_BAND),
            perp.mark.down_by_ceil(LIMIT_BAND),
        );
        match now.step {
            // As sent: no price, the kit's limit.
            1 => {
                intents.on(here).buy(size, buy);
            }
            // A price, and a limit from the simulation.
            2 => {
                intents
                    .on(here)
                    .tx(TxOptions {
                        cu_price: Some(50_000),
                        ..options()
                    })
                    .sell(size, sell);
            }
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
                intents.on(here).tx(bundle).buy(size, buy);
                intents.on(here).tx(bundle).sell(size, sell);
            }
            // A bundle whose second transaction fails on chain: neither lands.
            5 => {
                intents
                    .on(here)
                    .tx(TxOptions {
                        bundle: Some(1),
                        tip: Some(10_000),
                        ..options()
                    })
                    .buy(size, buy);
                intents
                    .on(here)
                    .tx(TxOptions {
                        bundle: Some(1),
                        cu_limit: Some(2_000),
                        ..options()
                    })
                    .sell(size, sell);
            }
            // One that lands and fails: too few compute units. It pays.
            6 => {
                intents
                    .on(here)
                    .tx(TxOptions {
                        cu_limit: Some(2_000),
                        ..options()
                    })
                    .buy(size, buy);
            }
            // A line and a raw send as one bundle: they go in the same step,
            // and they land together.
            8 => {
                let bundle = TxOptions {
                    bundle: Some(3),
                    ..options()
                };
                intents
                    .on(here)
                    .tx(TxOptions {
                        tip: Some(40_000),
                        ..bundle
                    })
                    .buy(size, buy);
                send_own_usdc_account(intents, bundle, "step 8");
            }
            // In the spike: the cheap one waits and expires, the one over the
            // floor lands.
            22 => {
                intents.on(here).buy(size, buy);
                let over = TxOptions {
                    cu_price: Some(OVER_THE_FLOOR),
                    cu_limit: Some(400_000),
                    ..options()
                };
                intents.on(here).tx(over).sell(size, sell);
            }
            // Cheap again, retried until well after the spike: signed again
            // once its blockhash expires, and landed once.
            24 => {
                let retried = TxOptions {
                    retry_until_slot: Some(now.slot + 300),
                    ..options()
                };
                intents.on(here).tx(retried).buy(size, buy);
            }
            // The last step's bundled raw send still goes.
            _ if now.is_last() => {
                intents.on(here).target(Position::FLAT);
                send_own_usdc_account(
                    intents,
                    TxOptions {
                        bundle: Some(5),
                        tip: Some(10_000),
                        ..options()
                    },
                    "the last step",
                );
            }
            _ => {}
        }
    }
}

fn options() -> TxOptions {
    TxOptions::default()
}

/// What became of every send of the last step, with its reason.
fn log_sends(now: &Now) {
    for sent in now.sends.iter() {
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

/// Queue the raw send; the host sends it after the orders, and its fate is
/// in a later step's sends.
fn send_own_usdc_account(intents: &mut Intents, tx: TxOptions, at: &str) {
    match own_usdc_account(tx) {
        Ok(raw) => log(&format!("raw at {at}: {:?}", intents.raw(raw).checked())),
        Err(full) => log(&format!("raw at {at}: {full}")),
    }
}

mtx_kit::export!(Probe);
