use mtx_core::feed::DeshredTransaction;
use solana_pubkey::Pubkey;
use solana_transaction::{AccountMeta, Instruction};

use super::{super::PoolsView, *};
use crate::venue::amm::tests::{ORCA, RAYDIUM, chain_of};

/// The swaps `transaction` asks for, as mtx's decoder reads them.
fn swaps(transaction: &DeshredTransaction) -> Vec<Swap> {
    let keys = &transaction.account_keys;
    transaction
        .instructions
        .iter()
        .filter_map(|instruction| match ClmmPools.decode(keys, instruction)? {
            Intent::Swap(swap) => Some(swap),
            _ => None,
        })
        .collect()
}

/// Which way `swap` goes through `pool`.
fn direction_of(swap: &Swap, pool: &amm::Pool) -> Option<amm::Direction> {
    direction(swap, pool)
}

/// The pending intents of `transactions`, in order.
fn pending_of(transactions: &[DeshredTransaction]) -> Vec<Pending> {
    super::super::Registry::default().decode(transactions)
}

/// What mtx's predictor says of `transactions` on the pools' observed
/// `states`, which it must leave as they were.
fn predict(
    pools: &[amm::Pool],
    states: &[amm::State],
    mids: &[f64],
    transactions: &[DeshredTransaction],
    trigger_bps: f64,
) -> Option<Prediction> {
    let before: Vec<u128> = states.iter().map(amm::State::sqrt_price_x64).collect();
    let view = Observed::Pools(PoolsView {
        pools,
        states,
        mids,
        trigger_bps,
    });
    let prediction = AmmPredictor.predict(&view, &pending_of(transactions));
    let after: Vec<u128> = states.iter().map(amm::State::sqrt_price_x64).collect();
    assert_eq!(before, after, "observed state is only read");
    prediction
}

const SOL_ATOMS: u64 = 1_000_000_000;

/// One of the kit's mainnet fixture pools and its observed state.
async fn fixture((name, program): (&str, amm::Program)) -> (amm::Pool, amm::State) {
    let (chain, instrument) = chain_of(name, program);
    let pool = amm::Pool::read(&*chain, &instrument).await.expect("pool");
    let state = amm::State::read(&*chain, &pool).await.expect("state");
    (pool, state)
}

/// `instructions` as a transaction before replay carries them: one key
/// list, instructions indexing into it.
pub(crate) fn compiled(instructions: &[Instruction], slot: u64, mark: u8) -> DeshredTransaction {
    let mut keys: Vec<Address> = Vec::new();
    let mut index = |key: &Pubkey| -> u8 {
        let bytes = key.to_bytes();
        let at = keys.iter().position(|k| *k == bytes).unwrap_or_else(|| {
            keys.push(bytes);
            keys.len() - 1
        });
        u8::try_from(at).expect("a small transaction")
    };
    let instructions = instructions
        .iter()
        .map(|instruction| CompiledInstruction {
            program: index(&instruction.program_id),
            accounts: instruction
                .accounts
                .iter()
                .map(|a| index(&a.pubkey))
                .collect(),
            data: instruction.data.clone(),
        })
        .collect();
    DeshredTransaction {
        slot,
        signature: [mark; 64],
        account_keys: keys,
        instructions,
        shreds: None,
        stamps: None,
    }
}

/// `swap_v2` through `pool`, as the kit builds it for a trader.
pub(crate) fn swap_v2(
    pool: &amm::Pool,
    state: &amm::State,
    direction: amm::Direction,
    mode: amm::Mode,
    amount: u64,
    threshold: u64,
) -> Instruction {
    swap_v2_limited(pool, state, direction, mode, amount, threshold, 0)
}

/// [`swap_v2`] stopping at `sqrt_price_limit_x64`, `0` for none.
pub(crate) fn swap_v2_limited(
    pool: &amm::Pool,
    state: &amm::State,
    direction: amm::Direction,
    mode: amm::Mode,
    amount: u64,
    threshold: u64,
    sqrt_price_limit_x64: u128,
) -> Instruction {
    let owner = Pubkey::new_unique();
    match state {
        amm::State::Whirlpool { pool: decoded, .. } => whirlpool::ix::swap_v2(
            &owner,
            &pool.address,
            decoded,
            &whirlpool::ix::MintPrograms::default(),
            &[Pubkey::new_unique(); whirlpool::SWAP_TICK_ARRAYS_MAX],
            &whirlpool::ix::SwapV2Args {
                direction: match direction {
                    amm::Direction::BaseIn => whirlpool::SwapDirection::AToB,
                    amm::Direction::QuoteIn => whirlpool::SwapDirection::BToA,
                },
                mode: match mode {
                    amm::Mode::ExactIn => whirlpool::SwapMode::ExactIn,
                    amm::Mode::ExactOut => whirlpool::SwapMode::ExactOut,
                },
                amount,
                other_amount_threshold: threshold,
                sqrt_price_limit_x64,
            },
        ),
        amm::State::RaydiumClmm { pool: decoded, .. } => clmm::ix::swap_v2(
            &owner,
            &pool.address,
            decoded,
            &clmm::ix::MintPrograms::default(),
            None,
            &[Pubkey::new_unique()],
            &clmm::ix::SwapV2Args {
                direction: match direction {
                    amm::Direction::BaseIn => clmm::SwapDirection::ZeroForOne,
                    amm::Direction::QuoteIn => clmm::SwapDirection::OneForZero,
                },
                mode: match mode {
                    amm::Mode::ExactIn => clmm::SwapMode::ExactIn,
                    amm::Mode::ExactOut => clmm::SwapMode::ExactOut,
                },
                amount,
                other_amount_threshold: threshold,
                sqrt_price_limit_x64,
            },
        ),
        amm::State::MeteoraDammV2 { .. }
        | amm::State::PumpSwap { .. }
        | amm::State::MeteoraDlmm { .. } => {
            unreachable!("the fixtures are CLMMs")
        }
    }
}

/// The legacy `swap` data: what `swap_v2` encodes, under `swap`'s
/// discriminator.
fn swap_data(amount: u64, threshold: u64, exact_in: u8, a_to_b: Option<u8>) -> Vec<u8> {
    let mut data = SWAP_DISCRIMINATOR.to_vec();
    data.extend_from_slice(&amount.to_le_bytes());
    data.extend_from_slice(&threshold.to_le_bytes());
    data.extend_from_slice(&0u128.to_le_bytes());
    data.push(exact_in);
    data.extend(a_to_b);
    data
}

fn legacy(program: Pubkey, accounts: Vec<Pubkey>, data: Vec<u8>) -> Instruction {
    Instruction {
        program_id: program,
        accounts: accounts
            .into_iter()
            .map(|key| AccountMeta::new(key, false))
            .collect(),
        data,
    }
}

#[test]
fn both_programs_name_their_swaps_alike() {
    assert_eq!(
        whirlpool::ix::SWAP_V2_DISCRIMINATOR,
        clmm::ix::SWAP_V2_DISCRIMINATOR
    );
    assert_eq!(SWAP_DATA_LEN, 41);
}

#[tokio::test]
async fn a_swap_v2_decodes_as_the_kit_encodes_it() {
    for venue in [ORCA, RAYDIUM] {
        let (pool, state) = fixture(venue).await;
        for (direction, mode) in [
            (amm::Direction::BaseIn, amm::Mode::ExactIn),
            (amm::Direction::QuoteIn, amm::Mode::ExactOut),
        ] {
            let instruction = swap_v2(&pool, &state, direction, mode, 7 * SOL_ATOMS, 42);
            let decoded = swaps(&compiled(&[instruction], 1, 1));
            assert_eq!(decoded.len(), 1, "{}", venue.0);
            let swap = decoded[0];
            assert_eq!(
                (swap.pool, swap.exact_in, swap.amount, swap.limit),
                (
                    pool.address.to_bytes(),
                    mode == amm::Mode::ExactIn,
                    7 * SOL_ATOMS,
                    42
                )
            );
            assert_eq!(direction_of(&swap, &pool), Some(direction), "{}", venue.0);
        }
    }
}

#[tokio::test]
async fn a_legacy_swap_decodes_by_its_own_account_order() {
    let (orca, _) = fixture(ORCA).await;
    let (raydium, _) = fixture(RAYDIUM).await;
    let any = Pubkey::new_unique;
    // Whirlpool `swap`: token program, authority, pool, then accounts.
    let whirlpool_swap = legacy(
        whirlpool::PROGRAM_ID,
        vec![any(), any(), orca.address, any(), orca.base.vault],
        swap_data(5, 6, 1, Some(0)),
    );
    // Raydium `swap`: payer, config, pool, two accounts, the vault paid
    // into.
    let raydium_swap = legacy(
        clmm::PROGRAM_ID,
        vec![
            any(),
            any(),
            raydium.address,
            any(),
            any(),
            raydium.base.vault,
        ],
        swap_data(8, 9, 0, None),
    );
    let decoded = swaps(&compiled(&[whirlpool_swap, raydium_swap], 1, 1));
    assert_eq!(decoded.len(), 2);
    assert_eq!(decoded[0].pool, orca.address.to_bytes());
    assert_eq!(
        direction_of(&decoded[0], &orca),
        Some(amm::Direction::QuoteIn)
    );
    assert_eq!((decoded[0].exact_in, decoded[0].amount), (true, 5));
    assert_eq!(decoded[1].pool, raydium.address.to_bytes());
    assert_eq!(
        direction_of(&decoded[1], &raydium),
        Some(amm::Direction::BaseIn)
    );
    assert_eq!((decoded[1].exact_in, decoded[1].limit), (false, 9));
}

#[tokio::test]
async fn what_isnt_a_swap_of_these_programs_is_ignored() {
    let (raydium, state) = fixture(RAYDIUM).await;
    let any = Pubkey::new_unique;
    let real = swap_v2(
        &raydium,
        &state,
        amm::Direction::BaseIn,
        amm::Mode::ExactIn,
        SOL_ATOMS,
        0,
    );
    let mut other_program = real.clone();
    other_program.program_id = any();
    let mut unknown = real.clone();
    unknown.data[0] ^= 0xff;
    let mut truncated = real.clone();
    truncated.data.truncate(SWAP_DATA_LEN - 1);
    let mut not_a_bool = real.clone();
    not_a_bool.data[40] = 2;
    let mut nothing = real.clone();
    nothing.data[8..16].copy_from_slice(&0u64.to_le_bytes());
    let mut too_few_accounts = real.clone();
    too_few_accounts.accounts.truncate(5);
    let whirlpool_without_direction = legacy(
        whirlpool::PROGRAM_ID,
        vec![any(), any(), any()],
        swap_data(5, 6, 1, None),
    );
    let ignored = [
        other_program,
        unknown,
        truncated,
        not_a_bool,
        nothing,
        too_few_accounts,
        whirlpool_without_direction,
    ];
    assert!(swaps(&compiled(&ignored, 1, 1)).is_empty());
    // A Raydium swap paying into a vault that isn't the pool's goes no
    // known way.
    let mut stranger = real;
    stranger.accounts[5].pubkey = any();
    let transactions = [compiled(&[stranger], 1, 1)];
    assert_eq!(direction_of(&swaps(&transactions[0])[0], &raydium), None);
    let states = vec![state];
    let mid = states[0].mid(&raydium);
    assert_eq!(
        predict(&[raydium], &states, &[mid], &transactions, 0.01),
        None
    );
}

#[tokio::test]
async fn swaps_are_quoted_in_order_on_the_state_each_one_leaves() {
    for venue in [ORCA, RAYDIUM] {
        let (pool, observed) = fixture(venue).await;
        let mid = observed.mid(&pool);
        // How far one sell moves the pool alone.
        let sell = |state: &amm::State| {
            swap_v2(
                &pool,
                state,
                amm::Direction::BaseIn,
                amm::Mode::ExactIn,
                200 * SOL_ATOMS,
                0,
            )
        };
        let mut alone = observed.clone();
        let quoted = alone
            .quote(
                &pool.address,
                amm::Direction::BaseIn,
                amm::Mode::ExactIn,
                200 * SOL_ATOMS,
            )
            .expect("a sell");
        alone.advance(&quoted).expect("advanced");
        let one_bps = (alone.mid(&pool) / mid).ln().abs() * 10_000.0;
        assert!(one_bps > 0.0, "{}", venue.0);
        // A trigger between one sell's move and two's: the second
        // sell, quoted where the first left the pool, fires it.
        let trigger_bps = one_bps * 1.5;
        let transactions = [
            compiled(&[sell(&observed)], 10, 1),
            compiled(&[sell(&observed)], 10, 2),
        ];
        let states = vec![observed.clone()];
        let predicted = predict(
            std::slice::from_ref(&pool),
            &states,
            &[mid],
            &transactions,
            trigger_bps,
        )
        .expect("the second sell triggers");
        assert_eq!(predicted.signature, [2; 64], "{}", venue.0);
        assert_eq!((predicted.slot, &predicted.market), (10, &pool.instrument));
        assert_eq!(predicted.side, Side::Sell);
        assert_eq!(predicted.base, 200.0);
        assert!(predicted.move_bps <= -trigger_bps);
        // A buy back in between undoes the first: nothing triggers.
        let buy_back = swap_v2(
            &pool,
            &observed,
            amm::Direction::QuoteIn,
            amm::Mode::ExactIn,
            quoted.amount_out,
            0,
        );
        let transactions = [
            compiled(&[sell(&observed), buy_back], 10, 1),
            compiled(&[sell(&observed)], 10, 2),
        ];
        let states = vec![observed.clone()];
        assert_eq!(
            predict(
                std::slice::from_ref(&pool),
                &states,
                &[mid],
                &transactions,
                trigger_bps
            ),
            None,
            "{}",
            venue.0
        );
    }
}

#[tokio::test]
async fn a_swap_its_own_slippage_bound_would_fail_is_left_out() {
    let (pool, observed) = fixture(ORCA).await;
    let mid = observed.mid(&pool);
    let quoted = observed
        .quote(
            &pool.address,
            amm::Direction::BaseIn,
            amm::Mode::ExactIn,
            200 * SOL_ATOMS,
        )
        .expect("a sell");
    let greedy = swap_v2(
        &pool,
        &observed,
        amm::Direction::BaseIn,
        amm::Mode::ExactIn,
        200 * SOL_ATOMS,
        quoted.amount_out + 1,
    );
    let states = vec![observed.clone()];
    let transactions = [compiled(&[greedy], 10, 1)];
    assert_eq!(
        predict(
            std::slice::from_ref(&pool),
            &states,
            &[mid],
            &transactions,
            0.01
        ),
        None
    );
}

/// A swap naming a huge amount, a trivial bound and a price limit (how an
/// arbitrageur moves a pool to a reference price) fills only to the limit:
/// predicting the whole amount would invent a move hundreds of times
/// larger, as mainnet triggers showed (fills of 0.5–5.5% of the amount).
#[tokio::test]
async fn a_price_limited_swap_moves_the_pool_only_to_its_limit() {
    for fixture_of in [ORCA, RAYDIUM] {
        let (pool, observed) = fixture(fixture_of).await;
        let before = observed.sqrt_price_x64();
        // Down a quarter of a percent in price: an eighth in sqrt terms.
        let target = before - before / 800;
        let huge = u64::MAX / 4;
        let limited = swap_v2_limited(
            &pool,
            &observed,
            amm::Direction::BaseIn,
            amm::Mode::ExactIn,
            huge,
            1,
            target,
        );
        let decoded = swaps(&compiled(&[limited], 10, 1));
        assert_eq!(decoded.len(), 1, "one swap");
        assert_eq!(decoded[0].price_limit, target, "the limit is decoded");
        let mut state = observed.clone();
        let (_, base_atoms) = apply(&pool, &mut state, &decoded[0]).expect("it executes");
        assert_eq!(state.sqrt_price_x64(), target, "it stops at its limit");
        assert!(base_atoms < huge / 1_000, "it fills a sliver of its amount");
        // Without the limit the same amount can't fill: the old prediction
        // either failed or moved the pool far past where the program stops.
        let mut unlimited = decoded[0];
        unlimited.price_limit = 0;
        let mut copy = observed.clone();
        assert!(
            apply(&pool, &mut copy, &unlimited).is_none_or(|_| copy.sqrt_price_x64() < target),
            "an unlimited fill overshoots the limit"
        );
        // A limit on the wrong side of the price fails the swap: no move.
        let mut wrong = decoded[0];
        wrong.price_limit = before + before / 800;
        let mut copy = observed.clone();
        assert!(
            apply(&pool, &mut copy, &wrong).is_none(),
            "the program refuses it"
        );
        assert_eq!(copy.sqrt_price_x64(), before, "and the state stays");
    }
}

#[test]
fn liquidity_discriminators_are_anchors() {
    use sha2::Digest as _;
    for (name, discriminator) in [
        ("increase_liquidity", INCREASE_LIQUIDITY),
        ("decrease_liquidity", DECREASE_LIQUIDITY),
        ("increase_liquidity_v2", INCREASE_LIQUIDITY_V2),
        ("decrease_liquidity_v2", DECREASE_LIQUIDITY_V2),
    ] {
        let digest = sha2::Sha256::digest(format!("global:{name}"));
        assert_eq!(digest[..8], discriminator, "{name}");
    }
}

/// `discriminator` and `liquidity` as a position's liquidity change starts
/// its data, then the two token bounds.
fn liquidity_data(discriminator: [u8; 8], liquidity: u128) -> Vec<u8> {
    let mut data = discriminator.to_vec();
    data.extend_from_slice(&liquidity.to_le_bytes());
    data.extend_from_slice(&[0; 16]);
    data
}

#[test]
fn liquidity_changes_decode_by_each_program_s_account_order() {
    let pool = Pubkey::new_unique();
    let any = Pubkey::new_unique;
    let change = |program: Pubkey, accounts: Vec<Pubkey>, discriminator, liquidity| {
        let transaction = compiled(
            &[legacy(
                program,
                accounts,
                liquidity_data(discriminator, liquidity),
            )],
            1,
            1,
        );
        ClmmPools.decode(&transaction.account_keys, &transaction.instructions[0])
    };
    let expect = |program: Pubkey, delta| {
        Some(Intent::LiquidityChange(LiquidityChange {
            venue: program.to_bytes(),
            pool: pool.to_bytes(),
            delta,
        }))
    };
    for discriminator in [INCREASE_LIQUIDITY, INCREASE_LIQUIDITY_V2] {
        // A Whirlpool's pool comes first.
        assert_eq!(
            change(
                whirlpool::PROGRAM_ID,
                vec![pool, any(), any()],
                discriminator,
                5
            ),
            expect(whirlpool::PROGRAM_ID, 5)
        );
        // Raydium: owner, NFT account, pool.
        assert_eq!(
            change(
                clmm::PROGRAM_ID,
                vec![any(), any(), pool, any()],
                discriminator,
                5
            ),
            expect(clmm::PROGRAM_ID, 5)
        );
    }
    for discriminator in [DECREASE_LIQUIDITY, DECREASE_LIQUIDITY_V2] {
        assert_eq!(
            change(
                whirlpool::PROGRAM_ID,
                vec![pool, any(), any()],
                discriminator,
                6
            ),
            expect(whirlpool::PROGRAM_ID, -6)
        );
        // Raydium: owner, NFT account, personal position, pool.
        assert_eq!(
            change(
                clmm::PROGRAM_ID,
                vec![any(), any(), any(), pool],
                discriminator,
                6
            ),
            expect(clmm::PROGRAM_ID, -6)
        );
    }
    // Nothing to change, more than a pool can hold, too few accounts, short
    // data.
    assert_eq!(
        change(whirlpool::PROGRAM_ID, vec![pool], INCREASE_LIQUIDITY, 0),
        None
    );
    assert_eq!(
        change(
            whirlpool::PROGRAM_ID,
            vec![pool],
            INCREASE_LIQUIDITY,
            u128::MAX
        ),
        None
    );
    assert_eq!(
        change(clmm::PROGRAM_ID, vec![any(), any()], INCREASE_LIQUIDITY, 1),
        None
    );
    let mut short = liquidity_data(DECREASE_LIQUIDITY, 1);
    short.truncate(20);
    let transaction = compiled(&[legacy(whirlpool::PROGRAM_ID, vec![pool], short)], 1, 1);
    assert_eq!(
        ClmmPools.decode(&transaction.account_keys, &transaction.instructions[0]),
        None
    );
}

#[tokio::test]
async fn the_predictor_quotes_swaps_only() {
    let (pool, observed) = fixture(ORCA).await;
    let mid = observed.mid(&pool);
    let withdrawal = legacy(
        whirlpool::PROGRAM_ID,
        vec![pool.address],
        liquidity_data(DECREASE_LIQUIDITY, u128::from(u64::MAX)),
    );
    let transactions = [compiled(&[withdrawal], 10, 1)];
    assert_eq!(pending_of(&transactions).len(), 1, "decoded");
    assert_eq!(
        predict(
            std::slice::from_ref(&pool),
            &[observed],
            &[mid],
            &transactions,
            0.01
        ),
        None,
        "a liquidity change moves no price"
    );
}

#[tokio::test]
async fn a_pending_pumpswap_sell_is_predicted_on_its_pool() {
    use mtx_kit::protocols::pumpswap::{self as pump, ix};

    let (chain, instrument) = crate::venue::amm::tests::pumpswap_chain();
    let pool = amm::Pool::read(&*chain, &instrument).await.expect("pool");
    let observed = amm::State::read(&*chain, &pool).await.expect("state");
    let amm::State::PumpSwap {
        pool: decoded,
        reserves,
        ..
    } = &observed
    else {
        panic!("a PumpSwap state");
    };
    let amount = reserves.base / 100;
    let mid = observed.mid(&pool);
    let mut alone = observed.clone();
    let quoted = alone
        .quote(
            &pool.address,
            amm::Direction::BaseIn,
            amm::Mode::ExactIn,
            amount,
        )
        .expect("a sell");
    alone.advance(&quoted).expect("advanced");
    let move_bps = (alone.mid(&pool) / mid).ln().abs() * 10_000.0;
    let sell = ix::trade_v2(
        &Pubkey::new_unique(),
        &pool.address,
        decoded,
        &ix::MintPrograms {
            base: pool.base.token_program,
            quote: pool.quote.token_program,
        },
        &Pubkey::new_unique(),
        ix::Trade::Sell {
            base_in: amount,
            min_quote_out: 0,
        },
    );
    let states = vec![observed.clone()];
    let predicted = predict(
        std::slice::from_ref(&pool),
        &states,
        &[mid],
        &[compiled(std::slice::from_ref(&sell), 7, 1)],
        move_bps * 0.9,
    )
    .expect("the sell moves the pool past the trigger");
    assert_eq!((predicted.side, predicted.signature), (Side::Sell, [1; 64]));
    assert!(predicted.move_bps < 0.0);
    // A sell whose own bound the quote breaks would fail, and is left out.
    let bounded = ix::trade_v2(
        &Pubkey::new_unique(),
        &pool.address,
        decoded,
        &ix::MintPrograms {
            base: pool.base.token_program,
            quote: pool.quote.token_program,
        },
        &Pubkey::new_unique(),
        ix::Trade::Sell {
            base_in: amount,
            min_quote_out: quoted.amount_out + 1,
        },
    );
    assert_eq!(
        predict(
            std::slice::from_ref(&pool),
            &states,
            &[mid],
            &[compiled(&[bounded], 7, 1)],
            move_bps * 0.9,
        ),
        None
    );
    assert_eq!(pump::PROGRAM_ID, sell.program_id);
}

#[tokio::test]
async fn a_pending_damm_swap_is_predicted_on_a_concentrated_pool() {
    use mtx_kit::{protocols::meteora::damm_v2 as damm, token::associated_token_address};

    let mut predicted_count = 0;
    for (chain, instrument) in crate::venue::amm::tests::damm_chains() {
        let pool = amm::Pool::read(&*chain, &instrument).await.expect("pool");
        let observed = amm::State::read(&*chain, &pool).await.expect("state");
        let amount = 10u64.pow(u32::from(pool.base.asset.decimals));
        let mut alone = observed.clone();
        let Ok(quoted) = alone.quote(
            &pool.address,
            amm::Direction::BaseIn,
            amm::Mode::ExactIn,
            amount,
        ) else {
            continue;
        };
        if alone.advance(&quoted).is_err() {
            continue; // A compounding pool isn't predicted.
        }
        let mid = observed.mid(&pool);
        let move_bps = (alone.mid(&pool) / mid).ln().abs() * 10_000.0;
        let payer = Pubkey::new_unique();
        let ata = |token: &amm::Token| {
            associated_token_address(&payer, &token.mint, &token.token_program)
        };
        let mut data = vec![65, 75, 63, 76, 235, 91, 91, 136];
        data.extend_from_slice(&amount.to_le_bytes());
        data.extend_from_slice(&0u64.to_le_bytes());
        data.push(0);
        let swap = Instruction {
            program_id: damm::PROGRAM_ID,
            accounts: vec![
                AccountMeta::new_readonly(damm::ix::authority(), false),
                AccountMeta::new(pool.address, false),
                AccountMeta::new(ata(&pool.base), false),
                AccountMeta::new(ata(&pool.quote), false),
                AccountMeta::new(pool.base.vault, false),
                AccountMeta::new(pool.quote.vault, false),
                AccountMeta::new_readonly(pool.base.mint, false),
                AccountMeta::new_readonly(pool.quote.mint, false),
                AccountMeta::new_readonly(payer, true),
                AccountMeta::new_readonly(pool.base.token_program, false),
                AccountMeta::new_readonly(pool.quote.token_program, false),
            ],
            data,
        };
        let states = vec![observed.clone()];
        let predicted = predict(
            std::slice::from_ref(&pool),
            &states,
            &[mid],
            &[compiled(&[swap], 9, 3)],
            move_bps * 0.9,
        )
        .expect("the swap moves the pool past the trigger");
        assert_eq!((predicted.side, predicted.signature), (Side::Sell, [3; 64]));
        predicted_count += 1;
    }
    assert!(predicted_count > 0, "a fixture pool is concentrated");
}

#[tokio::test]
async fn a_pending_dlmm_swap_is_predicted_on_its_pair() {
    use mtx_kit::protocols::meteora::dlmm;

    let (chain, instrument) = crate::venue::amm::tests::dlmm_chain();
    let pool = amm::Pool::read(&*chain, &instrument).await.expect("pool");
    let observed = amm::State::read(&*chain, &pool).await.expect("state");
    let amm::State::MeteoraDlmm { pair, .. } = &observed else {
        panic!("a DLMM state");
    };
    // A DLMM price moves only when a swap leaves the active bin: grow the
    // sell until it does, within what the state's bin arrays hold.
    let mut amount = 10u64.pow(u32::from(pool.base.asset.decimals)) / 1_000;
    let mut alone = observed.clone();
    for _ in 0..40 {
        let quoted = observed
            .quote(
                &pool.address,
                amm::Direction::BaseIn,
                amm::Mode::ExactIn,
                amount,
            )
            .expect("a sell within the state's bins");
        alone = observed.clone();
        alone.advance(&quoted).expect("advanced");
        if alone.sqrt_price_x64() < observed.sqrt_price_x64() {
            break;
        }
        amount *= 2;
    }
    let mid = observed.mid(&pool);
    let move_bps = (alone.mid(&pool) / mid).ln().abs() * 10_000.0;
    assert!(move_bps > 0.0, "the sell walks off the active bin");
    let swap = dlmm::ix::swap2(
        &Pubkey::new_unique(),
        &pool.address,
        pair,
        &dlmm::ix::MintPrograms {
            x: pool.base.token_program,
            y: pool.quote.token_program,
        },
        &dlmm::ix::Swap2 {
            swap_for_y: true,
            amount_in: amount,
            min_amount_out: 0,
            bin_arrays: vec![Pubkey::new_unique()],
            bitmap_extension: None,
        },
    );
    let states = vec![observed.clone()];
    let predicted = predict(
        std::slice::from_ref(&pool),
        &states,
        &[mid],
        &[compiled(std::slice::from_ref(&swap), 5, 4)],
        move_bps * 0.9,
    )
    .expect("the swap moves the pair past the trigger");
    assert_eq!((predicted.side, predicted.signature), (Side::Sell, [4; 64]));
}
