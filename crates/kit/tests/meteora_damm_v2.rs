#![cfg(feature = "meteora-damm-v2-venue")]
use std::io::Read;

use mtx_kit::protocols::meteora::damm_v2::{self as damm, Direction, Pool};
use serde::Deserialize;
#[derive(Deserialize)]
struct Vector {
    pool_hex: String,
    slot: u64,
    timestamp_s: u64,
    input: u64,
    a_to_b: bool,
    expected: Option<Expected>,
}
#[derive(Deserialize)]
struct Expected {
    out: u64,
    fee: u64,
}
fn vectors() -> Vec<Vector> {
    let compressed = include_bytes!("fixtures/meteora-damm-v2/quotes.json.gz");
    let mut json = String::new();
    flate2::read::GzDecoder::new(&compressed[..])
        .take(1_000_000)
        .read_to_string(&mut json)
        .unwrap();
    serde_json::from_str(&json).unwrap()
}
fn bytes(hex: &str) -> Vec<u8> {
    hex.as_bytes()
        .chunks_exact(2)
        .map(|b| u8::from_str_radix(std::str::from_utf8(b).unwrap(), 16).unwrap())
        .collect()
}
#[test]
fn quotes_match_pinned_meteora_sdk() {
    let vectors = vectors();
    assert_eq!(vectors.len(), 240);
    for (index, v) in vectors.iter().enumerate() {
        let pool = Pool::decode(&damm::PROGRAM_ID, &bytes(&v.pool_hex)).unwrap();
        let direction = if v.a_to_b {
            Direction::AToB
        } else {
            Direction::BToA
        };
        let actual = damm::quote_exact_in(&pool, direction, v.input, v.slot, v.timestamp_s);
        match &v.expected {
            Some(expected) => {
                let actual = actual.unwrap_or_else(|e| panic!("vector {index}: {e}"));
                assert_eq!(actual.amount_out, expected.out, "vector {index}");
                assert_eq!(actual.trading_fee, expected.fee, "vector {index}");
            }
            None => assert!(actual.is_err(), "vector {index}"),
        }
    }
}
/// Advancing a concentrated pool by a swap prices the next swap from where
/// the first left it: the same swap again gets less, and a swap back gets
/// about what went in, less two fees.
#[test]
fn an_advanced_pool_prices_the_next_swap_where_the_last_left_it() {
    let mut advanced_count = 0;
    for v in vectors().iter().filter(|v| v.expected.is_some()) {
        let pool = Pool::decode(&damm::PROGRAM_ID, &bytes(&v.pool_hex)).unwrap();
        let direction = if v.a_to_b {
            Direction::AToB
        } else {
            Direction::BToA
        };
        let first = damm::quote_exact_in(&pool, direction, v.input, v.slot, v.timestamp_s).unwrap();
        let mut after = pool.clone();
        match damm::advance(&mut after, direction, &first) {
            Ok(()) => advanced_count += 1,
            Err(damm::Error::Unsupported) => {
                assert_eq!(pool.collect_fee(), damm::CollectFee::Compounding);
                continue;
            }
            Err(e) => panic!("advance: {e}"),
        }
        match direction {
            Direction::AToB => assert!(after.sqrt_price() <= pool.sqrt_price()),
            Direction::BToA => assert!(after.sqrt_price() >= pool.sqrt_price()),
        }
        if let Ok(second) = damm::quote_exact_in(&after, direction, v.input, v.slot, v.timestamp_s)
        {
            assert!(
                second.amount_out <= first.amount_out,
                "the same swap again gets no more"
            );
        }
    }
    assert!(
        advanced_count > 50,
        "most fixture pools are concentrated: {advanced_count}"
    );
}
#[test]
fn rejects_bad_layout_owner_modes_and_activation() {
    let data = bytes(&vectors()[1].pool_hex);
    assert!(Pool::decode(&solana_pubkey::Pubkey::new_unique(), &data).is_err());
    for length in [0, 8, 500, 1111] {
        assert!(Pool::decode(&damm::PROGRAM_ID, &data[..length]).is_err());
    }
    for (offset, value) in [
        (0, 0),
        (480, 2),
        (481, 2),
        (482, 2),
        (484, 3),
        (486, 2),
        (696, 2),
        (16, 5),
    ] {
        let mut bad = data.clone();
        bad[offset] = value;
        assert!(
            Pool::decode(&damm::PROGRAM_ID, &bad).is_err(),
            "offset {offset}"
        );
    }
    let mut disabled = data.clone();
    disabled[481] = 1;
    let pool = Pool::decode(&damm::PROGRAM_ID, &disabled).unwrap();
    assert_eq!(
        damm::quote_exact_in(&pool, Direction::AToB, 1000, 130, 1000),
        Err(damm::Error::Inactive)
    );
    let pool = Pool::decode(&damm::PROGRAM_ID, &data).unwrap();
    assert_eq!(
        damm::quote_exact_in(&pool, Direction::AToB, 1000, 99, 1000),
        Err(damm::Error::Inactive)
    );
}

use damm::{AccountView, Limits, Observation, Snapshot};
use mtx_kit::token::{TOKEN_2022_PROGRAM_ID, TOKEN_PROGRAM_ID};
use solana_pubkey::Pubkey;
struct Fixture {
    pool: Vec<u8>,
    mints: [Vec<u8>; 2],
    vaults: [Vec<u8>; 2],
}
impl Fixture {
    fn new() -> Self {
        let pool = bytes(&vectors()[1].pool_hex);
        let mints = std::array::from_fn(|_| {
            let mut b = vec![0; 82];
            b[44] = 6;
            b[45] = 1;
            b
        });
        let vaults = std::array::from_fn(|i| {
            let mut b = vec![0; 165];
            b[..32].copy_from_slice(&[i as u8 + 1; 32]);
            b[32..64].copy_from_slice(damm::ix::authority().as_ref());
            b[64..72].copy_from_slice(&1_000_000_000u64.to_le_bytes());
            b[108] = 1;
            b
        });
        Self {
            pool,
            mints,
            vaults,
        }
    }
    fn snapshot(&self) -> Result<Snapshot, damm::Error> {
        self.snapshot_at(130, 130)
    }
    fn snapshot_at(&self, mint_slot: u64, clock_slot: u64) -> Result<Snapshot, damm::Error> {
        let pool = AccountView {
            address: Pubkey::new_from_array([9; 32]),
            owner: damm::PROGRAM_ID,
            data: &self.pool,
            slot: 130,
        };
        let mints = std::array::from_fn(|i| AccountView {
            address: Pubkey::new_from_array([i as u8 + 1; 32]),
            owner: if self.pool[482 + i] == 0 {
                TOKEN_PROGRAM_ID
            } else {
                TOKEN_2022_PROGRAM_ID
            },
            data: &self.mints[i],
            slot: mint_slot,
        });
        let vaults = std::array::from_fn(|i| AccountView {
            address: Pubkey::new_from_array([i as u8 + 3; 32]),
            owner: mints[i].owner,
            data: &self.vaults[i],
            slot: 130,
        });
        Snapshot::validate(
            pool,
            mints,
            vaults,
            Observation {
                slot: clock_slot,
                timestamp_s: 1000,
            },
        )
    }
}
fn limits() -> Limits {
    Limits {
        require_immutable_mints: true,
        input_max: 10_000,
        output_min: 1,
        fee_numerator_max: 50_000_000,
        slippage_bps_max: 100,
        age_slots_max: 2,
        age_seconds_max: 1,
    }
}
#[test]
fn plans_bind_identity_threshold_age_and_inventory() {
    let fixture = Fixture::new();
    let snap = fixture.snapshot().unwrap();
    let now = snap.observation();
    let wallet = Pubkey::new_unique();
    let plan = snap
        .plan(wallet, Direction::AToB, 1000, 1000, limits(), now)
        .unwrap();
    let ix = plan.instruction(&snap, now, 1000).unwrap();
    assert_eq!(ix.data.len(), 25);
    assert_eq!(ix.accounts.len(), 14);
    assert_eq!(ix.accounts[8].pubkey, wallet);
    assert!(ix.accounts[8].is_signer);
    assert_eq!(
        u64::from_le_bytes(ix.data[16..24].try_into().unwrap()),
        plan.minimum_output()
    );
    assert_eq!(ix.data[24], 0);
    assert_eq!(ix.accounts[11].pubkey, damm::PROGRAM_ID);
    assert!(plan.instruction(&snap, now, 999).is_err());
    for bad in [
        Observation { slot: 129, ..now },
        Observation { slot: 133, ..now },
        Observation {
            timestamp_s: 1002,
            ..now
        },
        Observation {
            timestamp_s: 999,
            ..now
        },
    ] {
        assert!(plan.instruction(&snap, bad, 1000).is_err());
    }
    for bound in [
        Limits {
            output_min: u64::MAX,
            ..limits()
        },
        Limits {
            input_max: 999,
            ..limits()
        },
        Limits {
            fee_numerator_max: 1,
            ..limits()
        },
        Limits {
            slippage_bps_max: 10_000,
            ..limits()
        },
    ] {
        assert!(
            snap.plan(wallet, Direction::AToB, 1000, 1000, bound, now)
                .is_err()
        );
    }
    let mut changed = Fixture::new();
    changed.pool[8..16].copy_from_slice(&400_000_000u64.to_le_bytes());
    assert!(
        plan.instruction(&changed.snapshot().unwrap(), now, 1000)
            .is_err()
    );
}
#[test]
fn token_behavior_and_real_vault_liquidity_fail_closed() {
    let mut fixture = Fixture::new();
    fixture.vaults[1][64..72].copy_from_slice(&1u64.to_le_bytes());
    let snap = fixture.snapshot().unwrap();
    assert!(
        snap.plan(
            Pubkey::new_unique(),
            Direction::AToB,
            1000,
            1000,
            limits(),
            snap.observation()
        )
        .is_err()
    );
    let mut fixture = Fixture::new();
    fixture.vaults[0][108] = 2;
    assert!(fixture.snapshot().is_err());
    let mut fixture = Fixture::new();
    fixture.vaults[0][0] = 99;
    assert!(fixture.snapshot().is_err());
    let mut fixture = Fixture::new();
    fixture.pool[482] = 1;
    fixture.mints[0].resize(166, 0);
    fixture.mints[0][165] = 1;
    // Metadata pointer, no authority or pointer. Metadata does not change transfers.
    fixture.mints[0].extend_from_slice(&[18, 0, 64, 0]);
    fixture.mints[0].extend_from_slice(&[0; 64]);
    assert!(fixture.snapshot().is_ok());
    // Unknown extensions must never pass a metadata-only allowlist.
    fixture.mints[0][166] = 250;
    assert_eq!(fixture.snapshot(), Err(damm::Error::Unsupported));
    let mut fixture = Fixture::new();
    fixture.mints[0][0] = 1;
    let snap = fixture.snapshot().unwrap();
    assert!(
        snap.plan(
            Pubkey::new_unique(),
            Direction::AToB,
            1000,
            1000,
            limits(),
            snap.observation()
        )
        .is_err()
    );
    assert!(
        snap.plan(
            Pubkey::new_unique(),
            Direction::AToB,
            1000,
            1000,
            Limits {
                require_immutable_mints: false,
                ..limits()
            },
            snap.observation()
        )
        .is_ok()
    );
}

/// Run against an isolated Surfpool 1.9.0 fork, never a public/mainnet endpoint:
/// MTX_METEORA_FORK_URL=http://127.0.0.1:18879 cargo test -p mtx-kit
/// --no-default-features --features meteora-damm-v2 --test meteora_damm_v2
/// fork_round_trip -- --ignored --nocapture
#[cfg(feature = "meteora-damm-v2")]
#[test]
#[ignore = "requires an isolated Surfpool fork with cheatcodes"]
fn fork_round_trip() {
    use mtx_kit::chain::RpcChainClient;
    use solana_commitment_config::CommitmentConfig;
    use solana_compute_budget_interface::ComputeBudgetInstruction;
    use solana_keypair::Keypair;
    use solana_rpc_client::rpc_client::RpcClient;
    use solana_rpc_client_api::request::RpcRequest;
    use solana_signer::Signer;
    use solana_transaction::Transaction;
    let url = std::env::var("MTX_METEORA_FORK_URL").expect("explicit local fork URL");
    let endpoint: std::net::SocketAddr = url
        .strip_prefix("http://")
        .expect("local HTTP endpoint")
        .parse()
        .expect("literal address and port only");
    assert!(
        endpoint.ip().is_loopback() && endpoint.port() != 0,
        "never fund or sign on a remote endpoint"
    );
    let rpc = RpcClient::new_with_timeout_and_commitment(
        url.clone(),
        std::time::Duration::from_secs(15),
        CommitmentConfig::confirmed(),
    );
    let chain = RpcChainClient::with_timeout(&url, std::time::Duration::from_secs(15));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    // Public SOL/USDC fixture selected by Surfpool's Meteora README, unrelated to operators.
    let address: Pubkey = "8Pm2kZpnxD3hoMmt4bjStX2Pw2Z9abpbHzZxMPqxPmie"
        .parse()
        .unwrap();
    let initial = runtime.block_on(damm::read::read(&chain, address)).unwrap();
    let trader = Keypair::new();
    let wallet = trader.pubkey();
    let cheat = |method: &'static str, params: serde_json::Value| {
        let _: serde_json::Value = rpc.send(RpcRequest::Custom { method }, params).unwrap();
    };
    cheat(
        "surfnet_setAccount",
        serde_json::json!([wallet.to_string(),{"lamports":10_000_000_000u64}]),
    );
    for mint in initial.pool().mints() {
        let program = rpc.get_account(&mint).unwrap().owner;
        cheat(
            "surfnet_setTokenAccount",
            serde_json::json!([wallet.to_string(),mint.to_string(),{"amount":1_000_000_000_000u64},program.to_string()]),
        );
    }
    let balance = |mint: Pubkey| {
        let program = rpc.get_account(&mint).unwrap().owner;
        let account = mtx_kit::token::associated_token_address(&wallet, &mint, &program);
        rpc.get_token_account_balance(&account)
            .unwrap()
            .amount
            .parse::<u64>()
            .unwrap()
    };
    // The public pool can sit at its lower range boundary. Fund the quote side
    // first on this isolated fork before testing the reverse direction.
    for direction in [Direction::BToA, Direction::AToB] {
        let amounts = match direction {
            Direction::BToA => [1000, 100_000, 10_000_000],
            Direction::AToB => [1000, 100_000, 1_000_000],
        };
        for amount in amounts {
            for exact_output in [false, true] {
                let snapshot = runtime
                    .block_on(damm::read::read_known(&chain, address, initial.pool()))
                    .unwrap();
                let now = snapshot.observation();
                let mints = snapshot.pool().mints();
                let before = mints.map(balance);
                let quote = (if exact_output {
                    damm::quote_exact_out
                } else {
                    damm::quote_exact_in
                })(
                    snapshot.pool(),
                    direction,
                    amount,
                    now.slot,
                    now.timestamp_s,
                )
                .unwrap_or_else(|error|panic!("{direction:?} amount={amount} exact_output={exact_output}: {error}; pool={:?}",snapshot.pool()));
                let limits = Limits {
                    require_immutable_mints: false,
                    input_max: quote.amount_in,
                    output_min: quote.amount_out,
                    fee_numerator_max: quote.fee_numerator,
                    slippage_bps_max: 0,
                    age_slots_max: 0,
                    age_seconds_max: 0,
                };
                let instruction = if exact_output {
                    snapshot
                        .plan_exact_out(
                            wallet,
                            direction,
                            amount,
                            before[direction.input_index()],
                            limits,
                            now,
                        )
                        .unwrap()
                        .instruction(&snapshot, now, before[direction.input_index()])
                        .unwrap()
                } else {
                    snapshot
                        .plan(
                            wallet,
                            direction,
                            amount,
                            before[direction.input_index()],
                            limits,
                            now,
                        )
                        .unwrap()
                        .instruction(&snapshot, now, before[direction.input_index()])
                        .unwrap()
                };
                let mut impossible = instruction.clone();
                let rejected_threshold = if exact_output { 0_u64 } else { u64::MAX };
                impossible.data[16..24].copy_from_slice(&rejected_threshold.to_le_bytes());
                let rejected = Transaction::new_signed_with_payer(
                    &[impossible],
                    Some(&wallet),
                    &[&trader],
                    rpc.get_latest_blockhash().unwrap(),
                );
                assert!(
                    rpc.simulate_transaction(&rejected)
                        .unwrap()
                        .value
                        .err
                        .is_some(),
                    "on-chain input/output bound must bind"
                );
                assert_eq!(
                    mints.map(balance),
                    before,
                    "simulation cannot consume inventory"
                );
                let instructions = [
                    ComputeBudgetInstruction::set_compute_unit_limit(100_000),
                    instruction,
                ];
                let tx = Transaction::new_signed_with_payer(
                    &instructions,
                    Some(&wallet),
                    &[&trader],
                    rpc.get_latest_blockhash().unwrap(),
                );
                let simulation = rpc.simulate_transaction(&tx).unwrap();
                assert!(
                    simulation.value.err.is_none(),
                    "{:?}",
                    simulation.value.logs
                );
                rpc.send_and_confirm_transaction(&tx).unwrap();
                let after = mints.map(balance);
                assert_eq!(
                    before[direction.input_index()] - after[direction.input_index()],
                    quote.amount_in
                );
                assert_eq!(
                    after[direction.output_index()] - before[direction.output_index()],
                    quote.amount_out
                );
                println!(
                    "{direction:?} exact_output={exact_output}: exact wallet deltas; simulation units {:?}",
                    simulation.value.units_consumed
                );
            }
        }
    }
    // Mirror Surfpool's pool-state and pool-fees templates with pinned ABI offsets.
    // Always restore before asserting, so a refused scenario cannot poison the fork.
    let original = rpc.get_account(&address).unwrap().data;
    for (offset, replacement) in [(481, vec![1]), (8, 990_000_000u64.to_le_bytes().to_vec())] {
        let mut changed = original.clone();
        changed[offset..offset + replacement.len()].copy_from_slice(&replacement);
        let update = |data: &[u8]| {
            let hex: String = data.iter().map(|byte| format!("{byte:02x}")).collect();
            cheat(
                "surfnet_setAccount",
                serde_json::json!([address.to_string(), {"data": hex}]),
            );
        };
        update(&changed);
        let result = runtime.block_on(damm::read::read_known(&chain, address, initial.pool()));
        let refused = result.and_then(|snapshot| {
            snapshot
                .plan(
                    wallet,
                    Direction::AToB,
                    1000,
                    1000,
                    Limits {
                        require_immutable_mints: false,
                        ..limits()
                    },
                    snapshot.observation(),
                )
                .map_err(|error| mtx_kit::chain::ChainError::Decode {
                    what: "fault plan",
                    detail: error.to_string(),
                })
        });
        update(&original);
        assert!(
            refused.is_err(),
            "fault at offset {offset} must refuse execution"
        );
    }
}

#[test]
fn snapshot_rejects_mixed_banks_and_out_of_context_clock() {
    let fixture = Fixture::new();
    assert!(fixture.snapshot_at(130, 130).is_ok());
    assert!(fixture.snapshot_at(130, 131).is_ok());
    for clock in [0, 129, 132, u64::MAX] {
        assert_eq!(
            fixture.snapshot_at(130, clock),
            Err(damm::Error::Observation)
        );
    }
    for mint in [0, 129, 131, u64::MAX] {
        assert_eq!(
            fixture.snapshot_at(mint, 130),
            Err(damm::Error::Observation)
        );
    }
}

#[test]
fn exact_output_quotes_match_pinned_meteora_sdk() {
    let compressed = include_bytes!("fixtures/meteora-damm-v2/quotes-exact-out.json.gz");
    let mut json = String::new();
    flate2::read::GzDecoder::new(&compressed[..])
        .take(1_000_000)
        .read_to_string(&mut json)
        .unwrap();
    let vectors: Vec<Vector> = serde_json::from_str(&json).unwrap();
    assert_eq!(vectors.len(), 240);
    for (index, v) in vectors.iter().enumerate() {
        let pool = Pool::decode(&damm::PROGRAM_ID, &bytes(&v.pool_hex)).unwrap();
        let direction = if v.a_to_b {
            Direction::AToB
        } else {
            Direction::BToA
        };
        let actual = damm::quote_exact_out(&pool, direction, v.input, v.slot, v.timestamp_s);
        match &v.expected {
            Some(expected) => {
                let actual = actual.unwrap_or_else(|error| panic!("vector {index}: {error}"));
                assert_eq!(actual.amount_in, expected.out, "input vector {index}");
                assert_eq!(actual.amount_out, v.input, "output vector {index}");
                assert_eq!(actual.trading_fee, expected.fee, "fee vector {index}");
            }
            None => assert!(actual.is_err(), "vector {index}"),
        }
    }
}

#[test]
fn exact_output_plans_bind_maximum_spend_and_reject_adverse_changes() {
    let fixture = Fixture::new();
    let snapshot = fixture.snapshot().unwrap();
    let now = snapshot.observation();
    let wallet = Pubkey::new_unique();
    let plan = snapshot
        .plan_exact_out(wallet, Direction::AToB, 1000, 10_000, limits(), now)
        .unwrap();
    let instruction = plan.instruction(&snapshot, now, 10_000).unwrap();
    assert_eq!(instruction.data[24], 2);
    assert_eq!(
        u64::from_le_bytes(instruction.data[8..16].try_into().unwrap()),
        1000
    );
    assert_eq!(
        u64::from_le_bytes(instruction.data[16..24].try_into().unwrap()),
        plan.maximum_input()
    );
    assert!(plan.maximum_input() >= plan.quote().amount_in);
    assert!(
        plan.instruction(&snapshot, now, plan.maximum_input() - 1)
            .is_err()
    );
    assert!(
        plan.instruction(
            &snapshot,
            Observation {
                slot: now.slot + 3,
                ..now
            },
            10_000
        )
        .is_err()
    );
    let mut changed = Fixture::new();
    changed.pool[8..16].copy_from_slice(&400_000_000u64.to_le_bytes());
    assert!(
        plan.instruction(&changed.snapshot().unwrap(), now, 10_000)
            .is_err()
    );
    for bad in [
        Limits {
            input_max: 1,
            ..limits()
        },
        Limits {
            fee_numerator_max: 1,
            ..limits()
        },
        Limits {
            slippage_bps_max: 10_000,
            ..limits()
        },
    ] {
        assert!(
            snapshot
                .plan_exact_out(wallet, Direction::AToB, 1000, 10_000, bad, now)
                .is_err()
        );
    }
}
