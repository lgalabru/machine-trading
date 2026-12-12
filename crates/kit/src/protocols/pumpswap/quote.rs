//! The exact swap a PumpSwap pool executes: a constant product over the
//! base vault and the effective quote reserves, with LP, protocol and
//! coin-creator fees charged on the quote side.
//!
//! The integer math is the program's, as the MIT-licensed
//! `pump-rust-client` 0.4.1 (`src/math/amm.rs`, `src/math/fees.rs`)
//! mirrors it: every fee is `ceil(amount * bps / 10_000)`; a sell prices
//! `floor(quote * in / (base + in))` and takes the fees out of it; an
//! exact-quote-in buy splits the input into a net and its fees, then swaps
//! one atom less than the net. Checked against mainnet swaps in
//! `tests/pumpswap.rs`.

use solana_pubkey::Pubkey;

use super::{
    Error, PUMP_PROGRAM_ID,
    state::{FeeConfig, Fees, GlobalConfig, Pool},
};

/// Basis points in one whole.
const BPS: u128 = 10_000;

/// Which way a swap goes through a pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Pays base, receives quote: `sell_v2`.
    BaseIn,
    /// Pays quote, receives base: `buy_exact_quote_in_v2` or `buy_v2`.
    QuoteIn,
}

/// What a quote reads of a pool at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reserves {
    /// The base vault's balance.
    pub base: u64,
    /// The quote vault's balance, fees waiting to be swept included.
    pub quote_vault: u64,
    /// The base mint's supply, which sizes the market cap a tier keys on.
    pub base_mint_supply: u64,
}

/// A quoted swap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quote {
    pub direction: Direction,
    /// What the trader pays, fees included.
    pub amount_in: u64,
    /// What the trader receives.
    pub amount_out: u64,
    pub fees: Fees,
    pub lp_fee: u64,
    pub protocol_fee: u64,
    pub creator_fee: u64,
    /// How much the swap moves the base vault and the effective quote
    /// reserves, which are what the next swap prices against. The protocol
    /// and creator fees never count as reserves: a v1 trade pays them out,
    /// a v2 trade keeps them in the vault and subtracts them from
    /// `virtual_quote_reserves`, so both move the effective reserves alike.
    pub base_delta: i128,
    pub effective_quote_delta: i128,
}

/// The quote reserves the curve prices against: the vault plus the signed
/// `virtual_quote_reserves`, which the program keeps non-negative and
/// within a `u64`.
pub fn effective_quote_reserve(pool: &Pool, quote_vault: u64) -> Result<u64, Error> {
    i128::from(quote_vault)
        .checked_add(pool.virtual_quote_reserves)
        .and_then(|v| u64::try_from(v).ok())
        .ok_or(Error::Arithmetic)
}

/// The vault's balance a sell can be paid out of: fees waiting to be swept
/// aren't liquidity.
pub fn real_quote_reserve(pool: &Pool, quote_vault: u64) -> Result<u64, Error> {
    pool.protocol_fees
        .checked_add(pool.creator_fees)
        .and_then(|waiting| quote_vault.checked_sub(waiting))
        .ok_or(Error::Arithmetic)
}

/// Pools whose answer a thread remembers: `find_program_address` hashes and
/// checks the curve for up to 255 seeds (microseconds), and sizing one cycle
/// asks it of the same two pools about eighty times. 64 covers a desk's
/// watched pools per pass; a collision only recomputes.
const PUMP_POOL_MEMO_SLOTS: usize = 64;

thread_local! {
    static PUMP_POOL_MEMO: std::cell::RefCell<[Option<(Pubkey, Pubkey, bool)>; PUMP_POOL_MEMO_SLOTS]> =
        const { std::cell::RefCell::new([None; PUMP_POOL_MEMO_SLOTS]) };
}

/// Whether `pool` is one Pump's migration created: its creator is the base
/// mint's `pool-authority` PDA of the Pump program. Such pools pay the
/// tiered schedule. The answer depends only on the base mint and the
/// creator, so it is remembered per thread.
pub fn is_pump_pool(pool: &Pool) -> bool {
    let key = pool.base_mint.as_ref();
    // A mint address is a hash or a point: its first bytes are uniform.
    let slot = usize::from(u16::from_le_bytes([key[0], key[1]])) % PUMP_POOL_MEMO_SLOTS;
    let remembered = PUMP_POOL_MEMO.with_borrow(|memo| {
        memo[slot]
            .filter(|(mint, creator, _)| *mint == pool.base_mint && *creator == pool.creator)
            .map(|(_, _, pump)| pump)
    });
    if let Some(pump) = remembered {
        debug_assert_eq!(pump, derive_is_pump_pool(pool), "a remembered answer holds");
        return pump;
    }
    let pump = derive_is_pump_pool(pool);
    PUMP_POOL_MEMO.with_borrow_mut(|memo| memo[slot] = Some((pool.base_mint, pool.creator, pump)));
    pump
}

fn derive_is_pump_pool(pool: &Pool) -> bool {
    Pubkey::find_program_address(
        &[b"pool-authority", pool.base_mint.as_ref()],
        &PUMP_PROGRAM_ID,
    )
    .0 == pool.creator
}

/// The fees `pool` charges at these reserves: its schedule entry for its
/// market cap, with the pool's own creator rate in place of the schedule's
/// while the global config allows it.
pub fn fee_bps(
    pool: &Pool,
    global: &GlobalConfig,
    fee_config: &FeeConfig,
    base_reserve: u64,
    quote_reserve: u64,
    base_mint_supply: u64,
) -> Result<Fees, Error> {
    if base_reserve == 0 {
        return Err(Error::Liquidity);
    }
    let market_cap =
        u128::from(quote_reserve) * u128::from(base_mint_supply) / u128::from(base_reserve);
    let mut fees = fee_config
        .fees_for(is_pump_pool(pool), market_cap, &pool.quote_mint)
        .ok_or(Error::Unsupported)?;
    if global.creator_fee_configurable && pool.creator_fee_bps != 0 {
        fees.creator_fee_bps = pool.creator_fee_bps;
    }
    Ok(fees)
}

/// `ceil(amount * bps / 10_000)`.
fn fee(amount: u128, bps: u64) -> u128 {
    (amount * u128::from(bps)).div_ceil(BPS)
}

/// The exact-in swap of `amount_in` atoms through `pool`.
pub fn quote_exact_in(
    pool: &Pool,
    global: &GlobalConfig,
    fee_config: &FeeConfig,
    reserves: &Reserves,
    direction: Direction,
    amount_in: u64,
) -> Result<Quote, Error> {
    if amount_in == 0 {
        return Err(Error::Limit);
    }
    let quote_reserve = effective_quote_reserve(pool, reserves.quote_vault)?;
    if reserves.base == 0 || quote_reserve == 0 {
        return Err(Error::Liquidity);
    }
    let fees = fee_bps(
        pool,
        global,
        fee_config,
        reserves.base,
        quote_reserve,
        reserves.base_mint_supply,
    )?;
    let creator_bps = if pool.coin_creator == Pubkey::default() {
        0
    } else {
        fees.creator_fee_bps
    };
    let base = u128::from(reserves.base);
    let quote = u128::from(quote_reserve);
    match direction {
        Direction::BaseIn => {
            if global.sells_disabled() {
                return Err(Error::Inactive);
            }
            let input = u128::from(amount_in);
            let raw = quote * input / (base + input);
            let lp = fee(raw, fees.lp_fee_bps);
            let protocol = fee(raw, fees.protocol_fee_bps);
            let creator = fee(raw, creator_bps);
            let out = raw
                .checked_sub(lp + protocol + creator)
                .filter(|out| *out > 0)
                .ok_or(Error::Liquidity)?;
            // The program pays the seller out of the real vault.
            if u128::from(real_quote_reserve(pool, reserves.quote_vault)?) < raw - lp {
                return Err(Error::Liquidity);
            }
            Ok(Quote {
                direction,
                amount_in,
                amount_out: narrow(out)?,
                fees,
                lp_fee: narrow(lp)?,
                protocol_fee: narrow(protocol)?,
                creator_fee: narrow(creator)?,
                base_delta: i128::from(amount_in),
                effective_quote_delta: -i128::try_from(raw - lp).map_err(|_| Error::Arithmetic)?,
            })
        }
        Direction::QuoteIn => {
            if global.buys_disabled() {
                return Err(Error::Inactive);
            }
            let input = u128::from(amount_in);
            let bps = [fees.lp_fee_bps, fees.protocol_fee_bps, creator_bps];
            let total_bps: u128 = bps.iter().map(|b| u128::from(*b)).sum();
            let unshaved = input * BPS / (BPS + total_bps);
            if unshaved == 0 {
                return Err(Error::Limit);
            }
            // Each fee is charged on the net before any shave.
            let [lp, protocol, creator] = bps.map(|b| fee(unshaved, b));
            let cost = unshaved + lp + protocol + creator;
            let net = if cost > input {
                unshaved
                    .checked_sub(cost - input)
                    .filter(|n| *n > 0)
                    .ok_or(Error::Limit)?
            } else {
                unshaved
            };
            let swapped = net - 1;
            let out = swapped * base / (quote + swapped);
            if out == 0 {
                return Err(Error::Limit);
            }
            let paid = net + lp + protocol + creator;
            assert!(paid <= input, "an exact-in buy never pays past its input");
            Ok(Quote {
                direction,
                amount_in: narrow(paid)?,
                amount_out: narrow(out)?,
                fees,
                lp_fee: narrow(lp)?,
                protocol_fee: narrow(protocol)?,
                creator_fee: narrow(creator)?,
                base_delta: -i128::try_from(out).map_err(|_| Error::Arithmetic)?,
                effective_quote_delta: i128::try_from(net + lp).map_err(|_| Error::Arithmetic)?,
            })
        }
    }
}

/// The `buy_v2` that receives exactly `base_out`: the raw quote the curve
/// asks, rounded up, plus its fees.
pub fn quote_buy_exact_out(
    pool: &Pool,
    global: &GlobalConfig,
    fee_config: &FeeConfig,
    reserves: &Reserves,
    base_out: u64,
) -> Result<Quote, Error> {
    if base_out == 0 {
        return Err(Error::Limit);
    }
    if global.buys_disabled() {
        return Err(Error::Inactive);
    }
    let quote_reserve = effective_quote_reserve(pool, reserves.quote_vault)?;
    if reserves.base == 0 || quote_reserve == 0 || base_out >= reserves.base {
        return Err(Error::Liquidity);
    }
    let fees = fee_bps(
        pool,
        global,
        fee_config,
        reserves.base,
        quote_reserve,
        reserves.base_mint_supply,
    )?;
    let out = u128::from(base_out);
    let raw = (u128::from(quote_reserve) * out).div_ceil(u128::from(reserves.base) - out);
    let lp = fee(raw, fees.lp_fee_bps);
    let protocol = fee(raw, fees.protocol_fee_bps);
    let creator = if pool.coin_creator == Pubkey::default() {
        0
    } else {
        fee(raw, fees.creator_fee_bps)
    };
    Ok(Quote {
        direction: Direction::QuoteIn,
        amount_in: narrow(raw + lp + protocol + creator)?,
        amount_out: base_out,
        fees,
        lp_fee: narrow(lp)?,
        protocol_fee: narrow(protocol)?,
        creator_fee: narrow(creator)?,
        base_delta: -i128::from(base_out),
        effective_quote_delta: i128::try_from(raw + lp).map_err(|_| Error::Arithmetic)?,
    })
}

fn narrow(value: u128) -> Result<u64, Error> {
    u64::try_from(value).map_err(|_| Error::Arithmetic)
}

/// `reserves` once `quote` has executed, for quoting the next swap in the
/// same block: the effective quote change lands on the vault balance, which
/// leaves the effective reserves exactly where the program puts them.
pub fn advance(reserves: &Reserves, quote: &Quote) -> Result<Reserves, Error> {
    let shift = |value: u64, delta: i128| {
        i128::from(value)
            .checked_add(delta)
            .and_then(|v| u64::try_from(v).ok())
            .ok_or(Error::Arithmetic)
    };
    Ok(Reserves {
        base: shift(reserves.base, quote.base_delta)?,
        quote_vault: shift(reserves.quote_vault, quote.effective_quote_delta)?,
        base_mint_supply: reserves.base_mint_supply,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocols::pumpswap::state::FeeTier;

    fn pool(coin_creator: Pubkey) -> Pool {
        Pool {
            index: 0,
            creator: Pubkey::new_unique(),
            base_mint: Pubkey::new_unique(),
            quote_mint: super::super::WRAPPED_SOL_MINT,
            pool_base_token_account: Pubkey::new_unique(),
            pool_quote_token_account: Pubkey::new_unique(),
            coin_creator,
            is_mayhem_mode: false,
            is_cashback_coin: false,
            virtual_quote_reserves: 0,
            creator_fee_bps: 0,
            protocol_fees: 0,
            creator_fees: 0,
        }
    }

    fn global() -> GlobalConfig {
        GlobalConfig {
            disable_flags: 0,
            buyback_fee_recipients: [Pubkey::default(); 8],
            creator_fee_configurable: true,
        }
    }

    fn flat(lp: u64, protocol: u64, creator: u64) -> FeeConfig {
        let fees = Fees {
            lp_fee_bps: lp,
            protocol_fee_bps: protocol,
            creator_fee_bps: creator,
        };
        FeeConfig {
            flat_fees: fees,
            fee_tiers: vec![FeeTier {
                market_cap_lamports_threshold: 0,
                fees,
            }],
            stable_fee_tiers: vec![],
            exotic_flat_fees: Fees::default(),
        }
    }

    const RESERVES: Reserves = Reserves {
        base: 1_000_000_000,
        quote_vault: 50_000_000_000,
        base_mint_supply: 1_000_000_000_000,
    };

    #[test]
    fn a_sell_takes_rounded_up_fees_out_of_the_curve_price() {
        let quote = quote_exact_in(
            &pool(Pubkey::new_unique()),
            &global(),
            &flat(20, 5, 5),
            &RESERVES,
            Direction::BaseIn,
            1_000_000,
        )
        .unwrap();
        // floor(50e9 * 1e6 / (1e9 + 1e6)) = 49_950_049.
        let raw = 49_950_049u64;
        // ceil(49_950_049 * 20 / 10_000) = ceil(99_900.098).
        assert_eq!(quote.lp_fee, 99_901);
        assert_eq!(quote.protocol_fee, 24_976, "ceil(24_975.0245)");
        assert_eq!(
            quote.amount_out,
            raw - quote.lp_fee - quote.protocol_fee - quote.creator_fee
        );
        assert_eq!(quote.effective_quote_delta, -i128::from(raw - quote.lp_fee));
    }

    #[test]
    fn no_coin_creator_pays_no_creator_fee() {
        let quote = quote_exact_in(
            &pool(Pubkey::default()),
            &global(),
            &flat(20, 5, 30),
            &RESERVES,
            Direction::BaseIn,
            1_000_000,
        )
        .unwrap();
        assert_eq!(quote.creator_fee, 0);
    }

    #[test]
    fn an_exact_in_buy_pays_at_most_its_input_and_swaps_one_atom_less() {
        let input = 1_000_000_007;
        let quote = quote_exact_in(
            &pool(Pubkey::new_unique()),
            &global(),
            &flat(20, 5, 5),
            &RESERVES,
            Direction::QuoteIn,
            input,
        )
        .unwrap();
        assert!(quote.amount_in <= input);
        assert!(
            input - quote.amount_in < 3,
            "the split loses at most rounding"
        );
        let net = quote.amount_in - quote.lp_fee - quote.protocol_fee - quote.creator_fee;
        let expected = u128::from(net - 1) * u128::from(RESERVES.base)
            / (u128::from(RESERVES.quote_vault) + u128::from(net - 1));
        assert_eq!(u128::from(quote.amount_out), expected);
    }

    #[test]
    fn exact_out_buy_round_trips_through_its_own_reserves() {
        let quote = quote_buy_exact_out(
            &pool(Pubkey::new_unique()),
            &global(),
            &flat(20, 5, 5),
            &RESERVES,
            10_000,
        )
        .unwrap();
        assert_eq!(quote.amount_out, 10_000);
        let after = advance(&RESERVES, &quote).unwrap();
        assert_eq!(after.base, RESERVES.base - 10_000);
        assert!(after.quote_vault > RESERVES.quote_vault);
    }

    #[test]
    fn waiting_fees_lower_the_reserve_and_cap_the_payout() {
        let mut waiting = pool(Pubkey::new_unique());
        waiting.protocol_fees = 40_000_000_000;
        waiting.virtual_quote_reserves = -40_000_000_000;
        assert_eq!(
            effective_quote_reserve(&waiting, RESERVES.quote_vault),
            Ok(10_000_000_000),
            "waiting fees are no liquidity"
        );
        // A boosted pool prices against more than its vault really holds:
        // a sell the curve would pay past the real vault is refused.
        let mut boosted = waiting.clone();
        boosted.virtual_quote_reserves = 0;
        let fees = flat(20, 5, 5);
        let sell = |pool: &Pool, amount| {
            quote_exact_in(pool, &global(), &fees, &RESERVES, Direction::BaseIn, amount)
        };
        assert!(sell(&boosted, 1_000_000).is_ok());
        assert_eq!(sell(&boosted, u64::MAX / 4), Err(Error::Liquidity));
    }

    #[test]
    fn a_migrated_pool_is_recognised_by_its_creator() {
        // The pool the program's README shows: index 0, created by the
        // coin's `pool-authority` PDA on migration.
        let mut migrated = pool(Pubkey::default());
        migrated.base_mint = "7LSsEoJGhLeZzGvDofTdNg7M3JttxQqGWNLo6vWMpump"
            .parse()
            .unwrap();
        migrated.creator = "9XDYTfQKwW8sHPqnFdUreMmtmffmkHVPGTNV2e3LKxNW"
            .parse()
            .unwrap();
        assert!(is_pump_pool(&migrated));
        migrated.creator = Pubkey::new_unique();
        assert!(
            !is_pump_pool(&migrated),
            "any other creator pays the flat fees"
        );
    }

    #[test]
    fn the_remembered_answer_matches_the_derivation_through_collisions() {
        // More pools than memo slots, asked twice each and interleaved:
        // collisions and evictions recompute, never answer for another pool.
        let pools: Vec<Pool> = (0..4 * PUMP_POOL_MEMO_SLOTS)
            .map(|n| {
                let mut p = pool(Pubkey::default());
                p.base_mint = Pubkey::new_unique();
                if n % 3 == 0 {
                    p.creator = derive_pump_authority(&p.base_mint);
                }
                p
            })
            .collect();
        for _ in 0..2 {
            for p in &pools {
                assert_eq!(is_pump_pool(p), derive_is_pump_pool(p));
            }
        }
        assert!(pools.iter().filter(|p| is_pump_pool(p)).count() > PUMP_POOL_MEMO_SLOTS);
    }

    fn derive_pump_authority(mint: &Pubkey) -> Pubkey {
        Pubkey::find_program_address(&[b"pool-authority", mint.as_ref()], &PUMP_PROGRAM_ID).0
    }

    #[test]
    fn disabled_sides_and_empty_pools_are_refused() {
        let mut off = global();
        off.disable_flags = 1 << 4;
        assert_eq!(
            quote_exact_in(
                &pool(Pubkey::default()),
                &off,
                &flat(20, 5, 5),
                &RESERVES,
                Direction::BaseIn,
                1
            ),
            Err(Error::Inactive)
        );
        let empty = Reserves {
            base: 0,
            ..RESERVES
        };
        assert_eq!(
            quote_exact_in(
                &pool(Pubkey::default()),
                &global(),
                &flat(20, 5, 5),
                &empty,
                Direction::QuoteIn,
                1_000
            ),
            Err(Error::Liquidity)
        );
    }
}
