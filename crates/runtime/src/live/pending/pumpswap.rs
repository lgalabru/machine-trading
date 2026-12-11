//! PumpSwap's trades as pending intents: `sell`, `buy`,
//! `buy_exact_quote_in` and their v2 forms.
//!
//! Every one names the pool first and carries its amount and its threshold
//! as the two `u64`s after the discriminator (`idl/pump_amm.json`,
//! `pump-fun/pump-public-docs@e244b35`): a sell pays an exact base amount
//! for at least some quote; `buy_exact_quote_in` pays an exact quote amount
//! for at least some base; `buy` receives an exact base amount for at most
//! some quote. The pool's base is its first token, so the direction is the
//! instruction's own. [`AmmPredictor`](super::amm::AmmPredictor) quotes
//! them on a desk's PumpSwap pools like any other swap.
//!
//! Not decoded: `multi_hop_swap` (its pools are a variable list of
//! five-account groups, with one slippage bound for the whole route),
//! deposits and withdrawals (an LP amount, not a liquidity a
//! [`LiquidityChange`](mtx_core::pending::LiquidityChange) means), and
//! trades routed through another program, which a transaction before
//! replay doesn't carry.

use mtx_core::{
    feed::{Address, CompiledInstruction},
    pending::{Intent, Swap, SwapDirection},
};
use mtx_kit::protocols::pumpswap::{self as pump, ix};

use super::PendingDecoder;

const PROGRAMS: [Address; 1] = [pump::PROGRAM_ID.to_bytes()];

/// The data every trade carries: the discriminator, its amount and its
/// threshold. Older `buy`s append an optional `track_volume` flag, which
/// says nothing about the swap.
const TRADE_DATA_LEN: usize = 8 + 8 + 8;

/// Decodes top-level PumpSwap trades into [`Intent::Swap`].
pub struct PumpSwapPools;

impl PendingDecoder for PumpSwapPools {
    fn label(&self) -> &str {
        "pumpswap-pools"
    }

    fn programs(&self) -> &[Address] {
        &PROGRAMS
    }

    fn decode(&self, keys: &[Address], instruction: &CompiledInstruction) -> Option<Intent> {
        let program = *keys.get(usize::from(instruction.program))?;
        if program != PROGRAMS[0] {
            return None;
        }
        let data = instruction.data.get(..TRADE_DATA_LEN)?;
        let discriminator: [u8; 8] = data[..8].try_into().ok()?;
        let (direction, exact_in) = match discriminator {
            ix::SELL_DISCRIMINATOR | ix::SELL_V2_DISCRIMINATOR => (SwapDirection::BaseIn, true),
            ix::BUY_EXACT_QUOTE_IN_DISCRIMINATOR | ix::BUY_EXACT_QUOTE_IN_V2_DISCRIMINATOR => {
                (SwapDirection::QuoteIn, true)
            }
            ix::BUY_DISCRIMINATOR | ix::BUY_V2_DISCRIMINATOR => (SwapDirection::QuoteIn, false),
            _ => return None,
        };
        let amount = u64::from_le_bytes(data[8..16].try_into().ok()?);
        let limit = u64::from_le_bytes(data[16..24].try_into().ok()?);
        let pool = *keys.get(usize::from(*instruction.accounts.first()?))?;
        // The program refuses a trade of nothing.
        (amount > 0).then_some(Intent::Swap(Swap {
            venue: program,
            pool,
            direction,
            amount,
            limit,
            exact_in,
            price_limit: 0,
        }))
    }
}

#[cfg(test)]
mod tests {
    use mtx_kit::token::TOKEN_PROGRAM_ID;
    use solana_pubkey::Pubkey;

    use super::*;

    fn compiled(
        instruction: &solana_transaction::Instruction,
    ) -> (Vec<Address>, CompiledInstruction) {
        let mut keys = vec![instruction.program_id.to_bytes()];
        let mut accounts = Vec::new();
        for meta in &instruction.accounts {
            let at = keys
                .iter()
                .position(|k| *k == meta.pubkey.to_bytes())
                .unwrap_or_else(|| {
                    keys.push(meta.pubkey.to_bytes());
                    keys.len() - 1
                });
            accounts.push(u8::try_from(at).expect("few keys"));
        }
        (
            keys,
            CompiledInstruction {
                program: 0,
                accounts,
                data: instruction.data.clone(),
            },
        )
    }

    fn trade(trade: ix::Trade) -> (Address, Option<Intent>) {
        let pool_address = Pubkey::new_unique();
        let pool = pump::Pool {
            index: 0,
            creator: Pubkey::new_unique(),
            base_mint: Pubkey::new_unique(),
            quote_mint: pump::WRAPPED_SOL_MINT,
            pool_base_token_account: Pubkey::new_unique(),
            pool_quote_token_account: Pubkey::new_unique(),
            coin_creator: Pubkey::default(),
            is_mayhem_mode: false,
            is_cashback_coin: false,
            virtual_quote_reserves: 0,
            creator_fee_bps: 0,
            protocol_fees: 0,
            creator_fees: 0,
        };
        let programs = ix::MintPrograms {
            base: TOKEN_PROGRAM_ID,
            quote: TOKEN_PROGRAM_ID,
        };
        let built = ix::trade_v2(
            &Pubkey::new_unique(),
            &pool_address,
            &pool,
            &programs,
            &Pubkey::new_unique(),
            trade,
        );
        let (keys, instruction) = compiled(&built);
        (
            pool_address.to_bytes(),
            PumpSwapPools.decode(&keys, &instruction),
        )
    }

    #[test]
    fn each_trade_decodes_to_its_direction_mode_and_bounds() {
        let cases = [
            (
                ix::Trade::Sell {
                    base_in: 5,
                    min_quote_out: 7,
                },
                SwapDirection::BaseIn,
                true,
            ),
            (
                ix::Trade::BuyExactQuoteIn {
                    quote_in: 5,
                    min_base_out: 7,
                },
                SwapDirection::QuoteIn,
                true,
            ),
            (
                ix::Trade::Buy {
                    base_out: 5,
                    max_quote_in: 7,
                },
                SwapDirection::QuoteIn,
                false,
            ),
        ];
        for (built, direction, exact_in) in cases {
            let (pool, decoded) = trade(built);
            let Some(Intent::Swap(swap)) = decoded else {
                panic!("{built:?} is a swap");
            };
            assert_eq!(swap.pool, pool);
            assert_eq!((swap.direction, swap.exact_in), (direction, exact_in));
            assert_eq!((swap.amount, swap.limit), (5, 7));
        }
    }

    #[test]
    fn short_foreign_or_empty_trades_are_left_out() {
        let (_, decoded) = trade(ix::Trade::Sell {
            base_in: 1,
            min_quote_out: 0,
        });
        assert!(decoded.is_some());
        let keys = [pump::PROGRAM_ID.to_bytes(), Pubkey::new_unique().to_bytes()];
        let mut data = ix::SELL_V2_DISCRIMINATOR.to_vec();
        data.extend_from_slice(&[0; 15]);
        let short = CompiledInstruction {
            program: 0,
            accounts: vec![1],
            data,
        };
        assert!(PumpSwapPools.decode(&keys, &short).is_none(), "short data");
        let mut data = ix::SELL_V2_DISCRIMINATOR.to_vec();
        data.extend_from_slice(&[0; 16]);
        let empty = CompiledInstruction {
            program: 0,
            accounts: vec![1],
            data,
        };
        assert!(
            PumpSwapPools.decode(&keys, &empty).is_none(),
            "a zero amount"
        );
        let mut data = vec![9; 8];
        data.extend_from_slice(&[1; 16]);
        let other = CompiledInstruction {
            program: 0,
            accounts: vec![1],
            data,
        };
        assert!(
            PumpSwapPools.decode(&keys, &other).is_none(),
            "another instruction"
        );
    }
}
