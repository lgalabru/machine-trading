//! Concentrated-liquidity pools as [`Venue`]s (`specs/markets/amm.md`):
//! Orca Whirlpool (venue `orca`) and Raydium CLMM (venue `raydium`), the
//! two programs that carried about three quarters of atomic arbitrage's
//! profit (`docs/adr/0002-shared-trading-contracts.md`). Each pool is an
//! `amm` instrument named by its account address, since a pair has many
//! pools: `orca:amm:Czfq3xZZDmsdGdUyrNLtRhGc47cXcZtLG4crryfu44zE`.
//!
//! A pool's base is its first token (Whirlpool's A, Raydium's 0) and its
//! quote the second: SOL/USDC on both. Every price here comes from the
//! kit's exact quotes (`mtx_kit::protocols::orca::whirlpool`,
//! `mtx_kit::protocols::raydium::clmm`), which reproduce each program's
//! integer math, so what a market or a seat says a swap does is what the
//! program will do on the same state, to the atom. A route lives on its
//! last atom.
//!
//! - **Top**: the price of a small swap each way ([`TOP_SWAP_BASE_DIVISOR`]),
//!   fees included, as the profile's Prices section says.
//! - **Holdings**: both assets in the owner's wallet, base first, as a spot
//!   market reports them (a pool has no account of the owner's to hold
//!   anything else in, until liquidity positions are offered).
//! - **Fills**: one per transaction that moved the pool's two vaults in
//!   opposite directions, at the price the vaults recorded. A transaction
//!   that swaps through the same pool twice nets to one fill, and the
//!   taker is the transaction's fee payer; both are exact for a seat's own
//!   swaps, which are one per transaction and signed by their owner.
//! - **Seat**: executes `swap` only, as `swap_v2` after its token accounts,
//!   with the line's limit as the program's own threshold
//!   ([`SwapOrder::from_swap`]), so a pool that moved past the limit
//!   refuses the swap on chain. It reads and sends through an injected
//!   [`ChainClient`], so the same seat runs on any client a host hands it.
//!
//! Not covered: Token-2022 transfer fees and hooks (the kit's quotes don't
//! model them), liquidity positions, and the other pool programs the
//! profile lists (Raydium AMM v4 and CPMM, Meteora).

use std::{str::FromStr as _, sync::Arc};

use async_trait::async_trait;
use mtx_core::{
    Asset, Decimal, Holding, Holdings, InstrumentId, Side as CoreSide, VenueId,
    control::AccountRole,
    mandate::{MarketKind, MarketRef},
};
use mtx_kit::{
    Action, AmountUnit, Planned, SendState, Sent, Side,
    chain::{
        AddressLookupTableAccount, ChainClient, RpcChainClient, TransactionPlan,
        TransactionSummary, token,
    },
    protocols::{
        USDC_MINT,
        meteora::{damm_v2 as damm, dlmm},
        orca::whirlpool,
        pumpswap as pump,
        raydium::clmm,
        spot::MarketFill,
    },
    token::Transfers,
};
use solana_keypair::Keypair;
use solana_pubkey::Pubkey;
use solana_signer::Signer;
use solana_transaction::Instruction;

use super::{Built, Market, Seat, SeatChain, SeatResult, Venue, not_offered, sent_on};
use crate::{Error, Result, reads::INTERNAL_RPC_TIMEOUT};

/// The venues this module offers pools on: one per [`Program`]
/// (`programs_are_exhaustive_and_distinct` holds the two together).
pub const VENUES: [&str; 5] = [
    whirlpool::VENUE,
    clmm::VENUE,
    "meteora",
    dlmm::VENUE,
    pump::VENUE,
];

/// A small swap, for the top: a base unit divided by this. A thousandth of
/// a SOL is 15 cents at $150, small enough to move no pool, and its output
/// is hundreds of thousands of USDC atoms, so the price reads to about six
/// digits.
pub const TOP_SWAP_BASE_DIVISOR: u64 = 1_000;

/// Tick arrays read ahead of a Raydium swap, each way: as many as the kit's
/// fork test reads, more than its largest swap (1,500 SOL) entered.
const CLMM_TICK_ARRAYS_READ_MAX: usize = 16;

/// Transactions [`Market::fills`] reads in one call. A session step lists a
/// few hundred at most; a mainnet pool sees thousands a minute, which this
/// reader isn't for, so more is refused rather than read for minutes.
const FILL_TRANSACTIONS_MAX: usize = 10_000;

/// Decimals a mint may have: `10^decimals` must fit the arithmetic here.
const MINT_DECIMALS_MAX: u8 = 18;

/// The clock sysvar, whose Unix time the quotes need: a Raydium pool's
/// open time and both programs' dynamic fees depend on it.
const CLOCK_SYSVAR: Pubkey = solana_pubkey::pubkey!("SysvarC1ock11111111111111111111111111111111");

const WRAPPED_SOL_MINT: Pubkey =
    solana_pubkey::pubkey!("So11111111111111111111111111111111111111112");

/// The pool programs this module trades. Every lookup by id, venue or
/// protocol iterates or matches all of them, so a new program can't be
/// forgotten by one of them (`programs_are_exhaustive_and_distinct`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Program {
    MeteoraDammV2,
    Whirlpool,
    RaydiumClmm,
    PumpSwap,
    MeteoraDlmm,
}

mtx_core::variants!(Program::ALL = [MeteoraDammV2, Whirlpool, RaydiumClmm, PumpSwap, MeteoraDlmm]);

impl Program {
    /// The program a venue's pools run on.
    pub fn of_venue(venue: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|program| program.venue() == venue)
    }

    /// The venue name pools of this program are listed under.
    pub fn venue(self) -> &'static str {
        match self {
            Self::MeteoraDammV2 => "meteora",
            Self::Whirlpool => whirlpool::VENUE,
            Self::RaydiumClmm => clmm::VENUE,
            Self::PumpSwap => pump::VENUE,
            Self::MeteoraDlmm => dlmm::VENUE,
        }
    }

    /// The program whose id is `id`, if this module trades it.
    pub fn of_id(id: &Pubkey) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|program| program.id() == *id)
    }

    /// The program as execution records and failure catalogs name it.
    pub fn protocol(self) -> mtx_core::failure::Protocol {
        use mtx_core::failure::Protocol;
        match self {
            Self::MeteoraDammV2 => Protocol::MeteoraDammV2,
            Self::Whirlpool => Protocol::OrcaWhirlpool,
            Self::RaydiumClmm => Protocol::RaydiumClmm,
            Self::PumpSwap => Protocol::PumpSwap,
            Self::MeteoraDlmm => Protocol::MeteoraDlmm,
        }
    }

    pub fn id(self) -> Pubkey {
        match self {
            Self::MeteoraDammV2 => damm::PROGRAM_ID,
            Self::Whirlpool => whirlpool::PROGRAM_ID,
            Self::RaydiumClmm => clmm::PROGRAM_ID,
            Self::PumpSwap => pump::PROGRAM_ID,
            Self::MeteoraDlmm => dlmm::PROGRAM_ID,
        }
    }

    /// Compute units one swap may need: each kit's own figure for a swap
    /// that crosses many ticks.
    pub fn compute_unit_limit(self) -> u32 {
        match self {
            // Conservative transaction ceiling until fork measurements set a tighter bound.
            // The fork measured <15k CU for classic-token swaps. Allow
            // headroom for supported Token2022 metadata accounts and CPI.
            Self::MeteoraDammV2 => 100_000,
            Self::Whirlpool => whirlpool::COMPUTE_UNIT_LIMIT,
            Self::RaydiumClmm => clmm::COMPUTE_UNIT_LIMIT,
            Self::PumpSwap => pump::COMPUTE_UNIT_LIMIT,
            Self::MeteoraDlmm => dlmm::COMPUTE_UNIT_LIMIT,
        }
    }

    /// Compute units one leg of a multi-pool round trip is budgeted:
    /// leaders rank by priority per requested unit, so a cycle requesting
    /// each kit's worst case (Orca's is the whole 1.4M transaction ceiling)
    /// divides its bid by several times what it uses. These budgets cover
    /// the 99th percentile of mainnet arbitrage transactions through each
    /// venue, measured on 2026-12-11 over 200,000 successful multi-swap
    /// transactions (Orca 255k and Raydium CLMM 282k for a whole one-venue
    /// transaction including its bot's own program; two PumpSwap swaps
    /// 166k; three DLMM swaps 284k). A leg that needs more fails on compute,
    /// a cheap revert the expiry and failure accounting already bound.
    pub fn round_trip_compute_unit_limit(self) -> u32 {
        let limit = match self {
            Self::MeteoraDammV2 => 100_000,
            Self::Whirlpool => 200_000,
            Self::RaydiumClmm => 250_000,
            Self::PumpSwap => 100_000,
            Self::MeteoraDlmm => 150_000,
        };
        assert!(
            limit <= self.compute_unit_limit(),
            "a round trip's budget never exceeds the kit's worst case"
        );
        limit
    }
}

/// One of a pool's two tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub mint: Pubkey,
    /// The mint's owner: SPL Token or Token-2022.
    pub token_program: Pubkey,
    /// The pool's account holding it.
    pub vault: Pubkey,
    pub asset: Asset,
}

impl Token {
    fn units(&self, atoms: i128) -> Decimal {
        Decimal::from_i128_with_scale(atoms, u32::from(self.asset.decimals))
    }
}

/// A pool, as read once: what never changes about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pool {
    pub instrument: MarketRef,
    pub address: Pubkey,
    pub program: Program,
    /// Token A (Whirlpool) or 0 (Raydium).
    pub base: Token,
    /// Token B or 1.
    pub quote: Token,
}

impl Pool {
    /// The pool `instrument` names, read through `chain`: it must be an
    /// account of its venue's program.
    pub async fn read(chain: &dyn ChainClient, instrument: &MarketRef) -> Result<Self> {
        let label = instrument.to_string();
        let program = Program::of_venue(&instrument.venue)
            .filter(|_| instrument.kind == MarketKind::Amm)
            .ok_or_else(|| not_offered(&VenueId::new(&instrument.venue), instrument))?;
        let address: Pubkey = instrument
            .symbol
            .parse()
            .map_err(|_| venue_error(&label, "a pool's symbol is its address"))?;
        let account = chain
            .get_account(&address)
            .await
            .map_err(|e| venue_error(&label, e))?
            .ok_or_else(|| venue_error(&label, "no pool at its address"))?;
        if account.owner != program.id() {
            return Err(venue_error(
                &label,
                format!("owned by {}, not {}", account.owner, program.id()),
            ));
        }
        let [(base_mint, base_vault), (quote_mint, quote_vault)] = match program {
            Program::MeteoraDammV2 => {
                let decoded = damm::Pool::decode(&account.owner, &account.data)
                    .map_err(|e| venue_error(&label, e))?;
                let [a, b] = decoded.mints();
                let [va, vb] = decoded.vaults();
                [(a, va), (b, vb)]
            }

            Program::Whirlpool => {
                let pool = whirlpool::Whirlpool::decode(&account.data)
                    .map_err(|e| venue_error(&label, e))?;
                [
                    (pool.token_mint_a, pool.token_vault_a),
                    (pool.token_mint_b, pool.token_vault_b),
                ]
            }
            Program::RaydiumClmm => {
                let pool = clmm::Pool::decode(&account.data).map_err(|e| venue_error(&label, e))?;
                [
                    (pool.token_mint_0, pool.token_vault_0),
                    (pool.token_mint_1, pool.token_vault_1),
                ]
            }
            Program::PumpSwap => {
                let pool = pump::Pool::decode(&account.data).map_err(|e| venue_error(&label, e))?;
                [
                    (pool.base_mint, pool.pool_base_token_account),
                    (pool.quote_mint, pool.pool_quote_token_account),
                ]
            }
            Program::MeteoraDlmm => {
                let pair =
                    dlmm::LbPair::decode(&account.data).map_err(|e| venue_error(&label, e))?;
                [
                    (pair.token_x_mint, pair.reserve_x),
                    (pair.token_y_mint, pair.reserve_y),
                ]
            }
        };
        assert_ne!(base_mint, quote_mint, "{label}: a pool of one mint");
        Ok(Self {
            instrument: instrument.clone(),
            address,
            program,
            base: token_of(chain, &label, base_mint, base_vault).await?,
            quote: token_of(chain, &label, quote_mint, quote_vault).await?,
        })
    }
}

/// A pool's token: its mint read for its program and decimals.
async fn token_of(
    chain: &dyn ChainClient,
    label: &str,
    mint: Pubkey,
    vault: Pubkey,
) -> Result<Token> {
    let read = token::read_mint(chain, &mint)
        .await
        .map_err(|e| venue_error(label, format!("mint {mint}: {e}")))?;
    if read.decimals > MINT_DECIMALS_MAX {
        return Err(venue_error(
            label,
            format!("mint {mint} has {} decimals", read.decimals),
        ));
    }
    let symbol = match mint {
        WRAPPED_SOL_MINT => "SOL".to_string(),
        USDC_MINT => "USDC".to_string(),
        other => other.to_string(),
    };
    Ok(Token {
        mint,
        token_program: read.program,
        vault,
        asset: Asset::new(mint.to_string(), symbol, read.decimals)
            .map_err(|e| venue_error(label, e))?,
    })
}

fn venue_error(label: impl Into<String>, reason: impl ToString) -> Error {
    Error::Transaction {
        label: label.into(),
        reason: reason.to_string(),
    }
}

/// The pools of one venue (`orca` or `raydium`) a session trades, read
/// through one client.
pub struct Amm {
    id: VenueId,
    chain: Arc<dyn ChainClient>,
    pools: Vec<Pool>,
}

impl Amm {
    /// The venue `venue`, offering the pools `instruments` name.
    pub async fn connect(
        venue: &str,
        chain: Arc<dyn ChainClient>,
        instruments: &[MarketRef],
    ) -> Result<Self> {
        let id = VenueId::new(venue);
        let mut pools = Vec::with_capacity(instruments.len());
        for instrument in instruments {
            if instrument.venue != venue {
                return Err(not_offered(&id, instrument));
            }
            pools.push(Pool::read(chain.as_ref(), instrument).await?);
        }
        Ok(Self { id, chain, pools })
    }

    pub fn pools(&self) -> &[Pool] {
        &self.pools
    }
}

#[async_trait]
impl Venue for Amm {
    fn id(&self) -> &VenueId {
        &self.id
    }

    fn markets(&self) -> Vec<MarketRef> {
        self.pools.iter().map(|p| p.instrument.clone()).collect()
    }

    async fn market(&self, instrument: &MarketRef) -> Result<Box<dyn Market>> {
        let pool = self
            .pools
            .iter()
            .find(|p| p.instrument == *instrument)
            .ok_or_else(|| not_offered(&self.id, instrument))?;
        Ok(Box::new(PoolMarket {
            pool: pool.clone(),
            chain: self.chain.clone(),
        }))
    }
}

/// Which token a swap pays in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Pays base, receives quote: a sell.
    BaseIn,
    /// Pays quote, receives base: a buy.
    QuoteIn,
}

mtx_core::variants!(Direction::ALL = [BaseIn, QuoteIn]);

/// Which side of a swap its amount fixes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The amount is what goes in, fee included.
    ExactIn,
    /// The amount is what comes out.
    ExactOut,
}

/// A swap, quoted on one state of its pool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quoted {
    pub direction: Direction,
    pub mode: Mode,
    /// Atoms of the token paid, fee included: the input vault's increase.
    pub amount_in: u64,
    /// Atoms of the token received: the output vault's decrease.
    pub amount_out: u64,
    /// The tick arrays `swap_v2` needs, in order.
    tick_arrays: Vec<Pubkey>,
    /// Where the swap leaves its pool, for [`State::advance`].
    end: End,
}

/// Where a swap leaves its pool.
#[derive(Debug, Clone, PartialEq, Eq)]
enum End {
    /// A concentrated-liquidity pool's price, tick and liquidity.
    Clmm(SwapEnd),
    /// A constant-product pool's quote, which moves its reserves.
    Reserves(pump::Quote),
    /// A Meteora DAMM v2 quote, which moves a concentrated pool's price.
    Damm(damm::Direction, damm::Quote),
    /// A DLMM quote, which empties bins and moves the active one.
    Dlmm(Box<dlmm::Quote>),
}

/// A concentrated-liquidity pool's price, tick and active liquidity after
/// a swap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SwapEnd {
    sqrt_price_x64: u128,
    tick: i32,
    liquidity: u128,
}

impl Quoted {
    /// The amount the swap fixed: what goes in for exact in, out for exact
    /// out.
    pub fn fixed(&self) -> u64 {
        match self.mode {
            Mode::ExactIn => self.amount_in,
            Mode::ExactOut => self.amount_out,
        }
    }

    /// Quote units per base unit, fees included.
    pub fn price(&self, pool: &Pool) -> Option<f64> {
        let (base, quote) = match self.direction {
            Direction::BaseIn => (self.amount_in, self.amount_out),
            Direction::QuoteIn => (self.amount_out, self.amount_in),
        };
        if base == 0 {
            return None;
        }
        let units =
            |atoms: u64, token: &Token| atoms as f64 / 10f64.powi(token.asset.decimals.into());
        Some(units(quote, &pool.quote) / units(base, &pool.base))
    }
}

/// What a quote through a pool needs, read at one moment: the pool's
/// state, the tick arrays a swap either way may enter, and the clock.
#[derive(Debug, Clone)]
pub enum State {
    MeteoraDammV2 {
        snapshot: damm::Snapshot,
    },
    Whirlpool {
        pool: whirlpool::Whirlpool,
        tick_arrays: Vec<whirlpool::TickArray>,
        oracle: Option<whirlpool::Oracle>,
        timestamp_s: u64,
    },
    RaydiumClmm {
        pool: clmm::Pool,
        config: clmm::AmmConfig,
        /// Boxed: its bitmaps are kilobytes, the rest of the state isn't.
        extension: Option<Box<clmm::BitmapExtension>>,
        tick_arrays: Vec<clmm::TickArray>,
        timestamp_s: u64,
    },
    PumpSwap {
        pool: pump::Pool,
        global: pump::GlobalConfig,
        fees: pump::FeeConfig,
        reserves: pump::Reserves,
    },
    MeteoraDlmm {
        pair: dlmm::LbPair,
        bins: dlmm::Bins,
        /// Whether the pair has a bitmap extension, which a swap then names.
        has_extension: bool,
        /// The mints' Token-2022 transfer fees at the bank's epoch, X to Y.
        transfers_x_to_y: Transfers,
        /// The bank's slot and time, which activation and fees read.
        slot: u64,
        timestamp_s: i64,
    },
}

impl State {
    /// `pool`'s state now.
    pub async fn read(chain: &dyn ChainClient, pool: &Pool) -> Result<Self> {
        let label = pool.instrument.to_string();
        if pool.program == Program::MeteoraDammV2 {
            let snapshot = damm::read::read(chain, pool.address)
                .await
                .map_err(|e| venue_error(&label, e))?;
            if snapshot.pool().mints() != [pool.base.mint, pool.quote.mint]
                || snapshot.pool().vaults() != [pool.base.vault, pool.quote.vault]
            {
                return Err(venue_error(&label, "pool identities changed"));
            }
            return Ok(Self::MeteoraDammV2 { snapshot });
        }
        let data = read_data(chain, &label, &pool.address)
            .await?
            .ok_or_else(|| venue_error(&label, "the pool is gone"))?;
        match pool.program {
            Program::MeteoraDammV2 => Err(venue_error(
                &label,
                "Meteora requires an owner-validated coherent snapshot",
            )),
            Program::Whirlpool => {
                let decoded =
                    whirlpool::Whirlpool::decode(&data).map_err(|e| venue_error(&label, e))?;
                read_whirlpool(chain, &label, &pool.address, decoded).await
            }
            Program::RaydiumClmm => {
                let decoded = clmm::Pool::decode(&data).map_err(|e| venue_error(&label, e))?;
                read_clmm(chain, &label, &pool.address, decoded).await
            }
            Program::PumpSwap => {
                let decoded = pump::Pool::decode(&data).map_err(|e| venue_error(&label, e))?;
                let mut accounts = Vec::with_capacity(PUMP_STATE_KEYS);
                for key in pump_state_keys(&decoded) {
                    accounts.push(read_data(chain, &label, &key).await?);
                }
                let keys = pump_state_keys(&decoded);
                let lookup = |key: &Pubkey| {
                    let at = keys.iter().position(|k| k == key);
                    match at.map(|at| accounts[at].as_deref()) {
                        Some(Some(data)) => Lookup::Data(data),
                        Some(None) => Lookup::Absent,
                        None => Lookup::Unread,
                    }
                };
                match assemble_pumpswap(&label, pool, decoded, &lookup)? {
                    Assembly::Ready(state) => Ok(*state),
                    Assembly::Needs(needed) => Err(venue_error(
                        &label,
                        format!("unread {:?}", Needed::keys(&needed)),
                    )),
                }
            }
            Program::MeteoraDlmm => {
                let decoded = dlmm::LbPair::decode(&data).map_err(|e| venue_error(&label, e))?;
                let keys = dlmm_state_keys(&pool.address, &decoded);
                let mut accounts = Vec::with_capacity(keys.len());
                for key in &keys {
                    accounts.push(read_data(chain, &label, key).await?);
                }
                let lookup = |key: &Pubkey| {
                    let at = keys.iter().position(|k| k == key);
                    match at.map(|at| accounts[at].as_deref()) {
                        Some(Some(data)) => Lookup::Data(data),
                        Some(None) => Lookup::Absent,
                        None => Lookup::Unread,
                    }
                };
                match assemble_dlmm(&label, pool, decoded, &lookup)? {
                    Assembly::Ready(state) => Ok(*state),
                    Assembly::Needs(needed) => Err(venue_error(
                        &label,
                        format!("unread {:?}", Needed::keys(&needed)),
                    )),
                }
            }
        }
    }

    /// `pool`'s state from accounts already read, or the accounts it still
    /// needs: for a host that keeps the accounts itself, as the live
    /// runtime does in the cache the chain's writes fill. `account` says
    /// what is known of each. A pool's tick arrays depend on its price, and
    /// a Raydium pool's on its bitmap extension, so a state is assembled in
    /// up to [`ASSEMBLY_ROUNDS_MAX`] rounds.
    ///
    /// [`State::read`] reads the same accounts from a node and doesn't go
    /// through here: sessions replay to the atom, and the released tasks'
    /// anchor digests moved when its reads were regrouped (2026-11-23), so
    /// its reads stay exactly as they were.
    pub fn assemble<'a>(
        pool: &Pool,
        timestamp_s: u64,
        account: &dyn Fn(&Pubkey) -> Lookup<'a>,
    ) -> Result<Assembly> {
        let label = pool.instrument.to_string();
        let data = match account(&pool.address) {
            Lookup::Data(data) => data,
            Lookup::Absent => return Err(venue_error(&label, "the pool is gone")),
            Lookup::Unread => {
                return Ok(Assembly::Needs(vec![Needed {
                    key: pool.address,
                    role: AccountRole::Pool,
                }]));
            }
        };
        match pool.program {
            Program::MeteoraDammV2 => Err(venue_error(
                &label,
                "Meteora requires an owner-validated coherent snapshot",
            )),
            Program::Whirlpool => {
                let decoded =
                    whirlpool::Whirlpool::decode(data).map_err(|e| venue_error(&label, e))?;
                assemble_whirlpool(&label, &pool.address, decoded, timestamp_s, account)
            }
            Program::RaydiumClmm => {
                let decoded = clmm::Pool::decode(data).map_err(|e| venue_error(&label, e))?;
                assemble_clmm(&label, &pool.address, decoded, timestamp_s, account)
            }
            Program::PumpSwap => {
                let decoded = pump::Pool::decode(data).map_err(|e| venue_error(&label, e))?;
                assemble_pumpswap(&label, pool, decoded, account)
            }
            Program::MeteoraDlmm => {
                let decoded = dlmm::LbPair::decode(data).map_err(|e| venue_error(&label, e))?;
                assemble_dlmm(&label, pool, decoded, account)
            }
        }
    }

    /// The swap of `amount` atoms (in for [`Mode::ExactIn`], out for
    /// [`Mode::ExactOut`]) that `swap_v2` would execute on this state, with
    /// no price limit: an exact-out swap must fill entirely.
    pub fn quote(
        &self,
        address: &Pubkey,
        direction: Direction,
        mode: Mode,
        amount: u64,
    ) -> SeatResult<Quoted> {
        let quoted = self.quote_limited(address, direction, mode, amount, 0)?;
        // A swap with no price limit stops short only at the curve's end.
        if quoted.fixed() != amount {
            return Err(format!(
                "the pool fills {} of its {amount} atoms",
                quoted.fixed()
            ));
        }
        Ok(quoted)
    }

    /// This state once a position's liquidity over ticks `[lower, upper)`
    /// changed by `delta`, as a Whirlpool's `modify_liquidity` does it: the
    /// lower tick's net liquidity rises by `delta`, the upper's falls by
    /// it, and the pool's active liquidity moves by it when its price lies
    /// in the range. A tick in no array this state holds is past what a
    /// quote on it can reach, and is left. A tick that had no liquidity is
    /// initialized; one whose net reaches zero stays initialized, which
    /// changes no amount a swap crosses it with. Only a Whirlpool's state
    /// is changed; any other venue's is refused, untouched.
    pub fn modify_liquidity(&mut self, lower: i32, upper: i32, delta: i128) -> SeatResult<()> {
        let Self::Whirlpool {
            pool, tick_arrays, ..
        } = self
        else {
            return Err("only a Whirlpool's liquidity is modelled".into());
        };
        if lower >= upper {
            return Err(format!("a range from {lower} to {upper}"));
        }
        let spacing = i32::from(pool.tick_spacing);
        if lower % spacing != 0 || upper % spacing != 0 {
            return Err("a range off the pool's tick spacing".into());
        }
        let liquidity = if (lower..upper).contains(&pool.tick_current_index) {
            let changed = i128::try_from(pool.liquidity)
                .ok()
                .and_then(|active| active.checked_add(delta))
                .and_then(|active| u128::try_from(active).ok())
                .ok_or("the pool's active liquidity would leave its range")?;
            Some(changed)
        } else {
            None
        };
        let span = pool.ticks_in_array();
        // Every change worked out first: a refused one leaves the state whole.
        let mut changes = Vec::with_capacity(2);
        for (tick, net) in [(lower, delta), (upper, -delta)] {
            let start = tick.div_euclid(span) * span;
            let Some(at) = tick_arrays.iter().position(|a| a.start_tick_index == start) else {
                continue;
            };
            let offset = usize::try_from((tick - start) / spacing).expect("inside its array");
            let changed = tick_arrays[at].liquidity_net[offset]
                .unwrap_or(0)
                .checked_add(net)
                .ok_or("a tick's net liquidity overflows")?;
            changes.push((at, offset, changed));
        }
        for (at, offset, changed) in changes {
            tick_arrays[at].liquidity_net[offset] = Some(changed);
        }
        if let Some(liquidity) = liquidity {
            pool.liquidity = liquidity;
        }
        Ok(())
    }

    /// This state once `quoted`, a quote on it, has executed: the pool's
    /// price, tick and active liquidity move to where the quote ends. The
    /// ticks it crossed keep their liquidity nets, so the next swap in the
    /// same block quotes as the program would run it; fee growth and a
    /// Whirlpool's adaptive-fee oracle are not advanced. For a prediction
    /// only (`live::predict`): a state advanced here was never observed.
    pub fn advance(&mut self, quoted: &Quoted) -> SeatResult<()> {
        let end = quoted.end.clone();
        let before = self.sqrt_price_x64();
        match (&mut *self, end) {
            (Self::Whirlpool { pool, .. }, End::Clmm(end)) => {
                assert!(end.sqrt_price_x64 > 0, "a quote ends at a price");
                pool.sqrt_price_x64 = end.sqrt_price_x64;
                pool.tick_current_index = end.tick;
                pool.liquidity = end.liquidity;
            }
            (Self::RaydiumClmm { pool, .. }, End::Clmm(end)) => {
                assert!(end.sqrt_price_x64 > 0, "a quote ends at a price");
                pool.sqrt_price_x64 = end.sqrt_price_x64;
                pool.tick_current = end.tick;
                pool.liquidity = end.liquidity;
            }
            (Self::PumpSwap { reserves, .. }, End::Reserves(quote)) => {
                *reserves = pump::advance(reserves, &quote).map_err(|e| e.to_string())?;
            }
            (Self::MeteoraDlmm { pair, bins, .. }, End::Dlmm(quote)) => {
                dlmm::advance(pair, bins, &quote).map_err(|e| e.to_string())?;
            }
            (Self::MeteoraDammV2 { snapshot }, End::Damm(direction, quote)) => {
                snapshot
                    .advance(direction, &quote)
                    .map_err(|e| e.to_string())?;
            }
            _ => unreachable!("a quote ends the way its own pool's program does"),
        }
        let after = self.sqrt_price_x64();
        // Paying base pushes the price down, paying quote pushes it up.
        match quoted.direction {
            Direction::BaseIn => assert!(after <= before, "a sell lowers the price"),
            Direction::QuoteIn => assert!(after >= before, "a buy raises the price"),
        }
        Ok(())
    }

    /// The pool's square-root price now, Q64.64 per atom.
    pub fn sqrt_price_x64(&self) -> u128 {
        match self {
            Self::MeteoraDammV2 { snapshot } => snapshot.pool().sqrt_price(),
            Self::Whirlpool { pool, .. } => pool.sqrt_price_x64,
            Self::RaydiumClmm { pool, .. } => pool.sqrt_price_x64,
            Self::PumpSwap { pool, reserves, .. } => pump_sqrt_price_x64(pool, reserves),
            // sqrt(p * 2^64) is sqrt(p) * 2^32; a Q64.64 square root wants 2^64.
            Self::MeteoraDlmm { pair, bins, .. } => dlmm_active_price(pair, bins).isqrt() << 32,
        }
    }

    /// The pool's price now, quote units per base unit, before fees: its
    /// square-root price squared, in whole units.
    pub fn mid(&self, pool: &Pool) -> f64 {
        let decimals = i32::from(pool.base.asset.decimals) - i32::from(pool.quote.asset.decimals);
        (self.sqrt_price_x64() as f64 / 2f64.powi(64)).powi(2) * 10f64.powi(decimals)
    }

    /// The pool's swap fee, as a fraction of what goes in: both programs
    /// count it in millionths. A Whirlpool's adaptive fee, where its
    /// oracle sets one, comes on top and isn't counted.
    pub fn fee_fraction(&self) -> f64 {
        if let Self::PumpSwap {
            pool,
            global,
            fees,
            reserves,
        } = self
        {
            let quote = pump::effective_quote_reserve(pool, reserves.quote_vault).unwrap_or(0);
            return pump::fee_bps(
                pool,
                global,
                fees,
                reserves.base,
                quote,
                reserves.base_mint_supply,
            )
            .map_or(f64::NAN, |f| {
                (f.lp_fee_bps + f.protocol_fee_bps + f.creator_fee_bps) as f64 / 1e4
            });
        }
        if let Self::MeteoraDlmm {
            pair, timestamp_s, ..
        } = self
        {
            let v = dlmm::update_references(pair, *timestamp_s);
            return dlmm::total_fee_rate(pair, v.volatility_accumulator) as f64
                / dlmm::FEE_PRECISION as f64;
        }
        if let Self::MeteoraDammV2 { snapshot } = self {
            return snapshot
                .pool()
                .fee_numerator(snapshot.observation())
                .map_or(f64::NAN, |v| v as f64 / 1e9);
        }
        let millionths = match self {
            Self::MeteoraDammV2 { .. } | Self::PumpSwap { .. } | Self::MeteoraDlmm { .. } => {
                unreachable!("handled above")
            }
            Self::Whirlpool { pool, .. } => u32::from(pool.fee_rate),
            Self::RaydiumClmm { config, .. } => config.trade_fee_rate,
        };
        f64::from(millionths) / 1e6
    }

    /// The pool's active liquidity now.
    pub fn liquidity(&self) -> u128 {
        match self {
            Self::MeteoraDammV2 { snapshot } => snapshot.pool().liquidity(),
            Self::Whirlpool { pool, .. } => pool.liquidity,
            Self::RaydiumClmm { pool, .. } => pool.liquidity,
            Self::PumpSwap { pool, reserves, .. } => {
                let quote = pump::effective_quote_reserve(pool, reserves.quote_vault).unwrap_or(0);
                (u128::from(reserves.base) * u128::from(quote)).isqrt()
            }
            // The active bin's liquidity in Y atoms: an indicator, as for the
            // others, of how much the price can absorb.
            Self::MeteoraDlmm { pair, bins, .. } => {
                let price = dlmm_active_price(pair, bins);
                let index = dlmm::bin_array_index(pair.active_id);
                let bin = bins.arrays.iter().find(|a| a.index == index).and_then(|a| {
                    let offset = i64::from(pair.active_id) - index * dlmm::BINS_PER_ARRAY as i64;
                    a.bins.get(usize::try_from(offset).ok()?)
                });
                bin.map_or(0, |bin| {
                    let x_in_y = (u128::from(bin.amount_x) * (price >> 32)) >> 32;
                    x_in_y.saturating_add(u128::from(bin.amount_y))
                })
            }
        }
    }

    /// The exact-in swap of at most `max_in` atoms that moves the pool's
    /// price to `price` (quote units per base unit, before fees), and the
    /// square-root price that stops it, or `None` if the pool is there
    /// already. What an arbitrageur sends to bring a pool back to a
    /// reference: the program stops the swap at the limit, so the amount is
    /// a cap, not a guess.
    pub fn quote_to_price(
        &self,
        pool: &Pool,
        price: f64,
        max_in: u64,
    ) -> SeatResult<Option<(Quoted, u128)>> {
        let decimals = i32::from(pool.quote.asset.decimals) - i32::from(pool.base.asset.decimals);
        let per_atom = price * 10f64.powi(decimals);
        let target = (per_atom.sqrt() * 2f64.powi(64)) as u128;
        if !(per_atom.is_finite() && per_atom > 0.0) || target == 0 {
            return Err(format!("{price} isn't a price a pool can reach"));
        }
        let current = self.sqrt_price_x64();
        let direction = match target.cmp(&current) {
            std::cmp::Ordering::Equal => return Ok(None),
            std::cmp::Ordering::Less => Direction::BaseIn,
            std::cmp::Ordering::Greater => Direction::QuoteIn,
        };
        let quoted = self.quote_limited(&pool.address, direction, Mode::ExactIn, max_in, target)?;
        assert!(
            quoted.amount_in <= max_in,
            "a limited swap takes at most its cap"
        );
        Ok((quoted.amount_in > 0 && quoted.amount_out > 0).then_some((quoted, target)))
    }

    /// [`State::quote`] with a price limit, `0` for none; the swap may then
    /// stop short of `amount`. Only a concentrated pool takes a limit.
    pub fn quote_limited(
        &self,
        address: &Pubkey,
        direction: Direction,
        mode: Mode,
        amount: u64,
        sqrt_price_limit_x64: u128,
    ) -> SeatResult<Quoted> {
        if amount == 0 {
            return Err("a swap of nothing".into());
        }
        let (amount_in, amount_out, tick_arrays, end) = match self {
            Self::MeteoraDammV2 { snapshot } => {
                if sqrt_price_limit_x64 != 0 {
                    return Err("Meteora does not support partial price-limited swaps".into());
                }
                let observed = snapshot.observation();
                let side = meteora_direction(direction);
                // What the trader sends and receives, Token-2022 transfer
                // fees included; the end is the pool's own side.
                let (amount_in, amount_out, quote) = match mode {
                    Mode::ExactIn => {
                        let swap = snapshot
                            .swap_exact_in(side, amount, observed)
                            .map_err(|e| e.to_string())?;
                        (swap.amount_in, swap.amount_out, swap.quote)
                    }
                    Mode::ExactOut => {
                        let quote = snapshot
                            .quote_exact_out(side, amount, observed)
                            .map_err(|e| e.to_string())?;
                        (quote.amount_in, quote.amount_out, quote)
                    }
                };
                (amount_in, amount_out, Vec::new(), End::Damm(side, quote))
            }

            Self::Whirlpool {
                pool,
                tick_arrays,
                oracle,
                timestamp_s,
            } => {
                let request = whirlpool::SwapRequest {
                    direction: whirlpool_direction(direction),
                    mode: whirlpool_mode(mode),
                    amount,
                    sqrt_price_limit_x64,
                    timestamp_s: *timestamp_s,
                };
                let quote = whirlpool::quote(address, pool, tick_arrays, oracle.as_ref(), &request)
                    .map_err(|e| e.to_string())?;
                let end = SwapEnd {
                    sqrt_price_x64: quote.sqrt_price_x64_end,
                    tick: quote.tick_end,
                    liquidity: quote.liquidity_end,
                };
                (
                    quote.amount_in,
                    quote.amount_out,
                    quote.tick_arrays.to_vec(),
                    End::Clmm(end),
                )
            }
            Self::RaydiumClmm {
                pool,
                config,
                extension,
                tick_arrays,
                timestamp_s,
            } => {
                let request = clmm::SwapRequest {
                    direction: clmm_direction(direction),
                    mode: clmm_mode(mode),
                    amount,
                    sqrt_price_limit_x64,
                    block_timestamp_s: *timestamp_s,
                };
                let quote = clmm::quote(
                    address,
                    pool,
                    config,
                    tick_arrays,
                    extension.as_deref(),
                    &request,
                )
                .map_err(|e| e.to_string())?;
                let end = SwapEnd {
                    sqrt_price_x64: quote.sqrt_price_x64_end,
                    tick: quote.tick_end,
                    liquidity: quote.liquidity_end,
                };
                (
                    quote.amount_in,
                    quote.amount_out,
                    quote.tick_arrays,
                    End::Clmm(end),
                )
            }
            Self::PumpSwap {
                pool,
                global,
                fees,
                reserves,
            } => {
                if sqrt_price_limit_x64 != 0 {
                    return Err("PumpSwap swaps take no price limit".into());
                }
                let quote = match (mode, direction) {
                    (Mode::ExactIn, _) => pump::quote_exact_in(
                        pool,
                        global,
                        fees,
                        reserves,
                        pump_direction(direction),
                        amount,
                    ),
                    (Mode::ExactOut, Direction::QuoteIn) => {
                        pump::quote_buy_exact_out(pool, global, fees, reserves, amount)
                    }
                    (Mode::ExactOut, Direction::BaseIn) => {
                        return Err("PumpSwap sells only exact amounts in".into());
                    }
                }
                .map_err(|e| e.to_string())?;
                (
                    quote.amount_in,
                    quote.amount_out,
                    Vec::new(),
                    End::Reserves(quote),
                )
            }
            Self::MeteoraDlmm {
                pair,
                bins,
                transfers_x_to_y,
                slot,
                timestamp_s,
                ..
            } => {
                if sqrt_price_limit_x64 != 0 {
                    return Err("DLMM swaps here take no price limit".into());
                }
                if mode == Mode::ExactOut {
                    return Err("DLMM quotes only exact amounts in".into());
                }
                let (direction, transfers) = match direction {
                    Direction::BaseIn => (dlmm::Direction::XToY, *transfers_x_to_y),
                    Direction::QuoteIn => (dlmm::Direction::YToX, transfers_x_to_y.reversed()),
                };
                let quote = dlmm::quote_exact_in(
                    pair,
                    bins,
                    direction,
                    amount,
                    &transfers,
                    *slot,
                    *timestamp_s,
                )
                .map_err(|e| e.to_string())?;
                (
                    quote.amount_in,
                    quote.amount_out,
                    Vec::new(),
                    End::Dlmm(Box::new(quote)),
                )
            }
        };
        Ok(Quoted {
            direction,
            mode,
            amount_in,
            amount_out,
            tick_arrays,
            end,
        })
    }

    /// The best bid and ask: what a small swap's base costs, and what it
    /// sells for, fees included. A side the pool can't fill has none.
    pub fn top(&self, pool: &Pool) -> (Option<f64>, Option<f64>) {
        let scale = 10u64.pow(pool.base.asset.decimals.into());
        let small = (scale / TOP_SWAP_BASE_DIVISOR).max(1);
        let price = |direction, mode| {
            self.quote(&pool.address, direction, mode, small)
                .ok()
                .and_then(|q| q.price(pool))
        };
        let bid = if matches!(self, Self::MeteoraDammV2 { .. } | Self::MeteoraDlmm { .. }) {
            let quote_scale = 10u64.pow(pool.quote.asset.decimals.into());
            let quote_small = (quote_scale / TOP_SWAP_BASE_DIVISOR).max(1);
            // No quote is an unavailable side, never a zero executable price.
            self.quote(
                &pool.address,
                Direction::QuoteIn,
                Mode::ExactIn,
                quote_small,
            )
            .ok()
            .and_then(|quote| quote.price(pool))
        } else {
            price(Direction::QuoteIn, Mode::ExactOut)
        };
        let ask = price(Direction::BaseIn, Mode::ExactIn);
        if let (Some(bid), Some(ask)) = (bid, ask) {
            // Each side pays the fee, so buying costs more than selling gets.
            debug_assert!(bid >= ask, "bid {bid} under ask {ask}");
        }
        (bid, ask)
    }
}

/// The tick arrays a Raydium CLMM swap carries: those its quote walked,
/// then the next loaded one past them in the swap's direction, so a pool
/// that moved a little further since the quote doesn't run the swap out of
/// arrays (`NotEnoughTickArrayAccount`). A swap paying the base (token 0)
/// lowers the price, into arrays starting lower.
fn with_next_tick_array(
    pool: &Pubkey,
    walked: &[Pubkey],
    loaded: &[clmm::TickArray],
    direction: Direction,
) -> Vec<Pubkey> {
    let starts: Vec<i32> = loaded
        .iter()
        .filter(|array| {
            walked.contains(&clmm::ix::tick_array_address(pool, array.start_tick_index))
        })
        .map(|array| array.start_tick_index)
        .collect();
    let mut out = walked.to_vec();
    let next = match direction {
        Direction::BaseIn => starts.iter().min().and_then(|edge| {
            loaded
                .iter()
                .map(|a| a.start_tick_index)
                .filter(|start| start < edge)
                .max()
        }),
        Direction::QuoteIn => starts.iter().max().and_then(|edge| {
            loaded
                .iter()
                .map(|a| a.start_tick_index)
                .filter(|start| start > edge)
                .min()
        }),
    };
    if let Some(start) = next {
        out.push(clmm::ix::tick_array_address(pool, start));
    }
    assert!(out.len() <= walked.len() + 1, "at most one array more");
    out
}

fn whirlpool_direction(direction: Direction) -> whirlpool::SwapDirection {
    match direction {
        Direction::BaseIn => whirlpool::SwapDirection::AToB,
        Direction::QuoteIn => whirlpool::SwapDirection::BToA,
    }
}

fn whirlpool_mode(mode: Mode) -> whirlpool::SwapMode {
    match mode {
        Mode::ExactIn => whirlpool::SwapMode::ExactIn,
        Mode::ExactOut => whirlpool::SwapMode::ExactOut,
    }
}

fn clmm_direction(direction: Direction) -> clmm::SwapDirection {
    match direction {
        Direction::BaseIn => clmm::SwapDirection::ZeroForOne,
        Direction::QuoteIn => clmm::SwapDirection::OneForZero,
    }
}

fn clmm_mode(mode: Mode) -> clmm::SwapMode {
    match mode {
        Mode::ExactIn => clmm::SwapMode::ExactIn,
        Mode::ExactOut => clmm::SwapMode::ExactOut,
    }
}

fn pump_direction(direction: Direction) -> pump::Direction {
    match direction {
        Direction::BaseIn => pump::Direction::BaseIn,
        Direction::QuoteIn => pump::Direction::QuoteIn,
    }
}

/// Accounts a PumpSwap state is read from besides its pool, in
/// [`pump_state_keys`]'s order.
const PUMP_STATE_KEYS: usize = 6;

/// What each of [`pump_state_keys`] is.
const PUMP_STATE_ROLES: [AccountRole; PUMP_STATE_KEYS] = [
    AccountRole::Config,
    AccountRole::Config,
    AccountRole::Mint,
    AccountRole::Vault,
    AccountRole::Vault,
    AccountRole::Mint,
];

/// What a PumpSwap quote reads besides the pool: the global config, the
/// fee schedule, the base mint (its supply sizes the market cap a fee tier
/// keys on), both vaults and the quote mint (a Token-2022 transfer fee or
/// hook on either mint is refused).
fn pump_state_keys(pool: &pump::Pool) -> [Pubkey; PUMP_STATE_KEYS] {
    [
        pump::ix::global_config_address(),
        pump::ix::fee_config_address(),
        pool.base_mint,
        pool.pool_base_token_account,
        pool.pool_quote_token_account,
        pool.quote_mint,
    ]
}

/// A token account's balance: SPL Token and Token-2022 both keep it at
/// bytes 64..72.
fn token_amount(label: &str, data: &[u8]) -> Result<u64> {
    data.get(64..72)
        .map(|b| u64::from_le_bytes(b.try_into().expect("8 bytes")))
        .ok_or_else(|| venue_error(label, "a vault too short for a token account"))
}

/// A mint's supply, at bytes 36..44 in both token programs.
fn mint_supply(label: &str, data: &[u8]) -> Result<u64> {
    data.get(36..44)
        .map(|b| u64::from_le_bytes(b.try_into().expect("8 bytes")))
        .ok_or_else(|| venue_error(label, "a mint too short"))
}

/// A PumpSwap pool's state from its config, schedule, mint and vaults.
fn assemble_pumpswap<'a>(
    label: &str,
    seat: &Pool,
    pool: pump::Pool,
    account: &dyn Fn(&Pubkey) -> Lookup<'a>,
) -> Result<Assembly> {
    let keys = pump_state_keys(&pool);
    let needs = unread(keys.into_iter().zip(PUMP_STATE_ROLES), account);
    if !needs.is_empty() {
        return Ok(Assembly::Needs(needs));
    }
    let data = |key: &Pubkey| match account(key) {
        Lookup::Data(data) => Ok(data),
        Lookup::Absent => Err(venue_error(label, format!("{key} is gone"))),
        Lookup::Unread => unreachable!("every key was read"),
    };
    for (mint, program) in [
        (&keys[2], &seat.base.token_program),
        (&keys[5], &seat.quote.token_program),
    ] {
        let decoded = mtx_kit::token::Mint::decode(program, data(mint)?)
            .map_err(|e| venue_error(label, e))?;
        pump::check_mint(&decoded).map_err(|_| {
            venue_error(
                label,
                format!("mint {mint} has a transfer fee or an extension a swap can't honour"),
            )
        })?;
    }
    let global = pump::GlobalConfig::decode(data(&keys[0])?).map_err(|e| venue_error(label, e))?;
    let fees = pump::FeeConfig::decode(data(&keys[1])?).map_err(|e| venue_error(label, e))?;
    let reserves = pump::Reserves {
        base_mint_supply: mint_supply(label, data(&keys[2])?)?,
        base: token_amount(label, data(&keys[3])?)?,
        quote_vault: token_amount(label, data(&keys[4])?)?,
    };
    Ok(Assembly::Ready(Box::new(State::PumpSwap {
        pool,
        global,
        fees,
        reserves,
    })))
}

/// A constant-product pool's square-root price, Q64.64 quote atoms per
/// base atom: `sqrt(quote * 2^64 / base) * 2^32`, exact to the 32 bits a
/// trigger or a mid reads.
fn pump_sqrt_price_x64(pool: &pump::Pool, reserves: &pump::Reserves) -> u128 {
    let quote = pump::effective_quote_reserve(pool, reserves.quote_vault).unwrap_or(0);
    if reserves.base == 0 {
        return 0;
    }
    ((u128::from(quote) << 64) / u128::from(reserves.base)).isqrt() << 32
}

/// Bin arrays a DLMM state reads each side of the active one: what one swap
/// may walk ([`dlmm::SWAP_BIN_ARRAYS_MAX`] in all).
const DLMM_BIN_ARRAYS_EACH_SIDE: i64 = 3;

/// What a DLMM quote reads besides the pair: the bin arrays around the
/// active bin, the bitmap extension (an account that may not exist), the
/// clock and both mints (whose transfer fees are quoted, and whose hooks
/// and other extensions a swap can't honour are refused). A live host
/// keeps each mint once in its account cache, whatever pools share it.
fn dlmm_state_keys(address: &Pubkey, pair: &dlmm::LbPair) -> Vec<Pubkey> {
    let mut keys: Vec<Pubkey> = dlmm::bin_arrays_around(pair, DLMM_BIN_ARRAYS_EACH_SIDE)
        .into_iter()
        .map(|index| dlmm::ix::bin_array_address(address, index))
        .collect();
    assert_eq!(keys.len(), dlmm::SWAP_BIN_ARRAYS_MAX);
    keys.push(dlmm::ix::bitmap_extension_address(address));
    keys.push(CLOCK_SYSVAR);
    keys.push(pair.token_x_mint);
    keys.push(pair.token_y_mint);
    keys
}

/// What the key at `at` of [`dlmm_state_keys`] is.
fn dlmm_state_role(at: usize) -> AccountRole {
    match at.checked_sub(dlmm::SWAP_BIN_ARRAYS_MAX) {
        None => AccountRole::BinArray,
        Some(0) => AccountRole::Extension,
        Some(1) => AccountRole::Clock,
        Some(_) => AccountRole::Mint,
    }
}

/// A DLMM pair's state from its bin arrays, extension and the clock.
fn assemble_dlmm<'a>(
    label: &str,
    pool: &Pool,
    pair: dlmm::LbPair,
    account: &dyn Fn(&Pubkey) -> Lookup<'a>,
) -> Result<Assembly> {
    let address = &pool.address;
    let keys = dlmm_state_keys(address, &pair);
    let needs = unread(
        keys.iter()
            .enumerate()
            .map(|(at, key)| (*key, dlmm_state_role(at))),
        account,
    );
    if !needs.is_empty() {
        return Ok(Assembly::Needs(needs));
    }
    let indexes = dlmm::bin_arrays_around(&pair, DLMM_BIN_ARRAYS_EACH_SIDE);
    let mut arrays = Vec::with_capacity(indexes.len());
    for (index, key) in indexes.iter().zip(&keys) {
        arrays.push(match account(key) {
            Lookup::Data(data) => {
                let array = dlmm::BinArray::decode(data).map_err(|e| venue_error(label, e))?;
                if array.index != *index || array.lb_pair != *address {
                    return Err(venue_error(
                        label,
                        format!("bin array {key} isn't the pair's {index}"),
                    ));
                }
                array
            }
            Lookup::Absent => dlmm::BinArray::empty(*address, *index),
            Lookup::Unread => unreachable!("every key was read"),
        });
    }
    let mint_x = read_swappable_mint(label, &pair.token_x_mint, &pool.base.token_program, account)?;
    let mint_y = read_swappable_mint(
        label,
        &pair.token_y_mint,
        &pool.quote.token_program,
        account,
    )?;
    let extension = dlmm::ix::bitmap_extension_address(address);
    let has_extension = matches!(account(&extension), Lookup::Data(_));
    let Lookup::Data(clock) = account(&CLOCK_SYSVAR) else {
        return Err(venue_error(label, "no clock"));
    };
    let field = |at: usize| -> Result<[u8; 8]> {
        clock
            .get(at..at + 8)
            .map(|b| b.try_into().expect("8 bytes"))
            .ok_or_else(|| venue_error(label, "a clock too short"))
    };
    let epoch = u64::from_le_bytes(field(CLOCK_EPOCH_OFFSET)?);
    Ok(Assembly::Ready(Box::new(State::MeteoraDlmm {
        pair,
        bins: dlmm::Bins { arrays },
        has_extension,
        transfers_x_to_y: Transfers::at(&mint_x, &mint_y, epoch),
        slot: u64::from_le_bytes(field(0)?),
        timestamp_s: i64::from_le_bytes(field(32)?),
    })))
}

/// Where the clock sysvar keeps its epoch (after the slot and the epoch's
/// start time).
const CLOCK_EPOCH_OFFSET: usize = 16;

/// `mint`'s state, refused where a swap can't honour one of its Token-2022
/// extensions ([`mtx_kit::token::SwapRefusal`]).
fn read_swappable_mint<'a>(
    label: &str,
    mint: &Pubkey,
    program: &Pubkey,
    account: &dyn Fn(&Pubkey) -> Lookup<'a>,
) -> Result<mtx_kit::token::Mint> {
    let Lookup::Data(data) = account(mint) else {
        return Err(venue_error(label, format!("mint {mint} is gone")));
    };
    let decoded = mtx_kit::token::Mint::decode(program, data).map_err(|e| venue_error(label, e))?;
    if let Some(refusal) = decoded.swap_refusal() {
        return Err(venue_error(
            label,
            format!("mint {mint} is refused: {refusal}"),
        ));
    }
    Ok(decoded)
}

/// The active bin's price, Q64.64 Y atoms per X atom: the bin's own, or
/// `(1 + bin_step / 10_000)^id` in floating point where the bin was never
/// initialized (its stored price is zero).
fn dlmm_active_price(pair: &dlmm::LbPair, bins: &dlmm::Bins) -> u128 {
    let index = dlmm::bin_array_index(pair.active_id);
    let stored = bins
        .arrays
        .iter()
        .find(|array| array.index == index)
        .and_then(|array| {
            let offset = i64::from(pair.active_id) - index * dlmm::BINS_PER_ARRAY as i64;
            array.bins.get(usize::try_from(offset).ok()?)
        })
        .map_or(0, |bin| bin.price);
    if stored != 0 {
        return stored;
    }
    let price = (1.0 + f64::from(pair.bin_step) / 10_000.0).powi(pair.active_id);
    (price * 2f64.powi(64)) as u128
}

async fn read_data(chain: &dyn ChainClient, label: &str, key: &Pubkey) -> Result<Option<Vec<u8>>> {
    Ok(chain
        .get_account(key)
        .await
        .map_err(|e| venue_error(label, e))?
        .map(|a| a.data))
}

/// A Whirlpool's tick arrays either way (an address with no account is an
/// uninitialized array), its oracle if it has one, and the clock.
async fn read_whirlpool(
    chain: &dyn ChainClient,
    label: &str,
    address: &Pubkey,
    pool: whirlpool::Whirlpool,
) -> Result<State> {
    let mut arrays: Vec<(i32, Pubkey)> = Vec::new();
    for direction in [
        whirlpool::SwapDirection::AToB,
        whirlpool::SwapDirection::BToA,
    ] {
        for found in whirlpool::tick_array_addresses(address, &pool, direction) {
            if !arrays.contains(&found) {
                arrays.push(found);
            }
        }
    }
    let mut keys: Vec<Pubkey> = arrays.iter().map(|&(_, key)| key).collect();
    keys.extend([whirlpool::ix::oracle_address(address), CLOCK_SYSVAR]);
    let mut accounts = chain
        .get_multiple_accounts(&keys)
        .await
        .map_err(|e| venue_error(label, e))?;
    assert_eq!(accounts.len(), keys.len(), "one answer per key");
    let clock = accounts.pop().flatten();
    let oracle = match accounts.pop().flatten() {
        Some(account) => {
            Some(whirlpool::Oracle::decode(&account.data).map_err(|e| venue_error(label, e))?)
        }
        None => None,
    };
    let mut tick_arrays = Vec::with_capacity(arrays.len());
    for (account, &(start, _)) in accounts.into_iter().zip(&arrays) {
        tick_arrays.push(match account {
            Some(account) => {
                whirlpool::TickArray::decode(&account.data).map_err(|e| venue_error(label, e))?
            }
            None => whirlpool::TickArray::uninitialized(*address, start),
        });
    }
    Ok(State::Whirlpool {
        pool,
        tick_arrays,
        oracle,
        timestamp_s: clock_timestamp_s(label, clock.map(|a| a.data))?,
    })
}

/// A Raydium pool's config, bitmap extension, the initialized tick arrays
/// a swap either way enters first, and the clock.
async fn read_clmm(
    chain: &dyn ChainClient,
    label: &str,
    address: &Pubkey,
    pool: clmm::Pool,
) -> Result<State> {
    let keys = [
        pool.amm_config,
        clmm::ix::bitmap_extension_address(address),
        CLOCK_SYSVAR,
    ];
    let [config, extension, clock]: [_; 3] = chain
        .get_multiple_accounts(&keys)
        .await
        .map_err(|e| venue_error(label, e))?
        .try_into()
        .map_err(|_| venue_error(label, "one answer per key"))?;
    let config = config.ok_or_else(|| venue_error(label, "the pool's config is gone"))?;
    let config = clmm::AmmConfig::decode(&config.data).map_err(|e| venue_error(label, e))?;
    let extension = match extension {
        Some(account) => Some(Box::new(
            clmm::BitmapExtension::decode(&account.data).map_err(|e| venue_error(label, e))?,
        )),
        None => None,
    };
    let mut starts: Vec<i32> = Vec::new();
    for direction in [Direction::BaseIn, Direction::QuoteIn] {
        let found = clmm::tick_arrays_in_direction(
            &pool,
            extension.as_deref(),
            clmm_direction(direction),
            CLMM_TICK_ARRAYS_READ_MAX,
        )
        .map_err(|e| venue_error(label, e))?;
        for start in found {
            if !starts.contains(&start) {
                starts.push(start);
            }
        }
    }
    let array_keys: Vec<Pubkey> = starts
        .iter()
        .map(|&start| clmm::ix::tick_array_address(address, start))
        .collect();
    let mut tick_arrays = Vec::with_capacity(array_keys.len());
    let accounts = chain
        .get_multiple_accounts(&array_keys)
        .await
        .map_err(|e| venue_error(label, e))?;
    // The bitmaps list initialized arrays only; one that is gone was
    // closed since, and a quote that needs it says so.
    for account in accounts.into_iter().flatten() {
        tick_arrays
            .push(clmm::TickArray::decode(&account.data).map_err(|e| venue_error(label, e))?);
    }
    Ok(State::RaydiumClmm {
        pool,
        config,
        extension,
        tick_arrays,
        timestamp_s: clock_timestamp_s(label, clock.map(|a| a.data))?,
    })
}

/// What is known of an account a state is assembled from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lookup<'a> {
    /// Nobody read it yet.
    Unread,
    /// It was read, and the chain holds no such account.
    Absent,
    Data(&'a [u8]),
}

/// A state, or what must be read before there is one.
#[derive(Debug, Clone)]
pub enum Assembly {
    /// Boxed: a state is kilobytes, a list of keys isn't.
    Ready(Box<State>),
    Needs(Vec<Needed>),
}

/// An account a state still needs, and what it is to the pool: a host
/// that keeps accounts itself says which kinds it lacked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Needed {
    pub key: Pubkey,
    pub role: AccountRole,
}

impl Needed {
    /// The keys of `needed`, in order.
    pub fn keys(needed: &[Needed]) -> Vec<Pubkey> {
        needed.iter().map(|needed| needed.key).collect()
    }
}

/// Accounts `pool`'s state may need next, beyond those it reads now: the
/// tick or bin arrays one past each edge of the ones assembled, which a
/// price moving out of its range would ask for. A host reads them ahead
/// (`CachedReads::warm`), so a trigger never waits on the node for one.
/// Nothing for a pool whose state has no arrays, or whose account isn't
/// known yet.
pub fn prefetch_keys<'a>(pool: &Pool, account: &dyn Fn(&Pubkey) -> Lookup<'a>) -> Vec<Pubkey> {
    let Lookup::Data(data) = account(&pool.address) else {
        return Vec::new();
    };
    match pool.program {
        Program::Whirlpool => {
            let Ok(decoded) = whirlpool::Whirlpool::decode(data) else {
                return Vec::new();
            };
            let span = decoded.ticks_in_array();
            let mut keys = Vec::with_capacity(2);
            for (direction, step) in [
                (whirlpool::SwapDirection::AToB, -span),
                (whirlpool::SwapDirection::BToA, span),
            ] {
                let starts = whirlpool::tick_array_addresses(&pool.address, &decoded, direction);
                // One past the price's range is an account that never
                // exists: read once, it is kept as absent, as an
                // uninitialized array is.
                if let Some(&(last, _)) = starts.last() {
                    keys.push(whirlpool::ix::tick_array_address(
                        &pool.address,
                        last + step,
                    ));
                }
            }
            keys
        }
        Program::RaydiumClmm => {
            let Ok(decoded) = clmm::Pool::decode(data) else {
                return Vec::new();
            };
            let extension_key = clmm::ix::bitmap_extension_address(&pool.address);
            let extension = match account(&extension_key) {
                Lookup::Data(data) => clmm::BitmapExtension::decode(data).ok(),
                _ => None,
            };
            let mut keys = Vec::new();
            for direction in [Direction::BaseIn, Direction::QuoteIn] {
                let Ok(starts) = clmm::tick_arrays_in_direction(
                    &decoded,
                    extension.as_ref(),
                    clmm_direction(direction),
                    CLMM_TICK_ARRAYS_READ_MAX + 1,
                ) else {
                    continue;
                };
                keys.extend(
                    starts
                        .iter()
                        .skip(CLMM_TICK_ARRAYS_READ_MAX)
                        .map(|&start| clmm::ix::tick_array_address(&pool.address, start)),
                );
            }
            keys
        }
        Program::MeteoraDlmm => {
            let Ok(decoded) = dlmm::LbPair::decode(data) else {
                return Vec::new();
            };
            let around = dlmm::bin_arrays_around(&decoded, DLMM_BIN_ARRAYS_EACH_SIDE + 1);
            let (first, last) = (around[0], around[around.len() - 1]);
            [first, last]
                .into_iter()
                .map(|index| dlmm::ix::bin_array_address(&pool.address, index))
                .collect()
        }
        // Their states read no arrays.
        Program::PumpSwap | Program::MeteoraDammV2 => Vec::new(),
    }
}

/// What is known of an account a Meteora DAMM v2 state is assembled from:
/// besides its data, its owner and the slot of its write, which the
/// snapshot validates (`damm::Snapshot::validate`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnedLookup<'a> {
    Unread,
    Absent,
    Data {
        owner: Pubkey,
        written_slot: u64,
        data: &'a [u8],
    },
}

/// A Meteora DAMM v2 pool's state from accounts already read, or what it
/// still needs: its pool, mints, vaults and the bank's clock, each owned as
/// the program expects and none written past the clock's slot, so the
/// state is one bank's. A host that keeps accounts itself (the pool desk's
/// watched pools, the reactive desk's cache) assembles it here.
pub fn assemble_meteora<'a>(
    pool: &Pool,
    account: &dyn Fn(&Pubkey) -> OwnedLookup<'a>,
) -> std::result::Result<Assembly, String> {
    use damm::AccountView;
    let keys = [
        (pool.address, AccountRole::Pool),
        (pool.base.mint, AccountRole::Mint),
        (pool.quote.mint, AccountRole::Mint),
        (pool.base.vault, AccountRole::Vault),
        (pool.quote.vault, AccountRole::Vault),
        (damm::read::CLOCK, AccountRole::Clock),
    ];
    let missing: Vec<Needed> = keys
        .iter()
        .filter(|(key, _)| account(key) == OwnedLookup::Unread)
        .map(|&(key, role)| Needed { key, role })
        .collect();
    if !missing.is_empty() {
        return Ok(Assembly::Needs(missing));
    }
    let OwnedLookup::Data {
        owner: clock_owner,
        data: clock_data,
        ..
    } = account(&damm::read::CLOCK)
    else {
        return Err("missing bank clock".into());
    };
    if clock_owner != solana_pubkey::pubkey!("Sysvar1111111111111111111111111111111111111") {
        return Err("invalid bank clock owner".into());
    }
    let observed = damm::read::clock(clock_data).map_err(|e| e.to_string())?;
    let view = |index: usize| -> std::result::Result<AccountView<'a>, String> {
        let key = keys[index].0;
        let OwnedLookup::Data {
            owner,
            written_slot,
            data,
        } = account(&key)
        else {
            return Err("missing Meteora account".into());
        };
        if written_slot > observed.slot {
            return Err("Meteora account is ahead of the applied bank clock".into());
        }
        Ok(AccountView {
            address: key,
            owner,
            data,
            slot: observed.slot,
        })
    };
    let validated = damm::Snapshot::validate(
        view(0)?,
        [view(1)?, view(2)?],
        [view(3)?, view(4)?],
        observed,
    )
    .map_err(|e| e.to_string())?;
    Ok(Assembly::Ready(Box::new(State::MeteoraDammV2 {
        snapshot: validated,
    })))
}

/// Rounds of reads a state takes at most after its pool's account: a
/// Whirlpool's tick arrays and oracle (one), a Raydium pool's config and
/// extension, then its tick arrays (two).
pub const ASSEMBLY_ROUNDS_MAX: usize = 2;

/// The keys among `keys`, each with its role, nobody read yet.
fn unread<'a>(
    keys: impl IntoIterator<Item = (Pubkey, AccountRole)>,
    account: &dyn Fn(&Pubkey) -> Lookup<'a>,
) -> Vec<Needed> {
    keys.into_iter()
        .filter(|(key, _)| account(key) == Lookup::Unread)
        .map(|(key, role)| Needed { key, role })
        .collect()
}

/// A Whirlpool's tick arrays either way (an address with no account is an
/// uninitialized array) and its oracle if it has one.
fn assemble_whirlpool<'a>(
    label: &str,
    address: &Pubkey,
    pool: whirlpool::Whirlpool,
    timestamp_s: u64,
    account: &dyn Fn(&Pubkey) -> Lookup<'a>,
) -> Result<Assembly> {
    let mut arrays: Vec<(i32, Pubkey)> = Vec::new();
    for direction in [
        whirlpool::SwapDirection::AToB,
        whirlpool::SwapDirection::BToA,
    ] {
        for found in whirlpool::tick_array_addresses(address, &pool, direction) {
            if !arrays.contains(&found) {
                arrays.push(found);
            }
        }
    }
    let oracle_key = whirlpool::ix::oracle_address(address);
    let keys = arrays
        .iter()
        .map(|&(_, key)| (key, AccountRole::TickArray))
        .chain([(oracle_key, AccountRole::Oracle)]);
    let needs = unread(keys, account);
    if !needs.is_empty() {
        return Ok(Assembly::Needs(needs));
    }
    let oracle = match account(&oracle_key) {
        Lookup::Data(data) => {
            Some(whirlpool::Oracle::decode(data).map_err(|e| venue_error(label, e))?)
        }
        Lookup::Absent => None,
        Lookup::Unread => unreachable!("every key was read"),
    };
    let mut tick_arrays = Vec::with_capacity(arrays.len());
    for &(start, key) in &arrays {
        tick_arrays.push(match account(&key) {
            Lookup::Data(data) => {
                whirlpool::TickArray::decode(data).map_err(|e| venue_error(label, e))?
            }
            Lookup::Absent => whirlpool::TickArray::uninitialized(*address, start),
            Lookup::Unread => unreachable!("every key was read"),
        });
    }
    Ok(Assembly::Ready(Box::new(State::Whirlpool {
        pool,
        tick_arrays,
        oracle,
        timestamp_s,
    })))
}

/// A Raydium pool's config, bitmap extension and the initialized tick
/// arrays a swap either way enters first.
fn assemble_clmm<'a>(
    label: &str,
    address: &Pubkey,
    pool: clmm::Pool,
    timestamp_s: u64,
    account: &dyn Fn(&Pubkey) -> Lookup<'a>,
) -> Result<Assembly> {
    let extension_key = clmm::ix::bitmap_extension_address(address);
    let needs = unread(
        [
            (pool.amm_config, AccountRole::Config),
            (extension_key, AccountRole::Extension),
        ],
        account,
    );
    if !needs.is_empty() {
        return Ok(Assembly::Needs(needs));
    }
    let config = match account(&pool.amm_config) {
        Lookup::Data(data) => clmm::AmmConfig::decode(data).map_err(|e| venue_error(label, e))?,
        Lookup::Absent => return Err(venue_error(label, "the pool's config is gone")),
        Lookup::Unread => unreachable!("every key was read"),
    };
    let extension = match account(&extension_key) {
        Lookup::Data(data) => Some(Box::new(
            clmm::BitmapExtension::decode(data).map_err(|e| venue_error(label, e))?,
        )),
        Lookup::Absent => None,
        Lookup::Unread => unreachable!("every key was read"),
    };
    let mut starts: Vec<i32> = Vec::new();
    for direction in [Direction::BaseIn, Direction::QuoteIn] {
        let found = clmm::tick_arrays_in_direction(
            &pool,
            extension.as_deref(),
            clmm_direction(direction),
            CLMM_TICK_ARRAYS_READ_MAX,
        )
        .map_err(|e| venue_error(label, e))?;
        for start in found {
            if !starts.contains(&start) {
                starts.push(start);
            }
        }
    }
    let array_keys: Vec<Pubkey> = starts
        .iter()
        .map(|&start| clmm::ix::tick_array_address(address, start))
        .collect();
    let needs = unread(
        array_keys.iter().map(|key| (*key, AccountRole::TickArray)),
        account,
    );
    if !needs.is_empty() {
        return Ok(Assembly::Needs(needs));
    }
    // The bitmaps list initialized arrays only; one that is gone was
    // closed since, and a quote that needs it says so.
    let mut tick_arrays = Vec::with_capacity(array_keys.len());
    for key in &array_keys {
        if let Lookup::Data(data) = account(key) {
            tick_arrays.push(clmm::TickArray::decode(data).map_err(|e| venue_error(label, e))?);
        }
    }
    Ok(Assembly::Ready(Box::new(State::RaydiumClmm {
        pool,
        config,
        extension,
        tick_arrays,
        timestamp_s,
    })))
}

/// The clock sysvar's Unix time: after the slot, the epoch start, the epoch
/// and the leader schedule's epoch.
fn clock_timestamp_s(label: &str, clock: Option<Vec<u8>>) -> Result<u64> {
    let timestamp = clock
        .as_deref()
        .and_then(|data| data.get(32..40))
        .and_then(|bytes| bytes.try_into().ok())
        .map(i64::from_le_bytes)
        .ok_or_else(|| venue_error(label, "the clock sysvar"))?;
    u64::try_from(timestamp).map_err(|_| venue_error(label, format!("the clock reads {timestamp}")))
}

/// One pool, as a session trades it.
pub struct PoolMarket {
    pool: Pool,
    chain: Arc<dyn ChainClient>,
}

impl PoolMarket {
    pub fn pool(&self) -> &Pool {
        &self.pool
    }

    /// The pool's state now, to quote on.
    pub async fn state(&self) -> Result<State> {
        State::read(self.chain.as_ref(), &self.pool).await
    }
}

#[async_trait]
impl Market for PoolMarket {
    fn market_ref(&self) -> &MarketRef {
        &self.pool.instrument
    }

    fn address(&self) -> Pubkey {
        self.pool.address
    }

    async fn top(&self) -> Result<(Option<f64>, Option<f64>)> {
        Ok(self.state().await?.top(&self.pool))
    }

    /// The base asset, then the quote, in the owner's wallet.
    async fn holdings(&self, owner: &Pubkey) -> Result<Vec<Holding>> {
        wallet_holdings(self.chain.as_ref(), &self.pool, owner).await
    }

    async fn fills(
        &self,
        after_slot: u64,
        owner: &Pubkey,
    ) -> Result<Vec<(MarketFill, Vec<Pubkey>)>> {
        let label = self.pool.instrument.to_string();
        let chain = self.chain.as_ref();
        let signatures = chain
            .signatures_for_address(&self.pool.address, after_slot)
            .await
            .map_err(|e| venue_error(&label, e))?;
        if signatures.len() > FILL_TRANSACTIONS_MAX {
            return Err(venue_error(
                &label,
                format!(
                    "{} transactions since slot {after_slot}, more than the {FILL_TRANSACTIONS_MAX} a read takes",
                    signatures.len()
                ),
            ));
        }
        let mut fills = Vec::new();
        // The listing is oldest first, in block order within a slot; a
        // slot's transactions are listed all or none, so a transaction's
        // place in its slot is the same on every read.
        let mut place: (u64, u64) = (0, 0);
        for (signature, slot) in signatures {
            assert!(slot >= place.0, "the listing is oldest first");
            place = if slot == place.0 {
                (slot, place.1 + 1)
            } else {
                (slot, 0)
            };
            let summary = chain
                .get_transaction(&signature)
                .await
                .map_err(|e| venue_error(&label, e))?
                .ok_or_else(|| {
                    venue_error(
                        &label,
                        format!("transaction {signature} is listed but not found"),
                    )
                })?;
            let sequence = (u128::from(slot) << 64) | u128::from(place.1);
            if let Some(fill) = fill_in(&self.pool, &summary, sequence) {
                fills.push((fill, vec![*owner]));
            }
        }
        fills.sort_by_key(|(fill, _)| (fill.slot, fill.sequence));
        Ok(fills)
    }

    async fn seat(&self, signer: Keypair, rpc_url: &str) -> Result<Box<dyn Seat>> {
        let on = SeatChain {
            chain: Arc::new(RpcChainClient::with_timeout(rpc_url, INTERNAL_RPC_TIMEOUT)),
            pooled: false,
            lookup_tables: Vec::new(),
        };
        self.seat_on(signer, on).await
    }

    async fn seat_on(&self, signer: Keypair, on: SeatChain) -> Result<Box<dyn Seat>> {
        Ok(Box::new(
            PoolSeat::new(self.pool.clone(), on.chain, signer)
                .pooled(on.pooled)
                .with_lookup_tables(on.lookup_tables),
        ))
    }
}

/// `owner`'s wallet holdings of both of the pool's tokens, base first, as
/// the spot profile counts a wallet: every token account of the mint it
/// owns (for SOL, wrapped SOL only).
async fn wallet_holdings(
    chain: &dyn ChainClient,
    pool: &Pool,
    owner: &Pubkey,
) -> Result<Vec<Holding>> {
    let mut held = Vec::with_capacity(2);
    for token in [&pool.base, &pool.quote] {
        let atoms = token::owned_amount(chain, owner, &token.mint)
            .await
            .map_err(|e| venue_error(pool.instrument.to_string(), e))?;
        held.push(Holding::Spot(Holdings {
            wallet: token.units(atoms.into()),
            ..Holdings::empty(token.asset.clone())
        }));
    }
    Ok(held)
}

/// The swap a landed transaction made through `pool`, from its vaults: the
/// base vault's change is the size, the quote vault's the price's. Vaults
/// that moved the same way (liquidity added or taken out) or not at all
/// are no swap. `sequence` orders it on the pool: its slot, then its place
/// in the slot.
fn fill_in(pool: &Pool, summary: &TransactionSummary, sequence: u128) -> Option<MarketFill> {
    if summary.error.is_some() {
        return None;
    }
    let change = |vault: &Pubkey| -> i128 {
        summary
            .token_balance_changes
            .iter()
            .filter(|c| c.account == *vault)
            .map(|c| i128::from(c.post_amount) - i128::from(c.pre_amount))
            .sum()
    };
    let (base, quote) = (change(&pool.base.vault), change(&pool.quote.vault));
    let taker_side = match (base.signum(), quote.signum()) {
        (1, -1) => CoreSide::Sell,
        (-1, 1) => CoreSide::Buy,
        _ => return None,
    };
    let quantity = pool.base.units(base.abs());
    let price = pool.quote.units(quote.abs()) / quantity;
    let taker = *summary.account_keys.first()?;
    assert_eq!(
        (sequence >> 64) as u64,
        summary.slot,
        "a sequence starts with its slot"
    );
    Some(MarketFill {
        slot: summary.slot,
        instrument: InstrumentId::new(pool.instrument.to_string()),
        sequence,
        taker,
        maker: pool.address,
        taker_side,
        price,
        // The vaults record one average; the worst tick isn't named.
        worst_price: price,
        quantity,
        unix_timestamp: summary.block_time.map_or(0, |t| t.timestamp()),
        // The fee is in the price, which the vaults record fees included.
        taker_fee: Decimal::ZERO,
        maker_fee: Decimal::ZERO,
        maker_order: None,
    })
}

/// A swap as `swap_v2` takes it: what is paid, which amount is fixed, and
/// the threshold on the other that the line's limit sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwapOrder {
    pub direction: Direction,
    pub mode: Mode,
    /// Atoms of the fixed side: paid for exact in, received for exact out.
    pub amount: u64,
    /// The least received (exact in) or most paid (exact out), in atoms of
    /// the other token: the limit price, rounded so no fill passes it.
    pub other_amount_threshold: u64,
}

impl SwapOrder {
    /// The WIT `swap` record on `pool`: buy (`bid`) or sell (`ask`) the
    /// base, `amount` of it (`unit` base) or of the quote, at no worse than
    /// `limit` quote units per base unit. An amount rounds down to whole
    /// atoms. A sell may set a limit of 0, any price; a buy can't.
    pub fn from_swap(
        pool: &Pool,
        side: Side,
        amount: f64,
        unit: AmountUnit,
        limit: f64,
    ) -> SeatResult<Self> {
        let (direction, mode) = match (side, unit) {
            (Side::Bid, AmountUnit::Base) => (Direction::QuoteIn, Mode::ExactOut),
            (Side::Bid, AmountUnit::Quote) => (Direction::QuoteIn, Mode::ExactIn),
            (Side::Ask, AmountUnit::Base) => (Direction::BaseIn, Mode::ExactIn),
            (Side::Ask, AmountUnit::Quote) => (Direction::BaseIn, Mode::ExactOut),
        };
        let token = match unit {
            AmountUnit::Base => &pool.base,
            AmountUnit::Quote => &pool.quote,
        };
        let amount = atoms(amount, token.asset.decimals).ok_or_else(|| {
            format!("a swap amount of {amount} is not a positive number of atoms")
        })?;
        let limit = Limit::parse(limit)?;
        if side == Side::Bid && limit.mantissa == 0 {
            return Err("a buy needs a positive limit".into());
        }
        let threshold = limit.threshold(
            direction,
            mode,
            amount,
            pool.base.asset.decimals,
            pool.quote.asset.decimals,
        )?;
        Ok(Self {
            direction,
            mode,
            amount,
            other_amount_threshold: threshold,
        })
    }

    /// Whether a swap filled as `quoted` meets the threshold.
    pub fn accepts(&self, quoted: &Quoted) -> bool {
        assert_eq!(
            (quoted.direction, quoted.mode),
            (self.direction, self.mode),
            "a quote of another swap"
        );
        match self.mode {
            Mode::ExactIn => quoted.amount_out >= self.other_amount_threshold,
            Mode::ExactOut => quoted.amount_in <= self.other_amount_threshold,
        }
    }
}

/// Whole atoms in `units` of a token with `decimals`, rounded down: `None`
/// for a non-finite or negative amount, nothing, or more than a `u64`.
fn atoms(units: f64, decimals: u8) -> Option<u64> {
    let units = exact_decimal(units)?;
    let scaled = units.checked_mul(Decimal::from(10u64.checked_pow(decimals.into())?))?;
    let mut whole = scaled.floor();
    whole.rescale(0);
    u64::try_from(whole.mantissa()).ok().filter(|&a| a > 0)
}

/// `value` as the decimal it prints as: the shortest text that reads back
/// as the same `f64`, so a limit of 150.1 is 150.1, not the binary
/// fraction nearest it.
fn exact_decimal(value: f64) -> Option<Decimal> {
    if !(value.is_finite() && value >= 0.0) {
        return None;
    }
    Decimal::from_str(&value.to_string()).ok()
}

/// A limit price as an exact fraction, `mantissa / 10^scale` quote units per
/// base unit, so a threshold rounds once, at the last atom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Limit {
    mantissa: u128,
    scale: u32,
}

impl Limit {
    fn parse(limit: f64) -> SeatResult<Self> {
        let decimal = exact_decimal(limit)
            .ok_or_else(|| format!("a limit of {limit} is not a price"))?
            .normalize();
        let mantissa = u128::try_from(decimal.mantissa()).expect("not negative");
        Ok(Self {
            mantissa,
            scale: decimal.scale(),
        })
    }

    /// The other side's atoms at this price for `amount` atoms of the fixed
    /// side, rounded against the trader: up for what it must receive, down
    /// for what it may pay. With base `b` and quote `q` in atoms, the price
    /// is `q * 10^base_decimals / (b * 10^quote_decimals)`.
    fn threshold(
        self,
        direction: Direction,
        mode: Mode,
        amount: u64,
        base_decimals: u8,
        quote_decimals: u8,
    ) -> SeatResult<u64> {
        let overflow = || "the limit and the amount are too large to compare".to_string();
        let pow = |exponent: u32| 10u128.checked_pow(exponent).ok_or_else(overflow);
        let amount = u128::from(amount);
        // Quote atoms per base atom = numerator / denominator.
        let numerator = self
            .mantissa
            .checked_mul(pow(quote_decimals.into())?)
            .ok_or_else(overflow)?;
        let denominator = pow(self
            .scale
            .checked_add(base_decimals.into())
            .ok_or_else(overflow)?)?;
        let fixed_is_base = (direction == Direction::BaseIn) == (mode == Mode::ExactIn);
        let is_minimum = mode == Mode::ExactIn;
        let threshold = if fixed_is_base {
            // Quote atoms for `amount` base atoms.
            let quote = amount.checked_mul(numerator).ok_or_else(overflow)?;
            if is_minimum {
                quote.div_ceil(denominator)
            } else {
                quote / denominator
            }
        } else if numerator == 0 {
            // A sell at any price may pay any base for its quote.
            assert!(!is_minimum, "a buy's limit is positive");
            u128::from(u64::MAX)
        } else {
            // Base atoms for `amount` quote atoms.
            let base = amount.checked_mul(denominator).ok_or_else(overflow)?;
            if is_minimum {
                base.div_ceil(numerator)
            } else {
                base / numerator
            }
        };
        let threshold = u64::try_from(threshold).unwrap_or(u64::MAX);
        if !is_minimum && threshold == 0 {
            return Err("at its limit, the swap may pay nothing".into());
        }
        Ok(threshold)
    }
}

/// An account swapping through one pool, signed by its host, reading and
/// sending through the client it is given.
/// A host capability; guests never install or replace the execution guard.
/// Observations are captured before the asynchronous quote read starts.
pub trait ExecutionGuard: Send + Sync {
    fn roundtrip_cost(&self, _compute_unit_limit: u32) -> SeatResult<mtx_core::roundtrip::Cost> {
        Err("roundtrip cost capability unavailable".into())
    }

    /// A swap the seat built for `order`, with what the pool quoted it at.
    fn observed(
        &self,
        pool: &Pool,
        order: SwapOrder,
        quoted: &Quoted,
        instructions: &[Instruction],
        started: std::time::Instant,
    ) -> SeatResult;
    fn authorize(&self, plan: &TransactionPlan) -> SeatResult<TransactionPlan>;

    /// Whether it admits a strategy's own tip or priority fee
    /// (`TransactionPlan::inclusion`) against a bundle delivery.
    fn admits_inclusion(&self) -> bool {
        false
    }
}

/// What a live round trip takes of a line's options: its atomic group,
/// always; a tip, a priority fee, a compute limit and a Jito route when its
/// guard admits them against a bundle delivery (`admits`). Bundle ids,
/// retries and other routes aren't honoured live, so they are refused
/// rather than dropped.
fn live_options(options: mtx_kit::TxOptions, admits: bool) -> SeatResult {
    if options.atomic.is_none() {
        return Err("live round trip requires atomic options".into());
    }
    let asks = options.tip.is_some() || options.cu_price.is_some() || options.cu_limit.is_some();
    let route_ok = matches!(options.route, None | Some(mtx_kit::Route::Jito { .. }));
    if options.bundle.is_some() || options.retry_until_slot.is_some() || !route_ok {
        return Err("live round trip takes no bundle id, retries or route but Jito's".into());
    }
    if (asks || options.route.is_some()) && !admits {
        return Err(
            "live round trip accepts atomic grouping only: a tip or priority fee needs the pool's bundle delivery"
                .into(),
        );
    }
    Ok(())
}

pub struct PoolSeat {
    guard: Option<Arc<dyn ExecutionGuard>>,
    market: String,
    pool: Pool,
    chain: Arc<dyn ChainClient>,
    /// Where it reads the pool's state to quote and build on, if not
    /// `chain` ([`PoolSeat::reading`]).
    reads: Option<Arc<dyn ChainClient>>,
    signer: Keypair,
    /// Its chain pools sends (see [`SeatChain::pooled`]).
    pooled: bool,
    /// Lookup tables its swaps may use: a session's table of the pool's
    /// accounts, which a route needs to fit in a transaction.
    lookup_tables: Vec<AddressLookupTableAccount>,
}

impl PoolSeat {
    pub fn new(pool: Pool, chain: Arc<dyn ChainClient>, signer: Keypair) -> Self {
        Self {
            guard: None,
            market: pool.instrument.to_string(),
            pool,
            chain,
            reads: None,
            signer,
            pooled: false,
            lookup_tables: Vec::new(),
        }
    }

    /// This seat, quoting and building its swaps on the pool state `reads`
    /// gives: the same state its strategy decided on, where `chain` (which
    /// its sends go through) would read an older one.
    pub fn reading(self, reads: Arc<dyn ChainClient>) -> Self {
        Self {
            reads: Some(reads),
            ..self
        }
    }

    /// The chain its pool state comes from.
    fn state_chain(&self) -> &dyn ChainClient {
        self.reads.as_deref().unwrap_or(self.chain.as_ref())
    }

    pub fn guarded(mut self, guard: Arc<dyn ExecutionGuard>) -> Self {
        assert!(self.guard.is_none(), "a seat has one execution guard");
        self.guard = Some(guard);
        self
    }

    /// This seat, its sends into a pool if `pooled` (see
    /// [`SeatChain::pooled`]).
    pub fn pooled(self, pooled: bool) -> Self {
        Self { pooled, ..self }
    }

    /// This seat, its swaps free to use `tables`.
    pub fn with_lookup_tables(self, tables: Vec<AddressLookupTableAccount>) -> Self {
        Self {
            lookup_tables: tables,
            ..self
        }
    }

    /// `swap_v2` for `order`, filled as `quoted` on `state`, after the
    /// owner's token accounts for both tokens.
    pub fn swap_instructions(
        &self,
        state: &State,
        order: &SwapOrder,
        quoted: &Quoted,
    ) -> SeatResult<Vec<Instruction>> {
        self.swap_instructions_limited(state, order, quoted, 0)
    }

    /// The swap [`State::quote_to_price`] quoted: in at most what it takes,
    /// out at least what it gives, stopped by the program at `limit`.
    pub fn swap_to_price(
        &self,
        state: &State,
        quoted: &Quoted,
        limit: u128,
    ) -> SeatResult<Vec<Instruction>> {
        assert_eq!(
            quoted.mode,
            Mode::ExactIn,
            "a swap to a price fixes what goes in"
        );
        let order = SwapOrder {
            direction: quoted.direction,
            mode: Mode::ExactIn,
            amount: quoted.amount_in,
            other_amount_threshold: quoted.amount_out,
        };
        self.swap_instructions_limited(state, &order, quoted, limit)
    }

    fn swap_instructions_limited(
        &self,
        state: &State,
        order: &SwapOrder,
        quoted: &Quoted,
        sqrt_price_limit_x64: u128,
    ) -> SeatResult<Vec<Instruction>> {
        assert_eq!(
            (quoted.direction, quoted.mode, quoted.fixed()),
            (order.direction, order.mode, order.amount),
            "the quote is of this order"
        );
        let owner = self.signer.pubkey();
        let pool = &self.pool;
        match state {
            State::MeteoraDammV2 { snapshot } => {
                // Checked by instructions() before this infallible assembly path.
                let instruction = meteora_instruction(snapshot, owner, order)?;
                let mut out = damm::ix::create_token_accounts(owner, owner, snapshot).to_vec();
                out.push(instruction);
                Ok(out)
            }
            State::Whirlpool { pool: decoded, .. } => {
                let programs = whirlpool::ix::MintPrograms {
                    token_a: pool.base.token_program,
                    token_b: pool.quote.token_program,
                };
                let tick_arrays: [Pubkey; whirlpool::SWAP_TICK_ARRAYS_MAX] = quoted
                    .tick_arrays
                    .as_slice()
                    .try_into()
                    .expect("a Whirlpool quote names three arrays");
                let args = whirlpool::ix::SwapV2Args {
                    direction: whirlpool_direction(order.direction),
                    mode: whirlpool_mode(order.mode),
                    amount: order.amount,
                    other_amount_threshold: order.other_amount_threshold,
                    sqrt_price_limit_x64,
                };
                // The arrays either side of the quote's: when the price moves
                // an array either way before the swap runs, the program
                // requires one of them, and a swap without it fails 6038.
                let supplemental: Vec<Pubkey> =
                    whirlpool::supplemental_tick_array_start_indexes(decoded, args.direction)
                        .into_iter()
                        .map(|start| whirlpool::ix::tick_array_address(&pool.address, start))
                        .filter(|array| !tick_arrays.contains(array))
                        .collect();
                let mut out =
                    whirlpool::ix::create_token_accounts(&owner, &owner, decoded, &programs)
                        .to_vec();
                out.push(whirlpool::ix::swap_v2_with_supplemental(
                    &owner,
                    &pool.address,
                    decoded,
                    &programs,
                    &tick_arrays,
                    &supplemental,
                    &args,
                ));
                Ok(out)
            }
            State::RaydiumClmm {
                pool: decoded,
                extension,
                tick_arrays: loaded,
                ..
            } => {
                let programs = clmm::ix::MintPrograms {
                    token_0: pool.base.token_program,
                    token_1: pool.quote.token_program,
                };
                let tick_arrays = with_next_tick_array(
                    &pool.address,
                    &quoted.tick_arrays,
                    loaded,
                    order.direction,
                );
                let extension_address = clmm::ix::bitmap_extension_address(&pool.address);
                let args = clmm::ix::SwapV2Args {
                    direction: clmm_direction(order.direction),
                    mode: clmm_mode(order.mode),
                    amount: order.amount,
                    other_amount_threshold: order.other_amount_threshold,
                    sqrt_price_limit_x64,
                };
                let mut out =
                    clmm::ix::create_token_accounts(&owner, &owner, decoded, &programs).to_vec();
                out.push(clmm::ix::swap_v2(
                    &owner,
                    &pool.address,
                    decoded,
                    &programs,
                    extension.is_some().then_some(&extension_address),
                    &tick_arrays,
                    &args,
                ));
                Ok(out)
            }
            State::PumpSwap {
                pool: decoded,
                global,
                ..
            } => {
                if sqrt_price_limit_x64 != 0 {
                    return Err("PumpSwap swaps take no price limit".into());
                }
                pump::ix::check_supported(decoded).map_err(|e| e.to_string())?;
                let programs = pump::ix::MintPrograms {
                    base: pool.base.token_program,
                    quote: pool.quote.token_program,
                };
                let trade = match (order.direction, order.mode) {
                    (Direction::BaseIn, Mode::ExactIn) => pump::ix::Trade::Sell {
                        base_in: order.amount,
                        min_quote_out: order.other_amount_threshold,
                    },
                    (Direction::QuoteIn, Mode::ExactIn) => pump::ix::Trade::BuyExactQuoteIn {
                        quote_in: order.amount,
                        min_base_out: order.other_amount_threshold,
                    },
                    (Direction::QuoteIn, Mode::ExactOut) => pump::ix::Trade::Buy {
                        base_out: order.amount,
                        max_quote_in: order.other_amount_threshold,
                    },
                    (Direction::BaseIn, Mode::ExactOut) => {
                        return Err("PumpSwap sells only exact amounts in".into());
                    }
                };
                // Any listed recipient will do; spreading trades over them
                // by pool keeps one recipient's account from serializing
                // every trade (the program's README asks for it).
                let recipient =
                    global.buyback_fee_recipients[usize::from(pool.address.to_bytes()[0]) % 8];
                if recipient == Pubkey::default() {
                    return Err("the global config lists no buyback fee recipient".into());
                }
                let mut out =
                    pump::ix::create_token_accounts(&owner, &owner, decoded, &programs).to_vec();
                out.push(pump::ix::trade_v2(
                    &owner,
                    &pool.address,
                    decoded,
                    &programs,
                    &recipient,
                    trade,
                ));
                Ok(out)
            }
            State::MeteoraDlmm {
                pair,
                has_extension,
                ..
            } => {
                if sqrt_price_limit_x64 != 0 || order.mode != Mode::ExactIn {
                    return Err("DLMM swaps here are exact in, with no price limit".into());
                }
                let End::Dlmm(quote) = &quoted.end else {
                    unreachable!("a DLMM state quotes DLMM swaps")
                };
                let programs = dlmm::ix::MintPrograms {
                    x: pool.base.token_program,
                    y: pool.quote.token_program,
                };
                let swap = dlmm::ix::Swap2 {
                    swap_for_y: order.direction == Direction::BaseIn,
                    amount_in: order.amount,
                    min_amount_out: order.other_amount_threshold,
                    bin_arrays: dlmm::bin_array_addresses(&pool.address, quote),
                    bitmap_extension: has_extension
                        .then(|| dlmm::ix::bitmap_extension_address(&pool.address)),
                };
                let mut out =
                    dlmm::ix::create_token_accounts(&owner, &owner, pair, &programs).to_vec();
                out.push(dlmm::ix::swap2(
                    &owner,
                    &pool.address,
                    pair,
                    &programs,
                    &swap,
                ));
                Ok(out)
            }
        }
    }
}

#[async_trait]
impl Seat for PoolSeat {
    fn market(&self) -> &str {
        &self.market
    }

    fn executes(&self, action: &Action) -> bool {
        matches!(action, Action::Pool(mtx_kit::PoolAction::Swap { .. }))
    }

    async fn send(&self, planned: &Planned) -> Sent {
        let built = match self.instructions(planned).await {
            Ok(built) => built,
            Err(reason) => {
                return Sent {
                    state: SendState::NotSent(reason),
                    sent: false,
                };
            }
        };
        self.send_plan(&built.plan()).await
    }

    async fn send_plan(&self, plan: &TransactionPlan) -> Sent {
        let authorized;
        let plan = if let Some(guard) = &self.guard {
            match guard.authorize(plan) {
                Ok(plan) => {
                    authorized = plan;
                    &authorized
                }
                Err(reason) => {
                    return Sent {
                        state: SendState::NotSent(reason),
                        sent: false,
                    };
                }
            }
        } else {
            plan
        };
        sent_on(self.chain.as_ref(), &self.signer, plan, self.pooled).await
    }

    /// The swap, quoted on the pool now and refused if that quote passes
    /// the limit; on chain, the limit's threshold refuses it if the pool
    /// moves past it first. In an atomic group, the pool the swap meets is
    /// the one the group's earlier lines leave, not the one quoted now: only
    /// the threshold on chain judges it. A line's reduce-only flag has
    /// nothing to set on a pool: the sheet's planner already cut the swap
    /// to the position.
    async fn instructions(&self, planned: &Planned) -> SeatResult<Built> {
        let &Action::Pool(mtx_kit::PoolAction::Swap {
            side,
            amount,
            unit,
            limit,
        }) = &planned.action
        else {
            return Err("a pool executes swaps only".into());
        };
        if let Some(guard) = &self.guard {
            let options = planned
                .tx
                .ok_or("live round trip requires atomic options")?;
            live_options(options, guard.admits_inclusion())?;
        }
        let started = std::time::Instant::now();
        let order = SwapOrder::from_swap(&self.pool, side, amount, unit, limit)?;
        let state = State::read(self.state_chain(), &self.pool)
            .await
            .map_err(|e| e.to_string())?;
        let quoted = state.quote(
            &self.pool.address,
            order.direction,
            order.mode,
            order.amount,
        )?;
        let grouped = planned.tx.is_some_and(|tx| tx.atomic.is_some());
        if (!grouped || self.guard.is_some()) && !order.accepts(&quoted) {
            let price = quoted.price(&self.pool).unwrap_or(f64::NAN);
            return Err(format!(
                "the pool fills it at {price}, past the limit {limit}"
            ));
        }
        let instructions = self.swap_instructions(&state, &order, &quoted)?;
        if let Some(guard) = &self.guard {
            guard.observed(&self.pool, order, &quoted, &instructions, started)?;
        }
        Ok(Built {
            instructions,
            lookup_tables: self.lookup_tables.clone(),
            compute_unit_limit: self.pool.program.compute_unit_limit(),
            label: format!("{} {:?}", self.market, planned.action),
        })
    }

    async fn top(&self) -> SeatResult<(Option<f64>, Option<f64>)> {
        let state = State::read(self.state_chain(), &self.pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(state.top(&self.pool))
    }

    /// The base the wallet holds, in base units.
    async fn position(&self) -> SeatResult<f64> {
        let atoms = token::owned_amount(
            self.chain.as_ref(),
            &self.signer.pubkey(),
            &self.pool.base.mint,
        )
        .await
        .map_err(|e| e.to_string())?;
        Ok(atoms as f64 / 10f64.powi(self.pool.base.asset.decimals.into()))
    }
}

fn meteora_direction(direction: Direction) -> damm::Direction {
    match direction {
        Direction::BaseIn => damm::Direction::AToB,
        Direction::QuoteIn => damm::Direction::BToA,
    }
}
fn meteora_instruction(
    snapshot: &damm::Snapshot,
    owner: Pubkey,
    order: &SwapOrder,
) -> SeatResult<Instruction> {
    if order.amount == 0 || order.other_amount_threshold == 0 {
        return Err("Meteora requires positive input and output bounds".into());
    }
    let (input_max, output_min) = match order.mode {
        Mode::ExactIn => (order.amount, order.other_amount_threshold),
        Mode::ExactOut => (order.other_amount_threshold, order.amount),
    };
    let now = snapshot.observation();
    let fee = snapshot
        .pool()
        .fee_numerator(now)
        .map_err(|e| e.to_string())?;
    let limits = damm::Limits {
        require_immutable_mints: false,
        input_max,
        output_min,
        fee_numerator_max: fee,
        slippage_bps_max: 9_999,
        age_slots_max: 0,
        age_seconds_max: 0,
    };
    // The runtime's shared authority independently reserves spendable inventory.
    match order.mode {
        Mode::ExactIn => snapshot
            .plan(
                owner,
                meteora_direction(order.direction),
                order.amount,
                input_max,
                limits,
                now,
            )
            .and_then(|plan| plan.instruction(snapshot, now, input_max)),
        Mode::ExactOut => snapshot
            .plan_exact_out(
                owner,
                meteora_direction(order.direction),
                order.amount,
                input_max,
                limits,
                now,
            )
            .and_then(|plan| plan.instruction(snapshot, now, input_max)),
    }
    .map_err(|error| error.to_string())
}

#[cfg(test)]
pub(crate) mod tests {
    #[test]
    fn a_live_round_trip_takes_a_strategy_s_fees_only_where_its_guard_admits_them() {
        use mtx_kit::{Route, TxOptions};
        let atomic = TxOptions {
            atomic: Some(1),
            ..TxOptions::default()
        };
        let tipped = TxOptions {
            tip: Some(50_000),
            route: Some(Route::Jito {
                bundle_only: true,
                dont_front: false,
            }),
            ..atomic
        };
        let priced = TxOptions {
            cu_price: Some(150_000),
            cu_limit: Some(300_000),
            ..atomic
        };
        for admits in [false, true] {
            assert!(super::live_options(atomic, admits).is_ok());
            assert!(super::live_options(TxOptions::default(), admits).is_err());
            assert!(
                super::live_options(
                    TxOptions {
                        bundle: Some(2),
                        ..tipped
                    },
                    admits
                )
                .is_err()
            );
            assert!(
                super::live_options(
                    TxOptions {
                        retry_until_slot: Some(9),
                        ..atomic
                    },
                    admits
                )
                .is_err()
            );
            assert!(
                super::live_options(
                    TxOptions {
                        route: Some(Route::Staked),
                        ..atomic
                    },
                    admits
                )
                .is_err()
            );
        }
        assert!(super::live_options(tipped, false).is_err());
        assert!(super::live_options(priced, false).is_err());
        assert!(super::live_options(tipped, true).is_ok());
        assert!(super::live_options(priced, true).is_ok());
    }

    #[test]
    fn every_direction_in_declaration_order() {
        let every: Vec<super::Direction> = super::Direction::ALL.to_vec();
        assert_eq!(every, [super::Direction::BaseIn, super::Direction::QuoteIn]);
    }

    #[test]
    fn every_program_in_declaration_order() {
        let every: Vec<super::Program> = super::Program::ALL.to_vec();
        assert_eq!(
            every,
            [
                super::Program::MeteoraDammV2,
                super::Program::Whirlpool,
                super::Program::RaydiumClmm,
                super::Program::PumpSwap,
                super::Program::MeteoraDlmm
            ]
        );
    }

    #[test]
    fn programs_are_exhaustive_and_distinct() {
        let mut ids = std::collections::BTreeSet::new();
        let mut venues = std::collections::BTreeSet::new();
        let mut protocols = Vec::new();
        for program in Program::ALL.iter().copied() {
            assert_eq!(Program::of_id(&program.id()), Some(program));
            assert_eq!(Program::of_venue(program.venue()), Some(program));
            assert!(ids.insert(program.id()), "{program:?} shares its id");
            assert!(
                venues.insert(program.venue()),
                "{program:?} shares its venue"
            );
            assert!(
                !protocols.contains(&program.protocol()),
                "{program:?} shares its protocol"
            );
            protocols.push(program.protocol());
        }
        assert_eq!(ids.len(), Program::ALL.len());
        let listed: std::collections::BTreeSet<_> = VENUES.into_iter().collect();
        assert_eq!(listed, venues, "VENUES names every program's venue once");
        assert_eq!(Program::of_id(&Pubkey::new_unique()), None);
        assert_eq!(Program::of_venue("unknown"), None);
    }

    use std::{collections::HashMap, io::Read as _};

    use base64::Engine as _;
    use mtx_kit::{
        Signature,
        chain::{TokenBalanceChange, mock::MockChainClient},
        token::TOKEN_PROGRAM_ID,
    };
    use solana_account::Account;

    use super::*;
    use crate::venue::InterfaceKind;

    #[test]
    fn a_round_trip_leg_requests_what_it_uses_not_the_kits_worst_case() {
        let programs = [
            Program::MeteoraDammV2,
            Program::Whirlpool,
            Program::RaydiumClmm,
            Program::PumpSwap,
            Program::MeteoraDlmm,
        ];
        for program in programs {
            assert!(program.round_trip_compute_unit_limit() <= program.compute_unit_limit());
        }
        // An Orca entry and a DLMM exit used to ask for the whole 1.4M
        // ceiling, dividing a bid's per-unit price by about 3.6.
        let pair = Program::Whirlpool.round_trip_compute_unit_limit()
            + Program::MeteoraDlmm.round_trip_compute_unit_limit();
        assert!(pair <= 400_000, "{pair}");
        assert!(Program::Whirlpool.compute_unit_limit() >= 3 * pair);
    }

    /// After both fixture pools' open times; their fees are static, so the
    /// exact time doesn't matter (the kit's own tests use it).
    const TIMESTAMP_S: i64 = 1_763_700_000;
    const SOL_ATOMS: u64 = 1_000_000_000;
    const USDC_ATOMS: u64 = 1_000_000;

    #[derive(serde::Deserialize)]
    struct Fixture {
        pool: String,
        accounts: HashMap<String, FixtureAccount>,
    }

    #[derive(serde::Deserialize)]
    struct FixtureAccount {
        data: String,
    }

    /// An Orca swap carries the tick arrays either side of its quote's as
    /// supplemental accounts, after the oracle: a price that moved an array
    /// either way before the swap ran still finds the array it starts in.
    #[tokio::test]
    async fn an_orca_swap_carries_the_tick_arrays_either_side_of_its_quote() {
        /// `swap_v2`'s fixed accounts, the oracle last; supplemental arrays follow.
        const SWAP_V2_ACCOUNTS: usize = 15;
        let (chain, instrument) = chain_of(ORCA.0, ORCA.1);
        let pool = Pool::read(&*chain, &instrument).await.expect("pool");
        let state = State::read(&*chain, &pool).await.expect("state");
        let State::Whirlpool { pool: decoded, .. } = &state else {
            unreachable!("an Orca fixture")
        };
        let seat = PoolSeat::new(pool.clone(), chain.clone(), Keypair::new());
        for direction in [Direction::BaseIn, Direction::QuoteIn] {
            let quoted = state
                .quote(&pool.address, direction, Mode::ExactIn, 1_000)
                .expect("a small swap");
            let order = SwapOrder {
                direction,
                mode: Mode::ExactIn,
                amount: quoted.amount_in,
                other_amount_threshold: quoted.amount_out,
            };
            let instructions = seat
                .swap_instructions(&state, &order, &quoted)
                .expect("instructions");
            let swap = instructions.last().expect("the swap");
            assert_eq!(swap.program_id, whirlpool::PROGRAM_ID);
            let carried: Vec<Pubkey> = swap.accounts[SWAP_V2_ACCOUNTS..]
                .iter()
                .map(|meta| meta.pubkey)
                .collect();
            let expected: Vec<Pubkey> = whirlpool::supplemental_tick_array_start_indexes(
                decoded,
                whirlpool_direction(direction),
            )
            .into_iter()
            .map(|start| whirlpool::ix::tick_array_address(&pool.address, start))
            .filter(|array| !quoted.tick_arrays.contains(array))
            .collect();
            assert_eq!(carried, expected, "{direction:?}");
            assert_eq!(carried.len(), 2, "{direction:?}: one array either side");
        }
    }

    /// A Raydium swap carries one loaded tick array past those its quote
    /// walked, in its own direction, and never reorders the walked ones.
    #[tokio::test]
    async fn a_raydium_swap_carries_the_next_tick_array_in_its_direction() {
        let (chain, instrument) = chain_of(RAYDIUM.0, RAYDIUM.1);
        let pool = Pool::read(&*chain, &instrument).await.expect("pool");
        let state = State::read(&*chain, &pool).await.expect("state");
        let State::RaydiumClmm {
            tick_arrays: loaded,
            ..
        } = &state
        else {
            unreachable!("a Raydium fixture")
        };
        for direction in [Direction::BaseIn, Direction::QuoteIn] {
            let quoted = state
                .quote(&pool.address, direction, Mode::ExactIn, 1_000)
                .expect("a small swap");
            let carried =
                super::with_next_tick_array(&pool.address, &quoted.tick_arrays, loaded, direction);
            assert_eq!(
                &carried[..quoted.tick_arrays.len()],
                quoted.tick_arrays.as_slice()
            );
            assert!(
                carried.len() <= quoted.tick_arrays.len() + 1,
                "one more at most"
            );
            if let Some(extra) = carried.get(quoted.tick_arrays.len()) {
                let start_of = |address: &Pubkey| {
                    loaded
                        .iter()
                        .map(|a| a.start_tick_index)
                        .find(|start| {
                            clmm::ix::tick_array_address(&pool.address, *start) == *address
                        })
                        .expect("a loaded array")
                };
                let walked: Vec<i32> = quoted.tick_arrays.iter().map(start_of).collect();
                let extra = start_of(extra);
                match direction {
                    Direction::BaseIn => {
                        assert!(walked.iter().all(|w| extra < *w), "lower for a sell")
                    }
                    Direction::QuoteIn => {
                        assert!(walked.iter().all(|w| extra > *w), "higher for a buy")
                    }
                }
            }
        }
    }

    /// A chain holding one of the kit's mainnet fixtures (the pool and its
    /// accounts, owned by `program`), both mints and the clock.
    pub(crate) fn chain_of(fixture: &str, program: Program) -> (Arc<MockChainClient>, MarketRef) {
        let path = format!(
            "{}/../kit/tests/fixtures/{fixture}/accounts.json.gz",
            env!("CARGO_MANIFEST_DIR")
        );
        let mut json = String::new();
        flate2::read::GzDecoder::new(std::fs::File::open(path).expect("fixture"))
            .read_to_string(&mut json)
            .expect("gzip");
        let fixture: Fixture = serde_json::from_str(&json).expect("fixture json");
        let chain = MockChainClient::new();
        let owned = |owner: Pubkey, data: Vec<u8>| Account {
            lamports: 1_000_000_000,
            data,
            owner,
            executable: false,
            rent_epoch: 0,
        };
        for (key, account) in &fixture.accounts {
            let data = base64::engine::general_purpose::STANDARD
                .decode(&account.data)
                .expect("base64");
            chain.set_account(key.parse().expect("key"), owned(program.id(), data));
        }
        for (mint, decimals) in [(WRAPPED_SOL_MINT, 9), (USDC_MINT, 6)] {
            // An SPL mint: authority, supply, then decimals and the
            // initialized flag at 44 and 45.
            let mut data = vec![0u8; 82];
            data[44] = decimals;
            data[45] = 1;
            chain.set_account(mint, owned(TOKEN_PROGRAM_ID, data));
        }
        let mut clock = vec![0u8; 40];
        clock[32..40].copy_from_slice(&TIMESTAMP_S.to_le_bytes());
        chain.set_account(CLOCK_SYSVAR, owned(Pubkey::default(), clock));
        let instrument = MarketRef {
            venue: match program {
                Program::MeteoraDammV2 => "meteora".into(),
                Program::Whirlpool => "orca".into(),
                Program::RaydiumClmm => "raydium".into(),
                Program::PumpSwap => pump::VENUE.into(),
                Program::MeteoraDlmm => dlmm::VENUE.into(),
            },
            kind: MarketKind::Amm,
            symbol: fixture.pool,
        };
        (Arc::new(chain), instrument)
    }

    async fn market_of(fixture: &str, program: Program) -> (Arc<MockChainClient>, PoolMarket) {
        let (chain, instrument) = chain_of(fixture, program);
        let venue = Amm::connect(
            &instrument.venue,
            chain.clone(),
            std::slice::from_ref(&instrument),
        )
        .await
        .expect("venue");
        assert_eq!(venue.markets(), vec![instrument.clone()]);
        let pool = venue.pools()[0].clone();
        let market = PoolMarket {
            pool,
            chain: chain.clone(),
        };
        (chain, market)
    }

    #[derive(serde::Deserialize)]
    struct OwnedFixture {
        pool: String,
        accounts: HashMap<String, OwnedAccount>,
    }

    #[derive(serde::Deserialize)]
    struct OwnedAccount {
        owner: String,
        data: String,
    }

    /// A chain holding the kit's PumpSwap pool fixture: the pool, its
    /// config, fee schedule, mints and vaults, each with its own owner.
    pub(crate) fn pumpswap_chain() -> (Arc<MockChainClient>, MarketRef) {
        let path = format!(
            "{}/../kit/tests/fixtures/pumpswap-sol-pool/accounts.json.gz",
            env!("CARGO_MANIFEST_DIR")
        );
        let mut json = String::new();
        flate2::read::GzDecoder::new(std::fs::File::open(path).expect("fixture"))
            .take(1_000_000)
            .read_to_string(&mut json)
            .expect("gzip");
        let fixture: OwnedFixture = serde_json::from_str(&json).expect("fixture");
        let chain = MockChainClient::new();
        let owned = |owner: Pubkey, data: Vec<u8>| Account {
            lamports: 1_000_000_000,
            data,
            owner,
            executable: false,
            rent_epoch: 0,
        };
        for (key, account) in &fixture.accounts {
            let data = base64::engine::general_purpose::STANDARD
                .decode(&account.data)
                .expect("base64");
            chain.set_account(
                key.parse().expect("key"),
                owned(account.owner.parse().expect("owner"), data),
            );
        }
        let instrument = MarketRef {
            venue: pump::VENUE.into(),
            kind: MarketKind::Amm,
            symbol: fixture.pool,
        };
        (Arc::new(chain), instrument)
    }

    /// A chain holding the kit's DLMM pair fixture, its bank at the
    /// clock's slot.
    pub(crate) fn dlmm_chain() -> (Arc<MockChainClient>, MarketRef) {
        let path = format!(
            "{}/../kit/tests/fixtures/meteora-dlmm-pair/accounts.json.gz",
            env!("CARGO_MANIFEST_DIR")
        );
        let mut json = String::new();
        flate2::read::GzDecoder::new(std::fs::File::open(path).expect("fixture"))
            .take(4_000_000)
            .read_to_string(&mut json)
            .expect("gzip");
        let fixture: OwnedFixture = serde_json::from_str(&json).expect("fixture");
        let chain = MockChainClient::new();
        for (key, account) in &fixture.accounts {
            let data = base64::engine::general_purpose::STANDARD
                .decode(&account.data)
                .expect("base64");
            if key == &CLOCK_SYSVAR.to_string() {
                chain.set_slot(u64::from_le_bytes(data[..8].try_into().expect("slot")));
            }
            chain.set_account(
                key.parse().expect("key"),
                Account {
                    lamports: 1_000_000_000,
                    data,
                    owner: account.owner.parse().expect("owner"),
                    executable: false,
                    rent_epoch: 0,
                },
            );
        }
        let instrument = MarketRef {
            venue: dlmm::VENUE.into(),
            kind: MarketKind::Amm,
            symbol: fixture.pool,
        };
        (Arc::new(chain), instrument)
    }

    #[tokio::test]
    async fn a_dlmm_pair_quotes_advances_and_builds_its_swap() {
        let (chain, instrument) = dlmm_chain();
        let pool = Pool::read(&*chain, &instrument).await.expect("pool");
        assert_eq!(pool.program, Program::MeteoraDlmm);
        let observed = State::read(&*chain, &pool).await.expect("state");
        let State::MeteoraDlmm { has_extension, .. } = &observed else {
            panic!("a DLMM state");
        };
        assert!(*has_extension, "the fixture pair has a bitmap extension");
        let small = 10u64.pow(u32::from(pool.base.asset.decimals)) / 1_000;
        let sell = observed
            .quote(
                &pool.address,
                Direction::BaseIn,
                Mode::ExactIn,
                small.max(1),
            )
            .expect("sell");
        assert!(
            observed
                .quote(&pool.address, Direction::BaseIn, Mode::ExactOut, 1)
                .is_err(),
            "exact out isn't quoted"
        );
        let mut state = observed.clone();
        let before = state.sqrt_price_x64();
        state.advance(&sell).expect("advance");
        assert!(
            state.sqrt_price_x64() <= before,
            "a sell never raises the price"
        );
        let fee = observed.fee_fraction();
        assert!(fee > 0.0 && fee <= 0.1, "a fee fraction, not {fee}");
        let (bid, ask) = observed.top(&pool);
        assert!(
            bid.expect("bid") >= ask.expect("ask"),
            "each side pays the fee"
        );
        let seat = PoolSeat::new(pool.clone(), chain.clone(), Keypair::new());
        let order = SwapOrder {
            direction: Direction::BaseIn,
            mode: Mode::ExactIn,
            amount: sell.amount_in,
            other_amount_threshold: sell.amount_out,
        };
        let instructions = seat
            .swap_instructions(&observed, &order, &sell)
            .expect("instructions");
        assert_eq!(instructions.len(), 3);
        let swap = &instructions[2];
        assert_eq!(swap.program_id, dlmm::PROGRAM_ID);
        assert_eq!(swap.data[..8], dlmm::ix::SWAP2_DISCRIMINATOR);
        assert_eq!(
            u64::from_le_bytes(swap.data[16..24].try_into().unwrap()),
            sell.amount_out
        );
        assert_eq!(
            swap.accounts[1].pubkey,
            dlmm::ix::bitmap_extension_address(&pool.address)
        );
        let End::Dlmm(quote) = &sell.end else {
            panic!("a DLMM quote")
        };
        assert_eq!(
            swap.accounts.len(),
            16 + quote.bin_arrays.len(),
            "its bin arrays follow"
        );
    }

    #[tokio::test]
    async fn a_pumpswap_pool_quotes_advances_and_builds_its_v2_trades() {
        let (chain, instrument) = pumpswap_chain();
        let pool = Pool::read(&*chain, &instrument).await.expect("pool");
        assert_eq!(pool.program, Program::PumpSwap);
        assert_eq!(pool.quote.mint, WRAPPED_SOL_MINT, "a SOL-quoted coin");
        let observed = State::read(&*chain, &pool).await.expect("state");
        let State::PumpSwap {
            pool: decoded,
            global,
            fees,
            reserves,
        } = &observed
        else {
            panic!("a PumpSwap state");
        };
        // The state quotes exactly what the kit does.
        let sell = observed
            .quote(
                &pool.address,
                Direction::BaseIn,
                Mode::ExactIn,
                reserves.base / 1_000,
            )
            .expect("sell");
        let kit = pump::quote_exact_in(
            decoded,
            global,
            fees,
            reserves,
            pump::Direction::BaseIn,
            reserves.base / 1_000,
        )
        .expect("kit");
        assert_eq!(
            (sell.amount_in, sell.amount_out),
            (kit.amount_in, kit.amount_out)
        );
        assert!(
            observed
                .quote(&pool.address, Direction::BaseIn, Mode::ExactOut, 1_000)
                .is_err(),
            "PumpSwap has no exact-out sell"
        );
        // A sell lowers the price and a buy raises it, each from where the
        // last one left the pool.
        let mut state = observed.clone();
        let before = state.mid(&pool);
        state.advance(&sell).expect("advance");
        assert!(state.mid(&pool) < before);
        let buy = state
            .quote(&pool.address, Direction::QuoteIn, Mode::ExactIn, SOL_ATOMS)
            .expect("buy");
        let lower = state.mid(&pool);
        state.advance(&buy).expect("advance");
        assert!(state.mid(&pool) > lower);
        let fee = observed.fee_fraction();
        assert!(fee > 0.0 && fee < 0.05, "a fee fraction, not {fee}");
        let (bid, ask) = observed.top(&pool);
        assert!(
            bid.expect("bid") > ask.expect("ask"),
            "each side pays the fee"
        );
        // Both token accounts, then the v2 trade with its threshold where
        // a guard reads it.
        let seat = PoolSeat::new(pool.clone(), chain.clone(), Keypair::new());
        let order = SwapOrder {
            direction: Direction::BaseIn,
            mode: Mode::ExactIn,
            amount: sell.amount_in,
            other_amount_threshold: sell.amount_out,
        };
        let instructions = seat
            .swap_instructions(&observed, &order, &sell)
            .expect("instructions");
        assert_eq!(instructions.len(), 3);
        let trade = &instructions[2];
        assert_eq!(trade.program_id, pump::PROGRAM_ID);
        assert_eq!(trade.data[..8], pump::ix::SELL_V2_DISCRIMINATOR);
        assert_eq!(
            u64::from_le_bytes(trade.data[16..24].try_into().unwrap()),
            sell.amount_out
        );
    }

    /// A Token-2022 mint of `decimals` with the given extensions, each a
    /// type and its value.
    pub(crate) fn token_2022_mint(decimals: u8, extensions: &[(u16, Vec<u8>)]) -> Vec<u8> {
        let mut data = vec![0u8; 82];
        data[44] = decimals;
        data[45] = 1;
        data.resize(165, 0);
        data.push(1);
        for (kind, value) in extensions {
            data.extend_from_slice(&kind.to_le_bytes());
            data.extend_from_slice(&u16::try_from(value.len()).unwrap().to_le_bytes());
            data.extend_from_slice(value);
        }
        data
    }

    /// A `TransferFeeConfig` charging `basis_points`, at most `maximum`, in
    /// both its configs.
    pub(crate) fn transfer_fee_config(basis_points: u16, maximum: u64) -> (u16, Vec<u8>) {
        let mut value = vec![0u8; 108];
        for at in [72, 90] {
            value[at + 8..at + 16].copy_from_slice(&maximum.to_le_bytes());
            value[at + 16..at + 18].copy_from_slice(&basis_points.to_le_bytes());
        }
        (1, value)
    }

    /// Replaces `mint` on `chain` with a Token-2022 mint of the same
    /// decimals carrying `extensions`.
    pub(crate) async fn make_token_2022(
        chain: &MockChainClient,
        mint: &Pubkey,
        extensions: &[(u16, Vec<u8>)],
    ) {
        let mut account = chain.get_account(mint).await.unwrap().expect("mint");
        account.data = token_2022_mint(account.data[44], extensions);
        account.owner = mtx_kit::token::TOKEN_2022_PROGRAM_ID;
        chain.set_account(*mint, account);
    }

    #[tokio::test]
    async fn a_dlmm_pair_quotes_its_mints_transfer_fees() {
        let (chain, instrument) = dlmm_chain();
        let plain = Pool::read(&*chain, &instrument).await.expect("pool");
        // 1% on the base, capped well above the trade; 0.3% on the quote.
        make_token_2022(
            &chain,
            &plain.base.mint,
            &[transfer_fee_config(100, u64::MAX)],
        )
        .await;
        make_token_2022(
            &chain,
            &plain.quote.mint,
            &[transfer_fee_config(30, u64::MAX)],
        )
        .await;
        let pool = Pool::read(&*chain, &instrument).await.expect("pool");
        assert_eq!(
            pool.base.token_program,
            mtx_kit::token::TOKEN_2022_PROGRAM_ID
        );
        let observed = State::read(&*chain, &pool).await.expect("state");
        let State::MeteoraDlmm {
            pair,
            bins,
            slot,
            timestamp_s,
            transfers_x_to_y,
            ..
        } = &observed
        else {
            panic!("a DLMM state");
        };
        assert!(transfers_x_to_y.charges());
        let amount = 10u64.pow(u32::from(pool.base.asset.decimals)) / 1_000;
        let sell = observed
            .quote(&pool.address, Direction::BaseIn, Mode::ExactIn, amount)
            .expect("sell");
        let End::Dlmm(quote) = &sell.end else {
            panic!("a DLMM quote")
        };
        assert_eq!(quote.amount_in_received, amount - amount.div_ceil(100));
        assert_eq!(
            sell.amount_out,
            quote.amount_out_sent - (quote.amount_out_sent * 30).div_ceil(10_000)
        );
        let untaxed = dlmm::quote_exact_in(
            pair,
            bins,
            dlmm::Direction::XToY,
            quote.amount_in_received,
            &Transfers::default(),
            *slot,
            *timestamp_s,
        )
        .unwrap();
        assert_eq!(untaxed.amount_out, quote.amount_out_sent);
        // The other way, the quote's fee is on the input.
        let buy = observed
            .quote(&pool.address, Direction::QuoteIn, Mode::ExactIn, amount)
            .expect("buy");
        let End::Dlmm(quote) = &buy.end else {
            panic!("a DLMM quote")
        };
        assert_eq!(
            quote.amount_in_received,
            amount - (amount * 30).div_ceil(10_000)
        );
        // A transfer hook is refused when the state is read.
        let mut hook = vec![0u8; 64];
        hook[32..].copy_from_slice(&[7; 32]);
        make_token_2022(&chain, &pool.base.mint, &[(14, hook)]).await;
        let refused = State::read(&*chain, &pool).await.expect_err("a hook");
        assert!(refused.to_string().contains("hook"), "{refused}");
    }

    #[tokio::test]
    async fn a_pumpswap_pool_refuses_transfer_fee_and_hooked_mints() {
        let (chain, instrument) = pumpswap_chain();
        let plain = Pool::read(&*chain, &instrument).await.expect("pool");
        // A Token-2022 coin with only metadata trades as before.
        make_token_2022(&chain, &plain.base.mint, &[(18, vec![0; 64])]).await;
        let pool = Pool::read(&*chain, &instrument).await.expect("pool");
        State::read(&*chain, &pool)
            .await
            .expect("a metadata-only coin");
        make_token_2022(
            &chain,
            &pool.base.mint,
            &[transfer_fee_config(100, u64::MAX)],
        )
        .await;
        let refused = State::read(&*chain, &pool).await.expect_err("a fee coin");
        assert!(refused.to_string().contains("transfer fee"), "{refused}");
        make_token_2022(&chain, &pool.base.mint, &[(12, vec![0; 32])]).await;
        assert!(
            State::read(&*chain, &pool).await.is_err(),
            "a permanent delegate"
        );
    }

    /// Chains holding the kit's DAMM v2 pool fixtures, one per pool.
    pub(crate) fn damm_chains() -> Vec<(Arc<MockChainClient>, MarketRef)> {
        let path = format!(
            "{}/../kit/tests/fixtures/meteora-damm-v2-pools/accounts.json.gz",
            env!("CARGO_MANIFEST_DIR")
        );
        let mut json = String::new();
        flate2::read::GzDecoder::new(std::fs::File::open(path).expect("fixture"))
            .take(4_000_000)
            .read_to_string(&mut json)
            .expect("gzip");
        let fixtures: Vec<OwnedFixture> = serde_json::from_str(&json).expect("fixture");
        fixtures
            .into_iter()
            .map(|fixture| {
                let chain = MockChainClient::new();
                for (key, account) in &fixture.accounts {
                    let data = base64::engine::general_purpose::STANDARD
                        .decode(&account.data)
                        .expect("base64");
                    chain.set_account(
                        key.parse().expect("key"),
                        Account {
                            lamports: 1_000_000_000,
                            data,
                            owner: account.owner.parse().expect("owner"),
                            executable: false,
                            rent_epoch: 0,
                        },
                    );
                }
                // The bank the accounts were read from: the clock's slot.
                let clock = &fixture.accounts[&damm::read::CLOCK.to_string()];
                let clock = base64::engine::general_purpose::STANDARD
                    .decode(&clock.data)
                    .expect("base64");
                chain.set_slot(u64::from_le_bytes(clock[..8].try_into().expect("slot")));
                let instrument = MarketRef {
                    venue: "meteora".into(),
                    kind: MarketKind::Amm,
                    symbol: fixture.pool,
                };
                (Arc::new(chain), instrument)
            })
            .collect()
    }

    #[tokio::test]
    async fn a_damm_state_advances_through_its_own_quotes() {
        let mut advanced = 0;
        for (chain, instrument) in damm_chains() {
            let pool = Pool::read(&*chain, &instrument).await.expect("pool");
            let observed = State::read(&*chain, &pool).await.expect("state");
            let State::MeteoraDammV2 { snapshot } = &observed else {
                panic!("a DAMM v2 state");
            };
            let compounding = snapshot.pool().collect_fee() == damm::CollectFee::Compounding;
            let amount = 10u64.pow(u32::from(pool.base.asset.decimals)) / 100;
            let Ok(sell) = observed.quote(&pool.address, Direction::BaseIn, Mode::ExactIn, amount)
            else {
                continue;
            };
            let mut state = observed.clone();
            let result = state.advance(&sell);
            if compounding {
                assert!(result.is_err(), "a compounding pool isn't advanced");
                continue;
            }
            result.expect("advance");
            assert!(
                state.sqrt_price_x64() < observed.sqrt_price_x64(),
                "a sell lowers the price"
            );
            advanced += 1;
        }
        assert!(advanced > 0, "at least one fixture pool is concentrated");
    }

    pub(crate) const ORCA: (&str, Program) = ("orca-whirlpool-sol-usdc", Program::Whirlpool);
    pub(crate) const RAYDIUM: (&str, Program) = ("raydium-clmm-sol-usdc", Program::RaydiumClmm);

    #[tokio::test]
    async fn an_advanced_state_quotes_the_next_swap_where_the_last_one_left_it() {
        for (fixture, program) in [ORCA, RAYDIUM] {
            let (chain, instrument) = chain_of(fixture, program);
            let pool = Pool::read(&*chain, &instrument).await.expect("pool");
            let observed = State::read(&*chain, &pool).await.expect("state");
            let mut state = observed.clone();
            let sell = state
                .quote(
                    &pool.address,
                    Direction::BaseIn,
                    Mode::ExactIn,
                    100 * SOL_ATOMS,
                )
                .expect("a sell");
            state.advance(&sell).expect("advanced");
            assert!(
                state.mid(&pool) < observed.mid(&pool),
                "{fixture}: a sell lowers it"
            );
            // Two halves in a row fill as the whole does, give or take
            // rounding per swap.
            let mut halves = observed.clone();
            let mut out = 0;
            for _ in 0..2 {
                let half = halves
                    .quote(
                        &pool.address,
                        Direction::BaseIn,
                        Mode::ExactIn,
                        50 * SOL_ATOMS,
                    )
                    .expect("a half");
                out += half.amount_out;
                halves.advance(&half).expect("advanced");
            }
            assert!(
                out.abs_diff(sell.amount_out) <= 10,
                "{fixture}: {out} vs {}",
                sell.amount_out
            );
            assert!(halves.sqrt_price_x64().abs_diff(state.sqrt_price_x64()) < 1 << 40);
            // The observed state is untouched.
            assert_ne!(observed.sqrt_price_x64(), state.sqrt_price_x64());
        }
    }

    #[tokio::test]
    async fn a_pool_reads_as_sol_against_usdc() {
        for (fixture, program) in [ORCA, RAYDIUM] {
            let (_, market) = market_of(fixture, program).await;
            let pool = market.pool();
            assert_eq!(pool.program, program);
            assert_eq!(
                (pool.base.mint, pool.quote.mint),
                (WRAPPED_SOL_MINT, USDC_MINT)
            );
            assert_eq!(
                (pool.base.asset.decimals, pool.quote.asset.decimals),
                (9, 6)
            );
            assert_eq!(market.info(true).kind, InterfaceKind::Amm);
        }
        // A venue offers its own program's pools only.
        let (chain, mut instrument) = chain_of(ORCA.0, ORCA.1);
        instrument.venue = "raydium".into();
        let refused = Amm::connect("raydium", chain, &[instrument]).await;
        assert!(refused.err().unwrap().to_string().contains("owned by"));
    }

    #[tokio::test]
    async fn the_top_is_a_small_swap_each_way_fees_included() {
        for (fixture, program) in [ORCA, RAYDIUM] {
            let (_, market) = market_of(fixture, program).await;
            let (bid, ask) = market.top().await.expect("top");
            let (bid, ask) = (bid.expect("a bid"), ask.expect("an ask"));
            assert!((50.0..1_000.0).contains(&ask), "{fixture}: ask {ask}");
            // Both pools charge 4 bp each way: a spread of about 8 bp.
            let spread_bps = (bid / ask - 1.0) * 10_000.0;
            assert!(
                (7.0..9.0).contains(&spread_bps),
                "{fixture}: {spread_bps} bp"
            );
        }
    }

    fn sol_usdc() -> Pool {
        let token = |mint: Pubkey, decimals| Token {
            mint,
            token_program: TOKEN_PROGRAM_ID,
            vault: Pubkey::new_unique(),
            asset: Asset::new(mint.to_string(), "", decimals).unwrap(),
        };
        Pool {
            instrument: MarketRef {
                venue: "orca".into(),
                kind: MarketKind::Amm,
                symbol: whirlpool::SOL_USDC_POOL.to_string(),
            },
            address: whirlpool::SOL_USDC_POOL,
            program: Program::Whirlpool,
            base: token(WRAPPED_SOL_MINT, 9),
            quote: token(USDC_MINT, 6),
        }
    }

    #[test]
    fn a_limit_is_the_threshold_rounded_against_the_trader() {
        let pool = sol_usdc();
        let order =
            |side, amount, unit, limit| SwapOrder::from_swap(&pool, side, amount, unit, limit);
        let cases = [
            // Sell 1.5 SOL for at least 1.5 x 150.25 USDC.
            (
                Side::Ask,
                1.5,
                AmountUnit::Base,
                150.25,
                Direction::BaseIn,
                Mode::ExactIn,
                1_500_000_000,
                225_375_000,
            ),
            // Buy 2 SOL for at most 2 x 150.1 USDC.
            (
                Side::Bid,
                2.0,
                AmountUnit::Base,
                150.1,
                Direction::QuoteIn,
                Mode::ExactOut,
                2 * SOL_ATOMS,
                300_200_000,
            ),
            // Pay 100 USDC for at least 100 / 150 SOL, rounded up.
            (
                Side::Bid,
                100.0,
                AmountUnit::Quote,
                150.0,
                Direction::QuoteIn,
                Mode::ExactIn,
                100 * USDC_ATOMS,
                666_666_667,
            ),
            // Get 100 USDC for at most 100 / 150 SOL, rounded down.
            (
                Side::Ask,
                100.0,
                AmountUnit::Quote,
                150.0,
                Direction::BaseIn,
                Mode::ExactOut,
                100 * USDC_ATOMS,
                666_666_666,
            ),
            // A sell at any price.
            (
                Side::Ask,
                1.0,
                AmountUnit::Base,
                0.0,
                Direction::BaseIn,
                Mode::ExactIn,
                SOL_ATOMS,
                0,
            ),
            (
                Side::Ask,
                1.0,
                AmountUnit::Quote,
                0.0,
                Direction::BaseIn,
                Mode::ExactOut,
                USDC_ATOMS,
                u64::MAX,
            ),
            // An amount rounds down to whole atoms.
            (
                Side::Ask,
                1.234_567_890_9,
                AmountUnit::Base,
                1.0,
                Direction::BaseIn,
                Mode::ExactIn,
                1_234_567_890,
                1_234_568,
            ),
        ];
        for (side, amount, unit, limit, direction, mode, atoms, threshold) in cases {
            assert_eq!(
                order(side, amount, unit, limit),
                Ok(SwapOrder {
                    direction,
                    mode,
                    amount: atoms,
                    other_amount_threshold: threshold
                }),
                "{side:?} {amount} {unit:?} at {limit}"
            );
        }
        for (side, amount, limit, refusal) in [
            (Side::Bid, 1.0, 0.0, "positive limit"),
            (Side::Bid, 1.0, f64::NAN, "not a price"),
            (Side::Ask, 1.0, -1.0, "not a price"),
            (Side::Ask, f64::NAN, 1.0, "atoms"),
            (Side::Ask, -1.0, 1.0, "atoms"),
            (Side::Ask, 1e-10, 1.0, "atoms"),
            (Side::Ask, 1e30, 1.0, "atoms"),
            // 1 atom of SOL for at most 10^-12 USDC per SOL: nothing.
            (Side::Bid, 1e-9, 1e-12, "pay nothing"),
        ] {
            let error = order(side, amount, AmountUnit::Base, limit).unwrap_err();
            assert!(error.contains(refusal), "{amount} at {limit}: {error}");
        }
    }

    fn planned(action: Action) -> Planned {
        Planned {
            line: 0,
            venue: None,
            client_id: None,
            action,
            reduce_only: false,
            expires_slot: None,
            tx: None,
        }
    }

    fn sell(amount: f64, limit: f64) -> Planned {
        planned(Action::Pool(mtx_kit::PoolAction::Swap {
            side: Side::Ask,
            amount,
            unit: AmountUnit::Base,
            limit,
        }))
    }

    /// The `swap_v2` data both programs share: discriminator, amount,
    /// threshold.
    fn amount_and_threshold(swap: &Instruction) -> (u64, u64) {
        let word = |at: usize| u64::from_le_bytes(swap.data[at..at + 8].try_into().unwrap());
        (word(8), word(16))
    }

    #[tokio::test]
    async fn a_seat_builds_the_swap_the_quote_and_the_limit_say() {
        for (fixture, program) in [ORCA, RAYDIUM] {
            let (chain, market) = market_of(fixture, program).await;
            let (_, ask) = market.top().await.unwrap();
            let ask = ask.unwrap();
            let seat = PoolSeat::new(market.pool().clone(), chain.clone(), Keypair::new());
            assert!(seat.executes(&sell(1.0, 0.0).action));
            assert!(
                !seat.executes(&Action::Lending(mtx_kit::LendingAction::Deposit {
                    amount: None
                }))
            );

            let limit = (ask * 0.99 * 100.0).floor() / 100.0;
            let built = seat.instructions(&sell(2.0, limit)).await.expect("built");
            assert_eq!(
                built.instructions.len(),
                3,
                "{fixture}: two token accounts, the swap"
            );
            assert_eq!(built.compute_unit_limit, program.compute_unit_limit());
            let swap = &built.instructions[2];
            assert_eq!(swap.program_id, program.id());
            let order =
                SwapOrder::from_swap(market.pool(), Side::Ask, 2.0, AmountUnit::Base, limit)
                    .unwrap();
            assert_eq!(
                amount_and_threshold(swap),
                (2 * SOL_ATOMS, order.other_amount_threshold)
            );
            let state = market.state().await.unwrap();
            let quoted = state
                .quote(
                    &market.pool().address,
                    Direction::BaseIn,
                    Mode::ExactIn,
                    2 * SOL_ATOMS,
                )
                .unwrap();
            assert!(quoted.amount_out >= order.other_amount_threshold);
            for array in &quoted.tick_arrays {
                assert!(
                    swap.accounts
                        .iter()
                        .any(|a| a.pubkey == *array && a.is_writable)
                );
            }

            // A limit the pool can't meet isn't sent.
            let refused = seat.send(&sell(2.0, ask * 1.01)).await;
            assert!(!refused.sent);
            assert!(
                refused.state.reason().unwrap().contains("past the limit"),
                "{refused:?}"
            );
            assert!(chain.sent().is_empty());

            // One it can is simulated, then sent, as one transaction.
            let sent = seat.send(&sell(2.0, limit)).await;
            assert!(sent.sent, "{sent:?}");
            assert!(
                matches!(sent.state, SendState::Submitted(_)),
                "no receipt yet"
            );
            assert_eq!(chain.simulated().len(), 1);
            assert_eq!(chain.sent().len(), 1);
            let tx = &chain.sent()[0];
            assert_eq!(
                tx.message.instructions().len(),
                3,
                "v1: the compute budget is the config's"
            );
        }
    }

    /// A swap to a price stops where the price is, whatever its cap: down
    /// selling base, up buying it; and a
    /// pooled seat reports its send as landed, with its signature, for the
    /// desk to follow.
    #[tokio::test]
    async fn a_swap_to_a_price_stops_there_and_a_pooled_seat_reports_its_signature() {
        for (fixture, program) in [ORCA, RAYDIUM] {
            let (chain, market) = market_of(fixture, program).await;
            let state = market.state().await.unwrap();
            let pool = market.pool();
            let (bid, ask) = state.top(pool);
            let mid = (bid.unwrap() + ask.unwrap()) / 2.0;
            let (down, limit) = state
                .quote_to_price(pool, mid * 0.999, 100_000 * 1_000_000_000)
                .unwrap()
                .expect("a move down");
            assert_eq!(down.direction, Direction::BaseIn);
            assert!(limit < state.sqrt_price_x64());
            let (capped, _) = state
                .quote_to_price(pool, mid * 0.999, 200_000 * 1_000_000_000)
                .unwrap()
                .unwrap();
            assert_eq!(
                capped.amount_in, down.amount_in,
                "the limit binds, not the cap"
            );
            let (up, _) = state
                .quote_to_price(pool, mid * 1.001, 100_000_000 * USDC_ATOMS)
                .unwrap()
                .unwrap();
            assert_eq!(up.direction, Direction::QuoteIn);
            assert!(state.quote_to_price(pool, -1.0, SOL_ATOMS).is_err());

            let signer = Keypair::new();
            let seat = PoolSeat::new(pool.clone(), chain.clone(), signer.insecure_clone());
            let swap = seat.swap_to_price(&state, &down, limit).unwrap();
            assert!(!swap.is_empty());
            let pooled = PoolSeat::new(pool.clone(), chain.clone(), signer).pooled(true);
            let sent = pooled.send(&sell(1.0, mid * 0.9)).await;
            assert!(
                matches!(&sent.state, SendState::Submitted(signature) if !signature.is_empty()),
                "{:?}",
                sent.state
            );
            assert!(sent.sent);
        }
    }

    #[tokio::test]
    async fn a_reading_seat_quotes_on_its_reads_not_on_its_sends() {
        let (reads, market) = market_of(ORCA.0, ORCA.1).await;
        // The chain its sends go through holds none of the pool's state: a
        // seat that quoted there couldn't quote at all.
        let sends: Arc<dyn ChainClient> = Arc::new(MockChainClient::new());
        let blind = PoolSeat::new(market.pool().clone(), sends.clone(), Keypair::new());
        assert!(blind.top().await.is_err());
        let seat = PoolSeat::new(market.pool().clone(), sends, Keypair::new()).reading(reads);
        let (bid, ask) = seat.top().await.expect("the reads hold the pool");
        assert!(bid.is_some_and(|bid| bid > 0.0) && ask.is_some_and(|ask| ask > 0.0));
    }

    #[tokio::test]
    async fn a_seat_refuses_what_a_pool_doesnt_do() {
        let (chain, market) = market_of(ORCA.0, ORCA.1).await;
        let seat = PoolSeat::new(market.pool().clone(), chain.clone(), Keypair::new());
        let deposit = seat
            .send(&planned(Action::Lending(mtx_kit::LendingAction::Deposit {
                amount: Some(1.0),
            })))
            .await;
        assert!(deposit.state.reason().unwrap().contains("swaps only"));
        // More than three tick arrays away: the program would refuse it too.
        let huge = seat.send(&sell(10_000_000.0, 0.0)).await;
        assert!(!huge.sent, "{huge:?}");
        assert!(chain.simulated().is_empty());
    }

    fn summary(
        pool: &Pool,
        payer: Pubkey,
        base: (u64, u64),
        quote: (u64, u64),
    ) -> TransactionSummary {
        let change = |token: &Token, (pre_amount, post_amount)| TokenBalanceChange {
            account: token.vault,
            mint: token.mint,
            owner: Some(pool.address),
            pre_amount,
            post_amount,
        };
        TransactionSummary {
            signature: Signature::from([7u8; 64]),
            slot: 42,
            block_time: None,
            fee_lamports: 5_000,
            error: None,
            logs: Vec::new(),
            account_keys: vec![payer, pool.address],
            pre_balances: Vec::new(),
            post_balances: Vec::new(),
            token_balance_changes: vec![change(&pool.base, base), change(&pool.quote, quote)],
            inner_instructions: Vec::new(),
        }
    }

    #[test]
    fn a_fill_is_what_the_vaults_recorded() {
        let pool = sol_usdc();
        let payer = Pubkey::new_unique();
        // 2 SOL in, 300.5 USDC out: the payer sold at 150.25.
        let sold = fill_in(
            &pool,
            &summary(
                &pool,
                payer,
                (10 * SOL_ATOMS, 12 * SOL_ATOMS),
                (1_000 * USDC_ATOMS, 699_500_000),
            ),
            42 << 64,
        )
        .expect("a swap");
        assert_eq!(sold.taker_side, CoreSide::Sell);
        assert_eq!((sold.taker, sold.maker), (payer, pool.address));
        assert_eq!(sold.quantity, Decimal::from(2));
        assert_eq!(sold.price, Decimal::from_str("150.25").unwrap());
        assert_eq!(sold.worst_price, sold.price);
        assert_eq!(sold.slot, 42);
        let bought = fill_in(
            &pool,
            &summary(
                &pool,
                payer,
                (12 * SOL_ATOMS, 11 * SOL_ATOMS),
                (0, 151 * USDC_ATOMS),
            ),
            (42 << 64) | 1,
        )
        .expect("a swap");
        assert_eq!(
            (bought.taker_side, bought.price),
            (CoreSide::Buy, Decimal::from(151))
        );

        // Liquidity in both vaults, nothing moved, or a failed transaction:
        // no swap.
        let both = summary(&pool, payer, (0, SOL_ATOMS), (0, USDC_ATOMS));
        assert_eq!(fill_in(&pool, &both, 42 << 64), None);
        let still = summary(&pool, payer, (SOL_ATOMS, SOL_ATOMS), (0, USDC_ATOMS));
        assert_eq!(fill_in(&pool, &still, 42 << 64), None);
        let mut failed = summary(&pool, payer, (0, SOL_ATOMS), (USDC_ATOMS, 0));
        failed.error = Some(solana_transaction::TransactionError::AccountInUse);
        assert_eq!(fill_in(&pool, &failed, 42 << 64), None);
    }

    #[tokio::test]
    async fn fills_come_from_the_pools_transactions_in_block_order() {
        let (chain, market) = market_of(ORCA.0, ORCA.1).await;
        let owner = Pubkey::new_unique();
        let pool = market.pool().clone();
        // Two swaps in slot 10, a sell then a buy; the buy's signature
        // sorts first, so only the listing can order them.
        for (signature, base, quote) in [
            (9u8, (0, SOL_ATOMS), (150 * USDC_ATOMS, 0)),
            (1u8, (SOL_ATOMS, 0), (0, 151 * USDC_ATOMS)),
        ] {
            let mut landed = summary(&pool, owner, base, quote);
            landed.slot = 10;
            landed.signature = Signature::from([signature; 64]);
            chain.record_transaction(landed, &[pool.address]);
        }
        let fills = market.fills(5, &owner).await.unwrap();
        let sides: Vec<Option<CoreSide>> =
            fills.iter().map(|(fill, ids)| fill.side_for(ids)).collect();
        assert_eq!(sides, [Some(CoreSide::Sell), Some(CoreSide::Buy)]);
        assert_eq!(
            fills.iter().map(|(f, _)| f.sequence).collect::<Vec<_>>(),
            [10 << 64, (10 << 64) | 1]
        );
        assert_eq!(fills[0].0.instrument.0, pool.instrument.to_string());
        assert!(market.fills(10, &owner).await.unwrap().is_empty());
    }
}

#[cfg(test)]
mod prefetch_tests {
    use super::{tests::*, *};

    /// The keys `pool`'s state reads now, from `chain`.
    async fn assembled_keys(
        chain: &mtx_kit::chain::mock::MockChainClient,
        pool: &Pool,
    ) -> Vec<Pubkey> {
        let mut known: std::collections::HashMap<Pubkey, Option<Vec<u8>>> = Default::default();
        let mut keys = Vec::new();
        for _ in 0..=ASSEMBLY_ROUNDS_MAX + 1 {
            let lookup = |key: &Pubkey| match known.get(key) {
                None => Lookup::Unread,
                Some(None) => Lookup::Absent,
                Some(Some(data)) => Lookup::Data(data.as_slice()),
            };
            match State::assemble(pool, 1_795_000_000, &lookup).expect("assembles") {
                Assembly::Ready(_) => return keys,
                Assembly::Needs(needed) => {
                    for key in Needed::keys(&needed) {
                        let data = chain.get_account(&key).await.unwrap().map(|a| a.data);
                        known.insert(key, data);
                        keys.push(key);
                    }
                }
            }
        }
        panic!("assembled within its rounds");
    }

    #[tokio::test]
    async fn each_venue_prefetches_the_arrays_past_its_range_and_nothing_it_reads() {
        let cases = [
            (chain_of(ORCA.0, ORCA.1), 2),
            (dlmm_chain(), 2),
            (pumpswap_chain(), 0),
        ];
        for ((chain, instrument), expected) in cases {
            let pool = Pool::read(&*chain, &instrument).await.expect("pool");
            let data = chain
                .get_account(&pool.address)
                .await
                .unwrap()
                .unwrap()
                .data;
            let account = |key: &Pubkey| {
                if *key == pool.address {
                    Lookup::Data(data.as_slice())
                } else {
                    Lookup::Unread
                }
            };
            let prefetch = prefetch_keys(&pool, &account);
            assert_eq!(prefetch.len(), expected, "{instrument}");
            let reads = assembled_keys(&chain, &pool).await;
            assert!(
                prefetch
                    .iter()
                    .all(|key| !reads.contains(key) && *key != pool.address),
                "{instrument}: only what it doesn't read now"
            );
        }
        // A Whirlpool's are the arrays one span past each end of its range.
        let (chain, instrument) = chain_of(ORCA.0, ORCA.1);
        let pool = Pool::read(&*chain, &instrument).await.unwrap();
        let data = chain
            .get_account(&pool.address)
            .await
            .unwrap()
            .unwrap()
            .data;
        let decoded = whirlpool::Whirlpool::decode(&data).unwrap();
        let span = decoded.ticks_in_array();
        let down = whirlpool::tick_array_addresses(
            &pool.address,
            &decoded,
            whirlpool::SwapDirection::AToB,
        );
        let expected_down =
            whirlpool::ix::tick_array_address(&pool.address, down.last().unwrap().0 - span);
        let account = |key: &Pubkey| {
            if *key == pool.address {
                Lookup::Data(data.as_slice())
            } else {
                Lookup::Unread
            }
        };
        assert!(prefetch_keys(&pool, &account).contains(&expected_down));
        // An unknown pool account prefetches nothing.
        assert!(prefetch_keys(&pool, &|_| Lookup::Unread).is_empty());
    }
}
