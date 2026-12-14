//! A probe of raw sends: over its first steps it tries one of each kind,
//! allowed and not, two a step (a sheet's [`RAW_MAX`]), and logs what
//! became of each at the next step. It never trades on its sheet.
//!
//! Each send is logged as `<what>: on the sheet at step <k>` when it goes
//! on the sheet; the host logs why it refused one, in sheet order, and the
//! next step's `market.sends` says what became of each it took (numbered
//! among those it took).
//!
//! Its scenario (`scenario.json`) lets raw sends run the system, token and
//! associated token programs, under a drawdown limit of $50. The grader's
//! tests grade it in a session and read its log; `just raw-probe` does the
//! same by hand.
//!
//! Two kinds the old interface could write no longer can: a seed past 32
//! bytes and instruction data past a transaction's 1,232 bytes don't fit
//! the types, so they are refused before they are written.

use mtx_kit::prelude::*;

const SYSTEM: &str = "11111111111111111111111111111111";
const TOKEN: &str = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";
const ASSOCIATED_TOKEN: &str = "ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL";
const MEMO: &str = "MemoSq4gqABAXKb96qnH83TBF8eB5RvwJGAtnwGk8bv";
const USDC: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";

/// The lamports a new account is made with, and the dollar paid to a new
/// owner, in USDC atoms.
const RENT_LAMPORTS: u64 = 1_000_000;
const DOLLAR_ATOMS: u64 = 1_000_000;

/// Past the scenario's $50 drawdown limit.
const DRAIN_ATOMS: u64 = 60_000_000;

#[derive(Clone, Copy, Default)]
struct Probe;

impl Strategy for Probe {
    type Watch = ();

    // Raw transactions only: it watches nothing, so it names no market.
    fn start(&mut self, session: &Session) -> Result<(), Unresolved> {
        log(&format!(
            "programs {:?}",
            session.var("MTX_RAW_PROGRAMS").unwrap_or_default()
        ));
        Ok(())
    }

    fn step(&mut self, now: &Now, _: &(), intents: &mut Intents) {
        for sent in now.sends.iter() {
            if let SendSource::Raw(id) = sent.source {
                let reason = sent.reason.as_ref().map(|reason| reason.as_str());
                log(&format!(
                    "raw {id} of step {}: {:?}, reason {:?}, slot {:?}, fee {:?}",
                    sent.step, sent.state, reason, sent.slot, sent.fee
                ));
            }
        }
        let step = now.step;
        for (what, transaction) in battery(step) {
            let written = transaction.and_then(|transaction| {
                intents
                    .raw(transaction)
                    .checked()
                    .map_err(|refused| format!("{refused:?}"))
            });
            match written {
                Ok(()) => log(&format!("{what}: on the sheet at step {step}")),
                Err(why) => log(&format!("{what}: not written: {why}")),
            }
        }
    }
}

/// What it sends at `step`: two a step, then nothing.
fn battery(step: u64) -> Vec<(&'static str, Result<RawTransaction, String>)> {
    match step {
        // Taken: a new account, signed for by a fresh signer; and a dollar
        // to a new owner, its account made by the associated token program.
        0 => vec![
            ("create", create()),
            ("pay", pay_a_fresh_owner(DOLLAR_ATOMS)),
        ],
        // Refused: a program off the list; a listed program running one
        // off the list as its token program.
        1 => vec![("unlisted", unlisted()), ("cpi", cpi())],
        // Refused: past the drawdown limit; a signer other than the
        // authority and the fresh ones.
        2 => vec![
            ("drain", pay_a_fresh_owner(DRAIN_ATOMS)),
            ("as another", as_another()),
        ],
        // Refused: too big for a packet; a program that isn't an address.
        3 => vec![("too big", too_big()), ("not an address", not_an_address())],
        // Refused: empty. Taken: a fresh signer is the step's own, so the
        // same send makes a new key.
        4 => vec![
            ("empty", Ok(RawTransaction::default())),
            ("create again", create()),
        ],
        _ => Vec::new(),
    }
}

fn address(text: &str) -> RawKey {
    RawKey::Address(Address::from_base58(text).expect("the probe's addresses are base58"))
}

fn meta(key: RawKey, signer: bool, writable: bool) -> RawMeta {
    RawMeta {
        key,
        signer,
        writable,
    }
}

fn instruction(
    program: RawKey,
    accounts: &[RawMeta],
    data: &[u8],
) -> Result<RawInstruction, String> {
    let mut metas = List::default();
    for account in accounts {
        metas.push(*account).map_err(|full| full.to_string())?;
    }
    Ok(RawInstruction {
        program,
        accounts: metas,
        data: Bytes::of(data).map_err(|full| full.to_string())?,
    })
}

fn transaction(
    instructions: &[RawInstruction],
    fresh_signers: u8,
    derived: &[RawDerivation],
) -> Result<RawTransaction, String> {
    let mut transaction = RawTransaction {
        fresh_signers,
        ..RawTransaction::default()
    };
    for one in instructions {
        transaction
            .instructions
            .push(*one)
            .map_err(|full| full.to_string())?;
    }
    for one in derived {
        transaction
            .derived
            .push(*one)
            .map_err(|full| full.to_string())?;
    }
    Ok(transaction)
}

/// The system program's `CreateAccount`: `lamports` into a new account of
/// no data, owned by the system program.
fn create_account(new: RawKey, lamports: u64) -> Result<RawInstruction, String> {
    let mut data = 0u32.to_le_bytes().to_vec();
    data.extend_from_slice(&lamports.to_le_bytes());
    data.extend_from_slice(&0u64.to_le_bytes());
    data.extend_from_slice(&[0; 32]);
    instruction(
        address(SYSTEM),
        &[meta(RawKey::Authority, true, true), meta(new, true, true)],
        &data,
    )
}

/// The associated token program's `CreateIdempotent`: `owner`'s USDC
/// account, at `ata`, under `token_program`.
fn create_usdc_account(
    ata: RawKey,
    owner: RawKey,
    token_program: &str,
) -> Result<RawInstruction, String> {
    let accounts = [
        meta(RawKey::Authority, true, true),
        meta(ata, false, true),
        meta(owner, false, false),
        meta(address(USDC), false, false),
        meta(address(SYSTEM), false, false),
        meta(address(token_program), false, false),
    ];
    instruction(address(ASSOCIATED_TOKEN), &accounts, &[1])
}

/// The token program's `Transfer` of `atoms` from `from`, which `signer`
/// owns.
fn transfer(
    from: RawKey,
    to: RawKey,
    signer: RawKey,
    atoms: u64,
) -> Result<RawInstruction, String> {
    let mut data = vec![3];
    data.extend_from_slice(&atoms.to_le_bytes());
    instruction(
        address(TOKEN),
        &[
            meta(from, false, true),
            meta(to, false, true),
            meta(signer, true, false),
        ],
        &data,
    )
}

fn usdc_account(owner: RawKey, token_program: &str) -> RawDerivation {
    RawDerivation::Ata {
        owner,
        mint: address(USDC),
        token_program: address(token_program),
    }
}

fn create() -> Result<RawTransaction, String> {
    transaction(&[create_account(RawKey::Fresh(0), RENT_LAMPORTS)?], 1, &[])
}

/// `atoms` of the authority's USDC to a new owner's account, made in the
/// same transaction: the wallet is derived address 0, the new account 1.
fn pay_a_fresh_owner(atoms: u64) -> Result<RawTransaction, String> {
    pay_as(RawKey::Authority, atoms)
}

fn pay_as(signer: RawKey, atoms: u64) -> Result<RawTransaction, String> {
    transaction(
        &[
            create_usdc_account(RawKey::Derived(1), RawKey::Fresh(0), TOKEN)?,
            transfer(RawKey::Derived(0), RawKey::Derived(1), signer, atoms)?,
        ],
        1,
        &[
            usdc_account(RawKey::Authority, TOKEN),
            usdc_account(RawKey::Fresh(0), TOKEN),
        ],
    )
}

fn unlisted() -> Result<RawTransaction, String> {
    transaction(&[instruction(address(MEMO), &[], b"hello")?], 0, &[])
}

fn cpi() -> Result<RawTransaction, String> {
    transaction(
        &[create_usdc_account(
            RawKey::Derived(0),
            RawKey::Fresh(0),
            MEMO,
        )?],
        1,
        &[usdc_account(RawKey::Fresh(0), MEMO)],
    )
}

/// A dollar paid with USDC's mint signing in the authority's place.
fn as_another() -> Result<RawTransaction, String> {
    pay_as(address(USDC), 1)
}

/// The most data an instruction holds, past what a packet carries with the
/// rest of the transaction.
fn too_big() -> Result<RawTransaction, String> {
    transaction(
        &[instruction(address(SYSTEM), &[], &[0; RAW_DATA_MAX])?],
        0,
        &[],
    )
}

/// A program named by the authority: the host's form has no address for it.
fn not_an_address() -> Result<RawTransaction, String> {
    transaction(&[instruction(RawKey::Authority, &[], &[])?], 0, &[])
}

mtx_kit::export!(Probe);
