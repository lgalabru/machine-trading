//! Meteora DLMM quotes against mainnet swaps: each case is a pair's
//! accounts read at one slot and the first swap that landed on the pair
//! after it, so the quote from those accounts at the swap's own block time
//! must give what the program did, to the atom (`fixtures/meteora-dlmm`).
#![cfg(feature = "meteora-dlmm-venue")]
use std::{collections::HashMap, io::Read};

use base64::Engine as _;
use mtx_kit::{
    protocols::meteora::dlmm::{self, BinArray, Bins, Direction, LbPair},
    token::{Mint, Transfers},
};
use serde::Deserialize;
use solana_pubkey::Pubkey;

/// Bytes a fixture may decompress to.
const FIXTURE_BYTES_MAX: u64 = 64_000_000;

/// Mainnet's epochs: a fixed 432,000 slots each, with no warm-up.
const MAINNET_SLOTS_PER_EPOCH: u64 = 432_000;

#[derive(Deserialize)]
pub struct Case {
    pub pair: String,
    pub swap_slot: u64,
    pub block_time: i64,
    pub signature: String,
    pub event: Event,
    pub accounts: HashMap<String, Option<Account>>,
}

#[derive(Deserialize)]
pub struct Account {
    pub owner: String,
    pub data: String,
}

/// The program's `Swap2Evt`, which every swap emits.
#[derive(Deserialize)]
pub struct Event {
    pub start_bin_id: i32,
    pub end_bin_id: i32,
    pub amount_in: u64,
    pub amount_left: u64,
    pub amount_out: u64,
    pub swap_for_y: u8,
    pub mm_fee: u64,
    /// Net of the host's cut when the swap named a host fee account.
    pub protocol_fee: u64,
    pub host_fee: u64,
}

/// Every case: swaps on pairs of any mints, then swaps on pairs with a
/// Token-2022 transfer-fee mint.
pub fn cases() -> Vec<Case> {
    let mut cases = decompress(include_bytes!("fixtures/meteora-dlmm/swaps.json.gz"));
    cases.extend(decompress(include_bytes!(
        "fixtures/meteora-dlmm/token-2022.json.gz"
    )));
    cases
}

fn decompress(compressed: &[u8]) -> Vec<Case> {
    let mut json = String::new();
    flate2::read::GzDecoder::new(compressed)
        .take(FIXTURE_BYTES_MAX)
        .read_to_string(&mut json)
        .unwrap();
    serde_json::from_str(&json).unwrap()
}

fn mint(case: &Case, address: &Pubkey) -> Mint {
    let account = case.accounts[&address.to_string()].as_ref().unwrap();
    Mint::decode(&account.owner.parse().unwrap(), &data(account)).unwrap()
}

/// The transfer fees the swap paid, at the epoch of its slot.
fn transfers(case: &Case, pair: &LbPair, direction: Direction) -> Transfers {
    let (x, y) = (
        mint(case, &pair.token_x_mint),
        mint(case, &pair.token_y_mint),
    );
    let epoch = case.swap_slot / MAINNET_SLOTS_PER_EPOCH;
    match direction {
        Direction::XToY => Transfers::at(&x, &y, epoch),
        Direction::YToX => Transfers::at(&y, &x, epoch),
    }
}

fn data(account: &Account) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(&account.data)
        .unwrap()
}

/// The pair and the bin arrays read with it, an absent one as empty.
pub fn state(case: &Case) -> (LbPair, Bins) {
    let address: Pubkey = case.pair.parse().unwrap();
    let pair = LbPair::decode(&data(case.accounts[&case.pair].as_ref().unwrap())).unwrap();
    let mut arrays: Vec<BinArray> = Vec::new();
    for index in dlmm::bin_arrays_around(&pair, 3) {
        let key = dlmm::ix::bin_array_address(&address, index).to_string();
        arrays.push(match case.accounts.get(&key) {
            Some(Some(account)) => BinArray::decode(&data(account)).unwrap(),
            _ => BinArray::empty(address, index),
        });
    }
    (pair, Bins { arrays })
}

/// Why a case is refused rather than quoted, if it is.
fn refusal(case: &Case, pair: &LbPair) -> Option<&'static str> {
    for address in [pair.token_x_mint, pair.token_y_mint] {
        if dlmm::check_mint(&mint(case, &address)).is_err() {
            return Some("a refused Token-2022 mint");
        }
    }
    if pair.parameters.collect_fee_mode != 0 {
        return Some("a fee collection mode");
    }
    None
}

#[test]
fn quotes_match_mainnet_swaps_to_the_atom() {
    let cases = cases();
    let mut exact = 0;
    let (mut multi_bin, mut variable_fee, mut each_way, mut protocol) = (0, 0, [0, 0], 0);
    // Cases by the time since the pair last moved: within its filter period
    // (references kept), before its decay period (decayed), or past it (reset).
    let mut decay = [0usize; 3];
    // Exact cases that paid a Token-2022 transfer fee, on the input or the
    // output, and those whose fee hit its maximum.
    let (mut fee_in, mut fee_out, mut fee_capped, mut fee_swaps) = (0, 0, 0, 0);
    let mut refused: HashMap<&str, usize> = HashMap::new();
    for case in &cases {
        let (pair, bins) = state(case);
        let at = &case.signature;
        let direction = if case.event.swap_for_y == 1 {
            Direction::XToY
        } else {
            Direction::YToX
        };
        assert_eq!(
            pair.active_id, case.event.start_bin_id,
            "{at}: the snapshot is the swap's start"
        );
        if let Some(reason) = refusal(case, &pair) {
            *refused.entry(reason).or_default() += 1;
            continue;
        }
        let spent = case.event.amount_in - case.event.amount_left;
        let charged = transfers(case, &pair, direction);
        let quote = dlmm::quote_exact_in(
            &pair,
            &bins,
            direction,
            spent,
            &charged,
            case.swap_slot,
            case.block_time,
        );
        let quote = match quote {
            Ok(quote) => quote,
            Err(dlmm::Error::Unsupported) => {
                // The only other refusal: a bin on the path with limit orders.
                *refused.entry("a limit-order bin").or_default() += 1;
                continue;
            }
            Err(e) => panic!("{at}: {e}"),
        };
        let protocol_fee = case.event.protocol_fee + case.event.host_fee;
        // The event reports what left the bins, before the output's fee.
        assert_eq!(quote.amount_out_sent, case.event.amount_out, "{at}: out");
        assert_eq!(
            quote.amount_out,
            charged.output_received(quote.amount_out_sent)
        );
        let pays = |fee: Option<mtx_kit::token::TransferFee>, amount: u64| {
            fee.map_or(0, |fee| fee.fee(amount))
        };
        let (cut_in, cut_out) = (
            pays(charged.input, spent),
            pays(charged.output, quote.amount_out_sent),
        );
        fee_in += usize::from(cut_in > 0);
        fee_out += usize::from(cut_out > 0);
        fee_swaps += usize::from(cut_in > 0 || cut_out > 0);
        fee_capped += usize::from(
            charged
                .input
                .is_some_and(|fee| cut_in > 0 && cut_in == fee.maximum_fee)
                || charged
                    .output
                    .is_some_and(|fee| cut_out > 0 && cut_out == fee.maximum_fee),
        );
        assert_eq!(
            (quote.fee, quote.protocol_fee),
            (case.event.mm_fee + protocol_fee, protocol_fee),
            "{at}: fees"
        );
        assert_eq!(quote.end_bin_id, case.event.end_bin_id, "{at}: end bin");
        exact += 1;
        multi_bin += usize::from(quote.fills.len() > 1);
        variable_fee += usize::from(
            dlmm::variable_fee_rate(&pair, quote.v_parameters.volatility_accumulator) > 0,
        );
        protocol += usize::from(quote.protocol_fee > 0);
        let elapsed = case.block_time - pair.v_parameters.last_update_timestamp;
        decay[if elapsed < i64::from(pair.parameters.filter_period) {
            0
        } else if elapsed < i64::from(pair.parameters.decay_period) {
            1
        } else {
            2
        }] += 1;
        each_way[usize::from(direction == Direction::YToX)] += 1;
    }
    println!(
        "{exact} exact: {multi_bin} across bins, {variable_fee} with a variable fee, {protocol} with a protocol fee, {each_way:?} X-to-Y/Y-to-X, {decay:?} kept/decayed/reset references, {fee_swaps} paying a transfer fee ({fee_in} on the input, {fee_out} on the output, {fee_capped} at the maximum); refused {refused:?}"
    );
    assert!(fee_swaps >= 20, "Token-2022 transfer-fee swaps");
    assert!(fee_in >= 5 && fee_out >= 5, "transfer fees on both sides");
    assert!(exact >= 40, "{exact} exact cases");
    assert!(
        multi_bin >= 10 && variable_fee >= 20 && protocol >= 20,
        "coverage"
    );
    assert!(each_way[0] >= 10 && each_way[1] >= 10, "both directions");
    assert!(
        decay.iter().all(|&n| n > 0),
        "every reference branch: {decay:?}"
    );
    for reason in ["a limit-order bin", "a fee collection mode"] {
        assert!(refused.contains_key(reason), "a refused case of {reason}");
    }
}

/// Swaps on a Surfpool fork of mainnet (`MTX_SURFNET_URL`), built by
/// [`dlmm::ix::swap2`] from a quote on the fork's own accounts and clock:
/// each must move the trader's accounts by exactly the quote and leave the
/// pair's active bin, volatility state and walked bins where
/// [`dlmm::advance`] says; the same swap one atom tighter must fail.
/// `MTX_DLMM_PAIRS` lists the pairs (comma-separated).
///
/// ```text
/// surfpool start --rpc-url <mainnet> --port 18899 --no-tui --no-deploy --yes
/// MTX_SURFNET_URL=http://127.0.0.1:18899 MTX_DLMM_PAIRS=<pair>,<pair> \
///   cargo test -p mtx-kit --features meteora-dlmm --test meteora_dlmm -- --ignored --nocapture fork
/// ```
#[cfg(feature = "meteora-dlmm")]
#[test]
#[ignore = "needs a Surfpool fork of mainnet at MTX_SURFNET_URL"]
fn fork_swaps_move_exactly_the_quoted_amounts() {
    let url = std::env::var("MTX_SURFNET_URL").expect("MTX_SURFNET_URL");
    let pairs = std::env::var("MTX_DLMM_PAIRS").expect("MTX_DLMM_PAIRS");
    let fork = surfnet::Fork::new(&url);
    for pair in pairs.split(',').filter(|pair| !pair.trim().is_empty()) {
        let pair: Pubkey = pair.trim().parse().expect("pair address");
        fork.fund(&pair);
        // Fractions, in basis points, of the active bin's output side: a
        // swap inside it, then ones that walk several bins.
        for (direction, bin_bps) in [
            (Direction::XToY, 1_000),
            (Direction::YToX, 1_000),
            (Direction::XToY, 40_000),
            (Direction::YToX, 40_000),
        ] {
            println!(
                "{pair} {}",
                fork.swap_and_compare(&pair, direction, bin_bps)
            );
        }
    }
}

#[cfg(feature = "meteora-dlmm")]
mod surfnet {
    use mtx_kit::{
        protocols::meteora::dlmm::{self, BinArray, Bins, Direction, LbPair, ix},
        token::{Mint, Transfers},
    };
    use solana_commitment_config::CommitmentConfig;
    use solana_compute_budget_interface::ComputeBudgetInstruction;
    use solana_keypair::Keypair;
    use solana_pubkey::Pubkey;
    use solana_rpc_client::rpc_client::RpcClient;
    use solana_rpc_client_api::request::RpcRequest;
    use solana_signer::Signer as _;
    use solana_transaction::Transaction;

    const CLOCK: Pubkey = solana_pubkey::pubkey!("SysvarC1ock11111111111111111111111111111111");

    pub struct Fork {
        rpc: RpcClient,
        trader: Keypair,
    }

    impl Fork {
        pub fn new(url: &str) -> Self {
            let rpc =
                RpcClient::new_with_commitment(url.to_string(), CommitmentConfig::confirmed());
            let trader = Keypair::new();
            cheat(
                &rpc,
                "surfnet_setAccount",
                serde_json::json!([trader.pubkey().to_string(), {"lamports": 10_000_000_000u64}]),
            );
            Self { rpc, trader }
        }

        /// An account's data, none if it doesn't exist. The fork answers a
        /// missing account and a failed read alike, so a read is tried a
        /// few times before an account counts as missing.
        fn data(&self, key: &Pubkey) -> Option<Vec<u8>> {
            const READ_ATTEMPTS_MAX: u32 = 3;
            (0..READ_ATTEMPTS_MAX).find_map(|attempt| {
                if attempt > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(300));
                }
                self.rpc.get_account(key).ok().map(|a| a.data)
            })
        }

        fn amount(&self, key: &Pubkey) -> u64 {
            u64::from_le_bytes(
                self.data(key).expect("token account")[64..72]
                    .try_into()
                    .unwrap(),
            )
        }

        fn programs(&self, pair: &LbPair) -> ix::MintPrograms {
            let owner = |mint: &Pubkey| self.rpc.get_account(mint).expect("mint").owner;
            ix::MintPrograms {
                x: owner(&pair.token_x_mint),
                y: owner(&pair.token_y_mint),
            }
        }

        /// The transfer fees a swap `direction` on `pair` pays at `epoch`.
        fn transfers(&self, pair: &LbPair, direction: Direction, epoch: u64) -> Transfers {
            let mint = |address: &Pubkey| {
                let account = self.rpc.get_account(address).expect("mint");
                Mint::decode(&account.owner, &account.data).expect("mint")
            };
            let (x, y) = (mint(&pair.token_x_mint), mint(&pair.token_y_mint));
            match direction {
                Direction::XToY => Transfers::at(&x, &y, epoch),
                Direction::YToX => Transfers::at(&y, &x, epoch),
            }
        }

        fn read(&self, address: &Pubkey) -> (LbPair, Bins, u64, u64, i64) {
            let pair = LbPair::decode(&self.data(address).expect("pair")).expect("pair");
            let arrays = dlmm::bin_arrays_around(&pair, 3)
                .into_iter()
                .map(
                    |index| match self.data(&ix::bin_array_address(address, index)) {
                        Some(data) => BinArray::decode(&data).expect("bin array"),
                        None => BinArray::empty(*address, index),
                    },
                )
                .collect();
            let clock = self.data(&CLOCK).expect("clock");
            let slot = u64::from_le_bytes(clock[..8].try_into().unwrap());
            let epoch = u64::from_le_bytes(clock[16..24].try_into().unwrap());
            let now = i64::from_le_bytes(clock[32..40].try_into().unwrap());
            (pair, Bins { arrays }, slot, epoch, now)
        }

        /// Gives the trader plenty of both tokens.
        pub fn fund(&self, address: &Pubkey) {
            let (pair, ..) = self.read(address);
            let programs = self.programs(&pair);
            for (mint, program) in [
                (pair.token_x_mint, programs.x),
                (pair.token_y_mint, programs.y),
            ] {
                cheat(
                    &self.rpc,
                    "surfnet_setTokenAccount",
                    serde_json::json!([self.trader.pubkey().to_string(), mint.to_string(), {"amount": u64::MAX / 4}, program.to_string()]),
                );
            }
        }

        pub fn swap_and_compare(
            &self,
            address: &Pubkey,
            direction: Direction,
            bin_bps: u64,
        ) -> String {
            let (pair, bins, slot, epoch, now) = self.read(address);
            let programs = self.programs(&pair);
            let transfers = self.transfers(&pair, direction, epoch);
            let active = bins
                .arrays
                .iter()
                .find(|a| a.index == dlmm::bin_array_index(pair.active_id))
                .expect("active array");
            let bin = active.bins
                [usize::try_from(i64::from(pair.active_id) - active.index * 70).unwrap()];
            // Input worth `bin_bps` of the active bin's output side, at its price.
            let output_side = match direction {
                Direction::XToY => bin.amount_y,
                Direction::YToX => bin.amount_x,
            };
            let target = (u128::from(output_side.max(1_000)) * u128::from(bin_bps) / 10_000).max(1);
            let amount_in = match direction {
                Direction::XToY => ((target << 64) / bin.price.max(1)).max(1),
                Direction::YToX => ((target * bin.price) >> 64).max(1),
            } as u64;
            let quoted =
                dlmm::quote_exact_in(&pair, &bins, direction, amount_in, &transfers, slot, now);
            let quote = match quoted {
                Ok(quote) => quote,
                Err(e) => return format!("{direction:?} {amount_in}: quote refused ({e})"),
            };
            let extension = ix::bitmap_extension_address(address);
            let build = |slack: u64| {
                ix::swap2(
                    &self.trader.pubkey(),
                    address,
                    &pair,
                    &programs,
                    &ix::Swap2 {
                        swap_for_y: direction == Direction::XToY,
                        amount_in,
                        min_amount_out: quote.amount_out + slack,
                        bin_arrays: dlmm::bin_array_addresses(address, &quote),
                        bitmap_extension: self.data(&extension).map(|_| extension),
                    },
                )
            };
            assert!(
                self.send(build(1)).is_err(),
                "{direction:?} {amount_in}: one atom past the quote landed"
            );
            let owner = self.trader.pubkey();
            let ata_x =
                mtx_kit::token::associated_token_address(&owner, &pair.token_x_mint, &programs.x);
            let ata_y =
                mtx_kit::token::associated_token_address(&owner, &pair.token_y_mint, &programs.y);
            let before = [self.amount(&ata_x), self.amount(&ata_y)];
            // Quoted at the clock read above: the swap lands a few slots
            // later, inside the pairs' filter periods.
            let signature = self
                .send(build(0))
                .unwrap_or_else(|e| panic!("{direction:?} {amount_in}: {e}\n{quote:?}"));
            let after = [self.amount(&ata_x), self.amount(&ata_y)];
            let delta = |i: usize| i128::from(after[i]) - i128::from(before[i]);
            let expected = match direction {
                Direction::XToY => [-i128::from(amount_in), i128::from(quote.amount_out)],
                Direction::YToX => [i128::from(quote.amount_out), -i128::from(amount_in)],
            };
            assert_eq!(
                [delta(0), delta(1)],
                expected,
                "{direction:?} {amount_in}: {signature}"
            );
            let (mut predicted_pair, mut predicted_bins) = (pair.clone(), bins.clone());
            dlmm::advance(&mut predicted_pair, &mut predicted_bins, &quote).expect("advance");
            let (end_pair, end_bins, ..) = self.read(address);
            assert_eq!(
                end_pair.active_id, predicted_pair.active_id,
                "{direction:?}: active bin"
            );
            assert_eq!(
                end_pair.v_parameters.volatility_accumulator,
                predicted_pair.v_parameters.volatility_accumulator,
                "{direction:?}: volatility"
            );
            for fill in &quote.fills {
                let bin = |b: &Bins| {
                    let array = b
                        .arrays
                        .iter()
                        .find(|a| a.index == dlmm::bin_array_index(fill.bin_id))
                        .unwrap();
                    array.bins[usize::try_from(i64::from(fill.bin_id) - array.index * 70).unwrap()]
                };
                let (end, predicted) = (bin(&end_bins), bin(&predicted_bins));
                assert_eq!(
                    (end.amount_x, end.amount_y),
                    (predicted.amount_x, predicted.amount_y),
                    "{direction:?}: bin {}",
                    fill.bin_id
                );
            }
            format!(
                "{direction:?} in {amount_in} (pair {}) out {} (bins {}) fee {} protocol {} bins {} -> matched",
                quote.amount_in_received,
                quote.amount_out,
                quote.amount_out_sent,
                quote.fee,
                quote.protocol_fee,
                quote.fills.len()
            )
        }

        fn send(&self, swap: solana_instruction::Instruction) -> Result<String, String> {
            let blockhash = self.rpc.get_latest_blockhash().expect("blockhash");
            let transaction = Transaction::new_signed_with_payer(
                &[
                    ComputeBudgetInstruction::set_compute_unit_limit(dlmm::COMPUTE_UNIT_LIMIT),
                    swap,
                ],
                Some(&self.trader.pubkey()),
                &[&self.trader],
                blockhash,
            );
            self.rpc
                .send_and_confirm_transaction(&transaction)
                .map(|s| s.to_string())
                .map_err(|e| format!("{e:?}"))
        }
    }

    fn cheat(rpc: &RpcClient, method: &'static str, params: serde_json::Value) {
        let _: serde_json::Value = rpc
            .send(RpcRequest::Custom { method }, params)
            .unwrap_or_else(|e| panic!("{method}: {e:?}"));
    }
}
