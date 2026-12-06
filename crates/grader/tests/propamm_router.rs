//! Offline execution through the actual Jupiter and venue programs, without router shims.
use std::{io::Read, str::FromStr, sync::OnceLock};

use base64::{Engine, engine::general_purpose::STANDARD};
use litesvm::LiteSVM;
use serde_json::Value;
use sha2::{Digest, Sha256};
use solana_account::Account;
use solana_clock::Clock;
use solana_compute_budget_interface::ComputeBudgetInstruction;
use solana_instruction::{AccountMeta, Instruction};
use solana_keypair::Keypair;
use solana_pubkey::Pubkey;
use solana_signer::Signer;
use solana_transaction::Transaction;

const TOKEN: Pubkey = solana_pubkey::pubkey!("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA");
const CLOCK: &str = "SysvarC1ock11111111111111111111111111111111";
const INITIAL: u64 = 100_000_000_000;
fn key(s: &str) -> Pubkey {
    Pubkey::from_str(s).unwrap()
}
fn bytes(v: &Value) -> Vec<u8> {
    STANDARD.decode(v.as_str().unwrap()).unwrap()
}
fn fixture() -> &'static Value {
    static DATA: OnceLock<Value> = OnceLock::new();
    DATA.get_or_init(|| {
        let mut raw = Vec::new();
        flate2::read::GzDecoder::new(&include_bytes!("fixtures/propamm-router.json.gz")[..])
            .take(24 * 1024 * 1024 + 1)
            .read_to_end(&mut raw)
            .unwrap();
        assert!(raw.len() <= 24 * 1024 * 1024);
        let data: Value = serde_json::from_slice(&raw).unwrap();
        assert!(data["accounts"].as_object().unwrap().len() <= 100);
        for account in data["accounts"].as_object().unwrap().values() {
            assert_eq!(
                format!("{:x}", Sha256::digest(bytes(&account["data"][0]))),
                account["sha256"]
            );
        }
        data
    })
}
fn token(mint: Pubkey, owner: Pubkey) -> Account {
    let mut data = vec![0; 165];
    data[..32].copy_from_slice(mint.as_ref());
    data[32..64].copy_from_slice(owner.as_ref());
    data[64..72].copy_from_slice(&INITIAL.to_le_bytes());
    data[108] = 1;
    Account {
        lamports: 2_039_280,
        data,
        owner: TOKEN,
        ..Account::default()
    }
}
fn instruction(name: &str) -> Instruction {
    let value = &fixture()["routes"][name]["swapInstruction"];
    Instruction {
        program_id: key(value["programId"].as_str().unwrap()),
        data: bytes(&value["data"]),
        accounts: value["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| AccountMeta {
                pubkey: key(v["pubkey"].as_str().unwrap()),
                is_signer: v["isSigner"].as_bool().unwrap(),
                is_writable: v["isWritable"].as_bool().unwrap(),
            })
            .collect(),
    }
}
fn world() -> (LiteSVM, Keypair) {
    let data = fixture();
    let owner = Keypair::new_from_array([42; 32]);
    assert_eq!(owner.pubkey().to_string(), data["owner"]);
    let mut svm = LiteSVM::new().with_blockhash_check(false);
    for (address, value) in data["accounts"].as_object().unwrap() {
        if value["executable"].as_bool().unwrap()
            || data["programs"]
                .as_object()
                .unwrap()
                .values()
                .any(|v| v == address)
            || address == CLOCK
        {
            continue;
        }
        svm.set_account(
            key(address),
            Account {
                lamports: value["lamports"].as_u64().unwrap(),
                data: bytes(&value["data"][0]),
                owner: key(value["owner"].as_str().unwrap()),
                executable: false,
                rent_epoch: 0,
            },
        )
        .unwrap();
    }
    for (program, address) in data["programs"].as_object().unwrap() {
        let elf = bytes(&data["accounts"][address.as_str().unwrap()]["data"][0]);
        assert!(elf.len() > 45);
        svm.add_program(key(program), &elf[45..]).unwrap();
    }
    let clock_data = bytes(&data["accounts"][CLOCK]["data"][0]);
    let mut clock: Clock = svm.get_sysvar();
    clock.slot = u64::from_le_bytes(clock_data[..8].try_into().unwrap());
    clock.epoch_start_timestamp = i64::from_le_bytes(clock_data[8..16].try_into().unwrap());
    clock.epoch = u64::from_le_bytes(clock_data[16..24].try_into().unwrap());
    clock.leader_schedule_epoch = u64::from_le_bytes(clock_data[24..32].try_into().unwrap());
    clock.unix_timestamp = i64::from_le_bytes(clock_data[32..40].try_into().unwrap());
    svm.set_sysvar(&clock);
    for name in [
        "BisonFi_buy",
        "BisonFi_sell",
        "HumidiFi_buy",
        "HumidiFi_sell",
    ] {
        let ix = instruction(name);
        svm.set_account(
            ix.accounts[1].pubkey,
            token(ix.accounts[3].pubkey, owner.pubkey()),
        )
        .unwrap();
        svm.set_account(
            ix.accounts[2].pubkey,
            token(ix.accounts[4].pubkey, owner.pubkey()),
        )
        .unwrap();
    }
    svm.set_account(
        owner.pubkey(),
        Account {
            lamports: 1_000_000_000,
            ..Account::default()
        },
    )
    .unwrap();
    (svm, owner)
}
fn amount(svm: &LiteSVM, address: Pubkey) -> u64 {
    u64::from_le_bytes(
        svm.get_account(&address).unwrap().data[64..72]
            .try_into()
            .unwrap(),
    )
}

#[test]
fn actual_router_executes_each_venue_in_both_directions() {
    let mut failures = Vec::new();
    for name in [
        "BisonFi_buy",
        "BisonFi_sell",
        "HumidiFi_buy",
        "HumidiFi_sell",
    ] {
        let (mut svm, owner) = world();
        let mut ix = instruction(name);
        // Isolate execution viability first; separate tests prove nonzero output floors.
        ix.data[16..24].copy_from_slice(&1_u64.to_le_bytes());
        let output = ix.accounts[2].pubkey;
        let tx = Transaction::new_signed_with_payer(
            &[
                ComputeBudgetInstruction::set_compute_unit_limit(1_400_000),
                ix,
            ],
            Some(&owner.pubkey()),
            &[&owner],
            svm.latest_blockhash(),
        );
        let result = svm.send_transaction(tx);
        if let Err(error) = result {
            failures.push(format!("{name}: {:?}: {:?}", error.err, error.meta.logs));
            continue;
        }
        assert!(
            amount(&svm, output) > INITIAL,
            "{name} must transfer tokens"
        );
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn leg(name: &str) -> mtx_kit::protocols::propamm::router::Leg {
    validate(name, instruction(name)).unwrap()
}

fn cycle(entry: &str, exit: &str, floor_profit: u64) -> Instruction {
    leg(entry)
        .cycle(
            &leg(exit),
            1_000_000,
            0,
            floor_profit,
            fixture()["bank_slot"].as_u64().unwrap(),
        )
        .unwrap()
}
fn send(svm: &mut LiteSVM, owner: &Keypair, ix: Instruction) -> Result<u64, String> {
    let tx = Transaction::new_signed_with_payer(
        &[
            ComputeBudgetInstruction::set_compute_unit_limit(1_400_000),
            ix,
        ],
        Some(&owner.pubkey()),
        &[owner],
        svm.latest_blockhash(),
    );
    assert!(
        wincode::serialize(&tx).unwrap().len() <= 1232,
        "route exceeds the Solana packet limit"
    );
    svm.send_transaction(tx)
        .map(|m| m.compute_units_consumed)
        .map_err(|e| format!("{:?}: {:?}", e.err, e.meta.logs))
}
fn state(svm: &LiteSVM, ix: &Instruction) -> std::collections::BTreeMap<Pubkey, Option<Account>> {
    ix.accounts
        .iter()
        .filter(|a| a.is_writable)
        .map(|a| (a.pubkey, svm.get_account(&a.pubkey)))
        .collect()
}
fn dislocate_bison(svm: &mut LiteSVM) {
    let address = instruction("BisonFi_sell").accounts[12].pubkey;
    let mut market = svm.get_account(&address).unwrap();
    let price = u128::from_le_bytes(market.data[832..848].try_into().unwrap());
    market.data[832..848].copy_from_slice(&(price.checked_mul(120).unwrap() / 100).to_le_bytes());
    svm.set_account(address, market).unwrap();
}

#[test]
fn the_real_router_rejects_unprofitable_cycles_without_partial_settlement() {
    for (entry, exit) in [
        ("HumidiFi_buy", "BisonFi_sell"),
        ("BisonFi_buy", "HumidiFi_sell"),
    ] {
        let (mut svm, owner) = world();
        let ix = cycle(entry, exit, 1);
        let before = state(&svm, &ix);
        let error = send(&mut svm, &owner, ix.clone()).unwrap_err();
        assert!(error.contains("Custom(6001)"), "{error}");
        assert_eq!(state(&svm, &ix), before);
    }
}

#[test]
fn the_real_router_consumes_actual_intermediate_output_and_enforces_the_floor() {
    let (mut svm, owner) = world();
    dislocate_bison(&mut svm);
    let ix = cycle("HumidiFi_buy", "BisonFi_sell", 1);
    let settlement = ix.accounts[1].pubkey;
    let intermediate = instruction("HumidiFi_buy").accounts[2].pubkey;
    let units = send(&mut svm, &owner, ix.clone()).unwrap();
    let profit = amount(&svm, settlement).checked_sub(INITIAL).unwrap();
    assert!(profit > 0);
    assert_eq!(amount(&svm, intermediate), INITIAL);
    assert!(units <= 1_400_000);
    for (floor, succeeds) in [(profit, true), (profit + 1, false)] {
        let (mut svm, owner) = world();
        dislocate_bison(&mut svm);
        let ix = cycle("HumidiFi_buy", "BisonFi_sell", floor);
        let before = state(&svm, &ix);
        let result = send(&mut svm, &owner, ix.clone());
        assert_eq!(result.is_ok(), succeeds, "{result:?}");
        if !succeeds {
            assert_eq!(state(&svm, &ix), before);
        }
    }
}

#[test]
fn a_bison_successful_no_op_rolls_back_the_completed_first_hop() {
    let (mut svm, owner) = world();
    dislocate_bison(&mut svm);
    let address = instruction("BisonFi_sell").accounts[12].pubkey;
    let mut market = svm.get_account(&address).unwrap();
    let slot = fixture()["bank_slot"].as_u64().unwrap();
    // The maker controls the threshold. Age far beyond any observed tolerance.
    market.data[72..80].copy_from_slice(&(slot - 1_000_000).to_le_bytes());
    svm.set_account(address, market).unwrap();
    let ix = cycle("HumidiFi_buy", "BisonFi_sell", 1);
    let before = state(&svm, &ix);
    let error = send(&mut svm, &owner, ix.clone()).unwrap_err();
    assert!(
        error.contains("BiSoNHVpsVZW2F7rx2eQ59yQwKxzU5NvBcmKshCSUypi success"),
        "{error}"
    );
    assert!(error.contains("Custom(6001)"), "{error}");
    assert_eq!(state(&svm, &ix), before);
}

// Fixture-approved bindings. Production must source this allowlist from host policy.
fn auxiliary(name: &str) -> mtx_kit::protocols::propamm::router::Auxiliary {
    use mtx_kit::protocols::propamm::router::Auxiliary;
    let accounts = instruction(name).accounts;
    if name.starts_with("BisonFi") {
        Auxiliary::BisonFi {
            accounts: [22, 25].map(|index| accounts[index].pubkey),
        }
    } else {
        Auxiliary::HumidiFi {
            accounts: [23, 24, 26, 27, 28, 29, 30].map(|index| accounts[index].pubkey),
        }
    }
}

fn validate(
    name: &str,
    instruction: Instruction,
) -> Result<mtx_kit::protocols::propamm::router::Leg, mtx_kit::protocols::propamm::router::Error> {
    let original = self::instruction(name);
    let address = original.accounts[12].pubkey;
    let account = &fixture()["accounts"][address.to_string()];
    let market = mtx_kit::protocols::propamm::Market::decode(
        &key(account["owner"].as_str().unwrap()),
        &bytes(&account["data"][0]),
    )
    .unwrap();
    mtx_kit::protocols::propamm::router::Leg::validate(
        instruction,
        address,
        &market,
        key(fixture()["owner"].as_str().unwrap()),
        auxiliary(name),
    )
}

#[test]
fn router_rejects_account_substitution_and_privilege_escalation() {
    for name in [
        "BisonFi_buy",
        "BisonFi_sell",
        "HumidiFi_buy",
        "HumidiFi_sell",
    ] {
        let original = instruction(name);
        for index in 0..original.accounts.len() {
            let mut changed = original.clone();
            changed.accounts[index].pubkey = Pubkey::new_from_array([99; 32]);
            assert!(validate(name, changed).is_err(), "{name}: account {index}");
            let mut changed = original.clone();
            changed.accounts[index].is_signer = !changed.accounts[index].is_signer;
            assert!(validate(name, changed).is_err(), "{name}: signer {index}");
            let mut changed = original.clone();
            changed.accounts[index].is_writable = !changed.accounts[index].is_writable;
            assert!(validate(name, changed).is_err(), "{name}: writable {index}");
        }
        let mut changed = original.clone();
        changed.accounts.push(original.accounts[0].clone());
        assert!(validate(name, changed).is_err());
        let mut changed = original;
        changed.program_id = Pubkey::default();
        assert!(validate(name, changed).is_err());
    }
}

#[test]
fn router_rejects_truncated_unknown_fee_and_split_route_encodings() {
    for name in ["BisonFi_buy", "HumidiFi_sell"] {
        let original = instruction(name);
        for length in 0..original.data.len() {
            let mut changed = original.clone();
            changed.data.truncate(length);
            assert!(validate(name, changed).is_err(), "{name}: length {length}");
        }
        let mut changed = original.clone();
        changed.data.push(0);
        assert!(validate(name, changed).is_err());
        for index in (0..8)
            .chain(24..35)
            .chain(original.data.len() - 5..original.data.len())
        {
            let mut changed = original.clone();
            changed.data[index] ^= 0xff;
            assert!(validate(name, changed).is_err(), "{name}: byte {index}");
        }
    }
}

#[test]
fn router_enforces_slot_windows_cycle_identity_and_checked_profit() {
    use mtx_kit::protocols::propamm::router::Error;
    let entry = leg("HumidiFi_buy");
    let exit = leg("BisonFi_sell");
    let data = instruction("HumidiFi_buy").data;
    let first = u64::from_le_bytes(data[51..59].try_into().unwrap());
    let last = u64::from_le_bytes(data[59..67].try_into().unwrap());
    for slot in [first, last] {
        assert!(entry.cycle(&exit, 1, 0, 1, slot).is_ok());
    }
    for slot in [first - 1, last + 1] {
        assert_eq!(entry.cycle(&exit, 1, 0, 1, slot), Err(Error::Expired));
    }
    for (input, cost, profit) in [
        (0, 0, 1),
        (1, 0, 0),
        (u64::MAX, 0, 1),
        (1, u64::MAX, 1),
        (1, 0, u64::MAX),
    ] {
        assert_eq!(
            entry.cycle(&exit, input, cost, profit, first),
            Err(Error::Bounds)
        );
    }
    assert_eq!(
        entry.cycle(
            &leg("HumidiFi_sell"),
            1,
            0,
            1,
            fixture()["bank_slot"].as_u64().unwrap()
        ),
        Err(Error::Cycle)
    );
    assert_eq!(
        entry.cycle(&leg("BisonFi_buy"), 1, 0, 1, first),
        Err(Error::Cycle)
    );
    let mut changed = instruction("HumidiFi_buy");
    changed.data[51..59].copy_from_slice(&(last + 1).to_le_bytes());
    assert!(matches!(
        validate("HumidiFi_buy", changed),
        Err(Error::Encoding)
    ));
    let cycle = entry.cycle(&exit, 100, 10, 2, first).unwrap();
    assert_eq!(
        u64::from_le_bytes(cycle.data[16..24].try_into().unwrap()),
        112
    );
}

#[test]
fn a_failed_cycle_cannot_consume_an_existing_intermediate_position() {
    let (mut svm, owner) = world();
    dislocate_bison(&mut svm);
    let address = instruction("BisonFi_sell").accounts[12].pubkey;
    let mut market = svm.get_account(&address).unwrap();
    let slot = fixture()["bank_slot"].as_u64().unwrap();
    market.data[72..80].copy_from_slice(&(slot - 1_000_000).to_le_bytes());
    svm.set_account(address, market).unwrap();
    for initial in [0_u64, 1, INITIAL] {
        // Fresh blockhash prevents the identical-message replay guard masking
        // the settlement check as we vary the pre-existing intermediate funds.
        svm.expire_blockhash();
        let intermediate = instruction("HumidiFi_buy").accounts[2].pubkey;
        let mut account = svm.get_account(&intermediate).unwrap();
        account.data[64..72].copy_from_slice(&initial.to_le_bytes());
        svm.set_account(intermediate, account).unwrap();
        let cycle = cycle("HumidiFi_buy", "BisonFi_sell", 1);
        let before = state(&svm, &cycle);
        let error = send(&mut svm, &owner, cycle.clone()).unwrap_err();
        assert!(error.contains("Custom(6001)"), "{error}");
        assert_eq!(state(&svm, &cycle), before);
    }
}

#[test]
fn humidifi_rejects_unknown_authorization_versions() {
    for index in 35..51 {
        let mut changed = instruction("HumidiFi_buy");
        changed.data[index] ^= 0xff;
        assert!(
            validate("HumidiFi_buy", changed).is_err(),
            "authorization byte {index}"
        );
    }
}
