//! PumpSwap quotes against mainnet trades: each trade's own event gives the
//! reserves before it and the fee rates it paid, and the quote must give
//! the amounts the program moved, to the atom (`fixtures/pumpswap`).
#![cfg(feature = "pumpswap-venue")]
use std::io::Read;

use mtx_kit::protocols::pumpswap::{
    self as pump, Direction, FeeConfig, FeeTier, Fees, GlobalConfig, Pool, Reserves,
};
use serde::Deserialize;
use solana_pubkey::Pubkey;

/// Bytes the fixture may decompress to: it is a few hundred kilobytes.
const FIXTURE_BYTES_MAX: u64 = 4_000_000;

#[derive(Deserialize)]
struct Trade {
    instruction: String,
    signature: String,
    amount: u64,
    threshold: u64,
    pool_base_reserves: u64,
    pool_quote_reserves: u64,
    virtual_quote_reserves: String,
    quote_amount: u64,
    user_quote_amount: u64,
    lp_bps: u64,
    protocol_bps: u64,
    creator_bps: u64,
    lp_fee: u64,
    protocol_fee: u64,
    creator_fee: u64,
    coin_creator: String,
}

fn trades() -> Vec<Trade> {
    let compressed = include_bytes!("fixtures/pumpswap/trades.json.gz");
    let mut json = String::new();
    flate2::read::GzDecoder::new(&compressed[..])
        .take(FIXTURE_BYTES_MAX)
        .read_to_string(&mut json)
        .unwrap();
    serde_json::from_str(&json).unwrap()
}

/// The pool, config and schedule a trade saw: a schedule of exactly the
/// rates its event reports, so the curve and rounding are what's checked.
fn context(trade: &Trade) -> (Pool, GlobalConfig, FeeConfig, Reserves) {
    let pool = Pool {
        index: 0,
        creator: Pubkey::new_unique(),
        base_mint: Pubkey::new_unique(),
        quote_mint: pump::WRAPPED_SOL_MINT,
        pool_base_token_account: Pubkey::new_unique(),
        pool_quote_token_account: Pubkey::new_unique(),
        coin_creator: trade.coin_creator.parse().unwrap(),
        is_mayhem_mode: false,
        is_cashback_coin: false,
        virtual_quote_reserves: trade.virtual_quote_reserves.parse().unwrap(),
        creator_fee_bps: 0,
        protocol_fees: 0,
        creator_fees: 0,
    };
    let fees = Fees {
        lp_fee_bps: trade.lp_bps,
        protocol_fee_bps: trade.protocol_bps,
        creator_fee_bps: trade.creator_bps,
    };
    let schedule = FeeConfig {
        flat_fees: fees,
        fee_tiers: vec![FeeTier {
            market_cap_lamports_threshold: 0,
            fees,
        }],
        stable_fee_tiers: vec![],
        exotic_flat_fees: Fees::default(),
    };
    let global = GlobalConfig {
        disable_flags: 0,
        buyback_fee_recipients: [Pubkey::default(); 8],
        creator_fee_configurable: false,
    };
    let reserves = Reserves {
        base: trade.pool_base_reserves,
        quote_vault: trade.pool_quote_reserves,
        base_mint_supply: 1,
    };
    (pool, global, schedule, reserves)
}

#[test]
fn quotes_match_mainnet_trades_to_the_atom() {
    let trades = trades();
    assert_eq!(trades.len(), 60);
    let mut checked = [0usize; 3];
    for trade in &trades {
        let (pool, global, schedule, reserves) = context(trade);
        let at = &trade.signature;
        let quote = match trade.instruction.as_str() {
            "sell" | "sell_v2" => {
                let quote = pump::quote_exact_in(
                    &pool,
                    &global,
                    &schedule,
                    &reserves,
                    Direction::BaseIn,
                    trade.amount,
                )
                .unwrap_or_else(|e| panic!("{at}: {e}"));
                assert_eq!(quote.amount_out, trade.user_quote_amount, "{at}: out");
                checked[0] += 1;
                quote
            }
            "buy_exact_quote_in" | "buy_exact_quote_in_v2" => {
                // The event's `max_quote_amount_in` is the spendable input.
                let quote = pump::quote_exact_in(
                    &pool,
                    &global,
                    &schedule,
                    &reserves,
                    Direction::QuoteIn,
                    trade.threshold,
                )
                .unwrap_or_else(|e| panic!("{at}: {e}"));
                assert_eq!(quote.amount_out, trade.amount, "{at}: base out");
                assert_eq!(quote.amount_in, trade.quote_amount, "{at}: paid");
                checked[1] += 1;
                quote
            }
            "buy" | "buy_v2" => {
                let quote =
                    pump::quote_buy_exact_out(&pool, &global, &schedule, &reserves, trade.amount)
                        .unwrap_or_else(|e| panic!("{at}: {e}"));
                assert_eq!(quote.amount_in, trade.user_quote_amount, "{at}: paid");
                checked[2] += 1;
                quote
            }
            other => panic!("{at}: instruction {other}"),
        };
        assert_eq!(
            (quote.lp_fee, quote.protocol_fee, quote.creator_fee),
            (trade.lp_fee, trade.protocol_fee, trade.creator_fee),
            "{at}: fees"
        );
    }
    assert_eq!(
        checked,
        [30, 20, 10],
        "sells, exact-in buys, exact-out buys"
    );
}

/// Trades on a Surfpool fork of mainnet (`MTX_SURFNET_URL`), through the
/// builder, against the program itself: each must move the trader's two
/// token accounts by exactly the quoted amounts, and leave the pool's
/// effective reserves where [`pump::advance`] says. Each trade's threshold
/// is the quote's own amount, so a quote one atom too generous fails, and
/// one atom past it must fail. `MTX_PUMPSWAP_POOLS` lists the pools
/// (comma-separated); amounts are fractions of each pool's reserves.
///
/// ```text
/// surfpool start --rpc-url <mainnet> --port 18899 --no-tui --no-deploy --yes
/// MTX_SURFNET_URL=http://127.0.0.1:18899 MTX_PUMPSWAP_POOLS=<pool>,<pool> \
///   cargo test -p mtx-kit --features pumpswap --test pumpswap -- --ignored --nocapture
/// ```
#[cfg(feature = "pumpswap")]
#[test]
#[ignore = "needs a Surfpool fork of mainnet at MTX_SURFNET_URL"]
fn trades_on_a_mainnet_fork_move_exactly_the_quoted_amounts() {
    let url = std::env::var("MTX_SURFNET_URL").expect("MTX_SURFNET_URL");
    let pools = std::env::var("MTX_PUMPSWAP_POOLS").expect("MTX_PUMPSWAP_POOLS");
    let fork = surfnet::Fork::new(&url);
    for pool in pools.split(',').filter(|pool| !pool.trim().is_empty()) {
        let pool: Pubkey = pool.trim().parse().expect("pool address");
        fork.fund(&pool);
        // Basis points of the reserve the amount is taken from.
        for (trade, reserve_bps) in [
            (surfnet::Kind::Sell, 10),
            (surfnet::Kind::BuyExactQuoteIn, 10),
            (surfnet::Kind::BuyExactOut, 5),
            (surfnet::Kind::Sell, 300),
            (surfnet::Kind::BuyExactQuoteIn, 300),
        ] {
            println!(
                "{pool} {}",
                fork.trade_and_compare(&pool, trade, reserve_bps)
            );
        }
    }
}

/// The fork's RPC, the cheatcodes that fund a fresh trader, and one trade.
#[cfg(feature = "pumpswap")]
mod surfnet {
    use mtx_kit::protocols::pumpswap::{self as pump, Direction, ix};
    use solana_commitment_config::CommitmentConfig;
    use solana_compute_budget_interface::ComputeBudgetInstruction;
    use solana_keypair::Keypair;
    use solana_pubkey::Pubkey;
    use solana_rpc_client::rpc_client::RpcClient;
    use solana_rpc_client_api::request::RpcRequest;
    use solana_signer::Signer as _;
    use solana_transaction::Transaction;

    #[derive(Debug, Clone, Copy)]
    pub enum Kind {
        Sell,
        BuyExactQuoteIn,
        BuyExactOut,
    }

    pub struct Fork {
        rpc: RpcClient,
        trader: Keypair,
    }

    struct Read {
        pool: pump::Pool,
        global: pump::GlobalConfig,
        fees: pump::FeeConfig,
        reserves: pump::Reserves,
        programs: ix::MintPrograms,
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

        fn data(&self, key: &Pubkey) -> Vec<u8> {
            self.rpc.get_account(key).expect("account").data
        }

        fn amount(&self, key: &Pubkey) -> u64 {
            u64::from_le_bytes(self.data(key)[64..72].try_into().expect("token account"))
        }

        fn read(&self, address: &Pubkey) -> Read {
            let pool = pump::Pool::decode(&self.data(address)).expect("pool");
            let owner = |mint: &Pubkey| self.rpc.get_account(mint).expect("mint").owner;
            let mint = self.data(&pool.base_mint);
            Read {
                global: pump::GlobalConfig::decode(&self.data(&ix::global_config_address()))
                    .expect("global config"),
                fees: pump::FeeConfig::decode(&self.data(&ix::fee_config_address()))
                    .expect("fee config"),
                reserves: pump::Reserves {
                    base: self.amount(&pool.pool_base_token_account),
                    quote_vault: self.amount(&pool.pool_quote_token_account),
                    base_mint_supply: u64::from_le_bytes(mint[36..44].try_into().expect("mint")),
                },
                programs: ix::MintPrograms {
                    base: owner(&pool.base_mint),
                    quote: owner(&pool.quote_mint),
                },
                pool,
            }
        }

        /// Gives the trader twice each of the pool's reserves.
        pub fn fund(&self, address: &Pubkey) {
            let read = self.read(address);
            for (mint, reserve, program) in [
                (read.pool.base_mint, read.reserves.base, read.programs.base),
                (
                    read.pool.quote_mint,
                    read.reserves.quote_vault,
                    read.programs.quote,
                ),
            ] {
                cheat(
                    &self.rpc,
                    "surfnet_setTokenAccount",
                    serde_json::json!([self.trader.pubkey().to_string(), mint.to_string(), {"amount": reserve.saturating_mul(2)}, program.to_string()]),
                );
            }
        }

        pub fn trade_and_compare(&self, address: &Pubkey, kind: Kind, reserve_bps: u64) -> String {
            let read = self.read(address);
            let fraction = |reserve: u64| {
                (u128::from(reserve) * u128::from(reserve_bps) / 10_000).max(1) as u64
            };
            let quote = match kind {
                Kind::Sell => pump::quote_exact_in(
                    &read.pool,
                    &read.global,
                    &read.fees,
                    &read.reserves,
                    Direction::BaseIn,
                    fraction(read.reserves.base),
                ),
                Kind::BuyExactQuoteIn => pump::quote_exact_in(
                    &read.pool,
                    &read.global,
                    &read.fees,
                    &read.reserves,
                    Direction::QuoteIn,
                    fraction(read.reserves.quote_vault),
                ),
                Kind::BuyExactOut => pump::quote_buy_exact_out(
                    &read.pool,
                    &read.global,
                    &read.fees,
                    &read.reserves,
                    fraction(read.reserves.base),
                ),
            }
            .expect("quote");
            let trade = |slack: u64| match kind {
                Kind::Sell => ix::Trade::Sell {
                    base_in: quote.amount_in,
                    min_quote_out: quote.amount_out + slack,
                },
                Kind::BuyExactQuoteIn => ix::Trade::BuyExactQuoteIn {
                    quote_in: quote.amount_in,
                    min_base_out: quote.amount_out + slack,
                },
                Kind::BuyExactOut => ix::Trade::Buy {
                    base_out: quote.amount_out,
                    max_quote_in: quote.amount_in - slack,
                },
            };
            let recipient = read.global.buyback_fee_recipients[0];
            let build = |slack| {
                ix::trade_v2(
                    &self.trader.pubkey(),
                    address,
                    &read.pool,
                    &read.programs,
                    &recipient,
                    trade(slack),
                )
            };
            // One atom past the quote must fail: the program's threshold.
            assert!(
                self.send(build(1)).is_err(),
                "{kind:?} {reserve_bps} bp: one atom past the quote landed"
            );
            let owner = self.trader.pubkey();
            let user_base = mtx_kit::token::associated_token_address(
                &owner,
                &read.pool.base_mint,
                &read.programs.base,
            );
            let user_quote = mtx_kit::token::associated_token_address(
                &owner,
                &read.pool.quote_mint,
                &read.programs.quote,
            );
            let before = [self.amount(&user_base), self.amount(&user_quote)];
            let signature = self
                .send(build(0))
                .unwrap_or_else(|e| panic!("{kind:?} {reserve_bps} bp: {e}\nquote {quote:?}"));
            let after = [self.amount(&user_base), self.amount(&user_quote)];
            let delta = |i: usize| i128::from(after[i]) - i128::from(before[i]);
            let expected = match quote.direction {
                Direction::BaseIn => [-i128::from(quote.amount_in), i128::from(quote.amount_out)],
                Direction::QuoteIn => [i128::from(quote.amount_out), -i128::from(quote.amount_in)],
            };
            assert_eq!(
                [delta(0), delta(1)],
                expected,
                "{kind:?} {reserve_bps} bp: {signature}\nquote {quote:?}"
            );
            let end = self.read(address);
            let predicted = pump::advance(&read.reserves, &quote).expect("advance");
            assert_eq!(
                (
                    end.reserves.base,
                    pump::effective_quote_reserve(&end.pool, end.reserves.quote_vault).unwrap()
                ),
                (
                    predicted.base,
                    pump::effective_quote_reserve(&read.pool, predicted.quote_vault).unwrap()
                ),
                "{kind:?} {reserve_bps} bp: the pool's effective reserves after"
            );
            format!(
                "{kind:?} {reserve_bps} bp: in {} out {} fees {}/{}/{} -> matched",
                quote.amount_in,
                quote.amount_out,
                quote.lp_fee,
                quote.protocol_fee,
                quote.creator_fee
            )
        }

        fn send(&self, trade: solana_instruction::Instruction) -> Result<String, String> {
            let blockhash = self.rpc.get_latest_blockhash().expect("blockhash");
            let transaction = Transaction::new_signed_with_payer(
                &[
                    ComputeBudgetInstruction::set_compute_unit_limit(pump::COMPUTE_UNIT_LIMIT),
                    trade,
                ],
                Some(&self.trader.pubkey()),
                &[&self.trader],
                blockhash,
            );
            self.rpc
                .send_and_confirm_transaction(&transaction)
                .map(|signature| signature.to_string())
                .map_err(|err| format!("{err:?}"))
        }
    }

    fn cheat(rpc: &RpcClient, method: &'static str, params: serde_json::Value) {
        let _: serde_json::Value = rpc
            .send(RpcRequest::Custom { method }, params)
            .unwrap_or_else(|err| panic!("{method}: {err:?}"));
    }
}
