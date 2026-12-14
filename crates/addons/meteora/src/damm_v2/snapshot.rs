use mtx_addon_kit::solana::token::{
    self, Extension, Mint, TokenAccountInfo, TransferFeeConfig, Transfers,
};
use solana_instruction::Instruction;
use solana_pubkey::Pubkey;

use super::{Direction, Error, Pool, Quote, TOKEN_DATA_BYTES_MAX, fee, ix, quote_exact_in};

/// Borrowed account data from one bank/RPC context. No hot-path RPC calls.
#[derive(Clone, Copy)]
pub struct AccountView<'a> {
    pub address: Pubkey,
    pub owner: Pubkey,
    pub data: &'a [u8],
    pub slot: u64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Observation {
    pub slot: u64,
    /// Which of a mint's two transfer fees is in force.
    pub epoch: u64,
    pub timestamp_s: u64,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub(crate) address: Pubkey,
    pub(crate) pool: Pool,
    pub(crate) programs: [Pubkey; 2],
    pub(crate) vault_balances: [u64; 2],
    pub(crate) observed: Observation,
    immutable_mints: bool,
    /// Each mint's Token-2022 transfer fees, A then B.
    transfer_fees: [Option<TransferFeeConfig>; 2],
}

/// An exact-in swap as the trader sees it: the program swaps what arrives
/// after the input's transfer fee and checks the minimum output against
/// what the trader receives after the output's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Swap {
    /// What the trader sends.
    pub amount_in: u64,
    /// What the trader receives.
    pub amount_out: u64,
    /// The pool's side: [`Quote::amount_in`] is what arrives, and
    /// [`Quote::amount_out`] what leaves the vault.
    pub quote: Quote,
}
/// All limits are supplied by the operator; there is no default spending authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Require both mint and freeze authorities revoked on both assets.
    pub require_immutable_mints: bool,
    pub input_max: u64,
    pub output_min: u64,
    pub fee_numerator_max: u64,
    pub slippage_bps_max: u16,
    pub age_slots_max: u64,
    pub age_seconds_max: u64,
}
/// A plan is bound to its snapshot, wallet, direction and quantities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    snapshot: Snapshot,
    wallet: Pubkey,
    direction: Direction,
    swap: Swap,
    limits: Limits,
    minimum: u64,
}
impl Snapshot {
    pub fn validate(
        pool: AccountView<'_>,
        mints: [AccountView<'_>; 2],
        vaults: [AccountView<'_>; 2],
        observed: Observation,
    ) -> Result<Self, Error> {
        if observed.slot == 0
            || observed.timestamp_s == 0
            || (observed.slot < pool.slot || observed.slot.saturating_sub(pool.slot) > 1)
        {
            return Err(Error::Observation);
        }
        let decoded = Pool::decode(&pool.owner, pool.data)?;
        let mut programs = [Pubkey::default(); 2];
        let mut balances = [0; 2];
        let mut immutable_mints = true;
        let mut transfer_fees = [None; 2];
        for index in 0..2 {
            if mints[index].slot != pool.slot || vaults[index].slot != pool.slot {
                return Err(Error::Observation);
            }
            if mints[index].address != decoded.mints[index]
                || vaults[index].address != decoded.vaults[index]
            {
                return Err(Error::Account);
            }
            let (immutable, transfer_fee) = validate_mint(mints[index])?;
            immutable_mints &= immutable;
            transfer_fees[index] = transfer_fee;
            let expected = if decoded.token_flags[index] == 0 {
                token::TOKEN_PROGRAM_ID
            } else {
                token::TOKEN_2022_PROGRAM_ID
            };
            if mints[index].owner != expected || vaults[index].owner != expected {
                return Err(Error::Account);
            }
            let vault =
                validate_token_account(vaults[index], &decoded.mints[index], &ix::authority())?;
            programs[index] = expected;
            balances[index] = vault.amount;
        }
        // A bank may carry the next execution slot in Clock, including Surfpool.
        assert!(observed.slot >= pool.slot && observed.slot - pool.slot <= 1);
        assert!(programs.iter().all(token::is_token_program));
        Ok(Self {
            address: pool.address,
            pool: decoded,
            programs,
            vault_balances: balances,
            observed,
            immutable_mints,
            transfer_fees,
        })
    }
    /// The transfer fees a swap `direction` pays at `epoch`.
    pub fn transfers(&self, direction: Direction, epoch: u64) -> Transfers {
        let [a, b] = self
            .transfer_fees
            .map(|config| config.map(|config| *config.at(epoch)));
        match direction {
            Direction::AToB => Transfers {
                input: a,
                output: b,
            },
            Direction::BToA => Transfers {
                input: b,
                output: a,
            },
        }
    }
    /// The exact-in swap of `amount` the trader sends, at `now`.
    pub fn swap_exact_in(
        &self,
        direction: Direction,
        amount: u64,
        now: Observation,
    ) -> Result<Swap, Error> {
        let transfers = self.transfers(direction, now.epoch);
        let arriving = transfers.input_received(amount);
        if arriving == 0 {
            return Err(Error::Limit);
        }
        let quote = quote_exact_in(&self.pool, direction, arriving, now.slot, now.timestamp_s)?;
        assert_eq!(
            quote.amount_in, arriving,
            "an exact-in quote spends all of it"
        );
        Ok(Swap {
            amount_in: amount,
            amount_out: transfers.output_received(quote.amount_out),
            quote,
        })
    }
    /// The exact-out quote of `amount_out`, refused where a transfer fee
    /// applies: the program's exact-out path is quoted only without one.
    pub fn quote_exact_out(
        &self,
        direction: Direction,
        amount_out: u64,
        now: Observation,
    ) -> Result<Quote, Error> {
        if self.transfers(direction, now.epoch).charges() {
            return Err(Error::Unsupported);
        }
        super::quote_exact_out(&self.pool, direction, amount_out, now.slot, now.timestamp_s)
    }
    /// This snapshot once `quote` has executed on it ([`super::advance`]):
    /// for predicting the next swap in the same block, never for a plan.
    pub fn advance(&mut self, direction: Direction, quote: &Quote) -> Result<(), Error> {
        super::advance(&mut self.pool, direction, quote)
    }
    pub fn pool(&self) -> &Pool {
        &self.pool
    }
    pub fn observation(&self) -> Observation {
        self.observed
    }
    /// Pending reservations must already be removed from `available_input` by
    /// the shared authority. This local check does not replace mandate admission.
    pub fn plan(
        &self,
        wallet: Pubkey,
        direction: Direction,
        amount: u64,
        available_input: u64,
        limits: Limits,
        now: Observation,
    ) -> Result<Plan, Error> {
        self.fresh(limits, now)?;
        if limits.require_immutable_mints && !self.immutable_mints {
            return Err(Error::Unsupported);
        }
        if amount == 0
            || amount > available_input
            || amount > limits.input_max
            || limits.output_min == 0
            || limits.slippage_bps_max >= 10_000
            || limits.fee_numerator_max >= fee::DENOMINATOR
        {
            return Err(Error::Limit);
        }
        let swap = self.swap_exact_in(direction, amount, now)?;
        let quote = swap.quote;
        if quote.fee_numerator > limits.fee_numerator_max {
            return Err(Error::Limit);
        }
        // Conservatively require room for the gross output, including fees.
        let gross = if quote.fee_on_input {
            quote.amount_out
        } else {
            quote
                .amount_out
                .checked_add(quote.trading_fee)
                .ok_or(Error::Arithmetic)?
        };
        if gross > self.vault_balances[direction.output_index()]
            || gross > self.pool.reserves[direction.output_index()]
        {
            return Err(Error::Liquidity);
        }
        // The program compares the minimum with what the trader receives.
        let tolerated = u64::try_from(
            u128::from(swap.amount_out) * u128::from(10_000 - limits.slippage_bps_max) / 10_000,
        )
        .map_err(|_| Error::Arithmetic)?;
        let minimum = tolerated.max(limits.output_min);
        if minimum == 0 || minimum > swap.amount_out {
            return Err(Error::Limit);
        }
        assert!(minimum <= swap.amount_out);
        assert!(swap.amount_out <= quote.amount_out);
        assert!(amount <= limits.input_max);
        Ok(Plan {
            snapshot: self.clone(),
            wallet,
            direction,
            swap,
            limits,
            minimum,
        })
    }
    fn fresh(&self, limits: Limits, now: Observation) -> Result<(), Error> {
        let slots = now
            .slot
            .checked_sub(self.observed.slot)
            .ok_or(Error::Observation)?;
        let seconds = now
            .timestamp_s
            .checked_sub(self.observed.timestamp_s)
            .ok_or(Error::Observation)?;
        if slots > limits.age_slots_max || seconds > limits.age_seconds_max {
            return Err(Error::Observation);
        }
        Ok(())
    }
}
impl Plan {
    pub fn swap(&self) -> Swap {
        self.swap
    }
    pub fn quote(&self) -> Quote {
        self.swap.quote
    }
    pub fn minimum_output(&self) -> u64 {
        self.minimum
    }
    /// Requote from the latest coherent snapshot immediately before signing.
    /// An adverse move is refused rather than silently lowering the threshold.
    pub fn instruction(
        &self,
        current: &Snapshot,
        now: Observation,
        available_input: u64,
    ) -> Result<Instruction, Error> {
        if current.address != self.snapshot.address
            || current.pool.mints != self.snapshot.pool.mints
            || current.pool.vaults != self.snapshot.pool.vaults
            || current.programs != self.snapshot.programs
            || current.observed.slot < self.snapshot.observed.slot
            || current.observed.timestamp_s < self.snapshot.observed.timestamp_s
        {
            return Err(Error::Account);
        }
        self.snapshot.fresh(self.limits, now)?;
        let limits = Limits {
            output_min: self.minimum,
            ..self.limits
        };
        current.plan(
            self.wallet,
            self.direction,
            self.swap.amount_in,
            available_input,
            limits,
            now,
        )?;
        Ok(ix::swap(
            current,
            self.wallet,
            self.direction,
            self.swap.amount_in,
            self.minimum,
        ))
    }
}
/// Whether a mint's authorities are revoked, and its transfer fees. Mints
/// whose extensions a swap can't honour are refused
/// ([`Mint::swap_refusal`]), as is any extension not known to leave a
/// transfer alone.
fn validate_mint(account: AccountView<'_>) -> Result<(bool, Option<TransferFeeConfig>), Error> {
    if account.data.len() > TOKEN_DATA_BYTES_MAX {
        return Err(Error::Account);
    }
    let mint = Mint::decode(&account.owner, account.data).map_err(|_| Error::Account)?;
    // Decode COption tags exactly; the caller decides whether authorities are acceptable.
    let tag =
        |at: usize| u32::from_le_bytes(account.data[at..at + 4].try_into().expect("mint tag"));
    if tag(0) > 1 || tag(46) > 1 {
        return Err(Error::Account);
    }
    let immutable = tag(0) == 0 && tag(46) == 0;
    if account.owner == token::TOKEN_PROGRAM_ID && account.data.len() != token::MINT_LEN {
        return Err(Error::Account);
    }
    if mint.swap_refusal().is_some() {
        return Err(Error::Unsupported);
    }
    if mint.extensions.iter().any(|extension| {
        !matches!(
            extension,
            Extension::MetadataPointer | Extension::TokenMetadata | Extension::TransferFeeConfig
        )
    }) {
        return Err(Error::Unsupported);
    }
    Ok((immutable, mint.transfer_fee))
}
fn validate_token_account(
    account: AccountView<'_>,
    mint: &Pubkey,
    owner: &Pubkey,
) -> Result<TokenAccountInfo, Error> {
    if account.data.len() > TOKEN_DATA_BYTES_MAX {
        return Err(Error::Account);
    }
    let token =
        TokenAccountInfo::decode(&account.owner, account.data).map_err(|_| Error::Account)?;
    if &token.mint != mint
        || &token.owner != owner
        || token.frozen
        || account.data[108] != 1
        || token
            .extensions
            .iter()
            // A fee mint's accounts hold the fees withheld from them.
            .any(|e| !matches!(e, Extension::ImmutableOwner | Extension::TransferFeeAmount))
    {
        return Err(Error::Unsupported);
    }
    if account.owner == token::TOKEN_PROGRAM_ID && account.data.len() != token::ACCOUNT_LEN {
        return Err(Error::Account);
    }
    Ok(token)
}

/// An exact-output quote locks the received quantity and caps actual source spend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExactOutputPlan {
    snapshot: Snapshot,
    wallet: Pubkey,
    direction: Direction,
    quote: Quote,
    maximum_input: u64,
    limits: Limits,
}

impl Snapshot {
    pub fn plan_exact_out(
        &self,
        wallet: Pubkey,
        direction: Direction,
        amount_out: u64,
        available_input: u64,
        limits: Limits,
        now: Observation,
    ) -> Result<ExactOutputPlan, Error> {
        self.fresh(limits, now)?;
        if limits.require_immutable_mints && !self.immutable_mints {
            return Err(Error::Unsupported);
        }
        if amount_out == 0
            || amount_out < limits.output_min
            || limits.output_min == 0
            || limits.slippage_bps_max >= 10_000
            || limits.fee_numerator_max >= fee::DENOMINATOR
        {
            return Err(Error::Limit);
        }
        let quote = self.quote_exact_out(direction, amount_out, now)?;
        let tolerated = u64::try_from(
            (u128::from(quote.amount_in) * u128::from(10_000 + limits.slippage_bps_max))
                .div_ceil(10_000),
        )
        .map_err(|_| Error::Arithmetic)?;
        let maximum_input = tolerated.min(limits.input_max);
        if quote.fee_numerator > limits.fee_numerator_max
            || quote.amount_in > maximum_input
            || maximum_input > available_input
        {
            return Err(Error::Limit);
        }
        let gross = if quote.fee_on_input {
            amount_out
        } else {
            amount_out
                .checked_add(quote.trading_fee)
                .ok_or(Error::Arithmetic)?
        };
        if gross > self.vault_balances[direction.output_index()]
            || gross > self.pool.reserves[direction.output_index()]
        {
            return Err(Error::Liquidity);
        }
        assert!(quote.amount_in <= maximum_input);
        Ok(ExactOutputPlan {
            snapshot: self.clone(),
            wallet,
            direction,
            quote,
            maximum_input,
            limits,
        })
    }
}

impl ExactOutputPlan {
    pub fn quote(&self) -> Quote {
        self.quote
    }
    pub fn maximum_input(&self) -> u64 {
        self.maximum_input
    }
    pub fn instruction(
        &self,
        current: &Snapshot,
        now: Observation,
        available_input: u64,
    ) -> Result<Instruction, Error> {
        if current.address != self.snapshot.address
            || current.pool.mints != self.snapshot.pool.mints
            || current.pool.vaults != self.snapshot.pool.vaults
            || current.programs != self.snapshot.programs
            || current.observed.slot < self.snapshot.observed.slot
            || current.observed.timestamp_s < self.snapshot.observed.timestamp_s
        {
            return Err(Error::Account);
        }
        self.snapshot.fresh(self.limits, now)?;
        current.plan_exact_out(
            self.wallet,
            self.direction,
            self.quote.amount_out,
            available_input,
            Limits {
                input_max: self.maximum_input,
                ..self.limits
            },
            now,
        )?;
        Ok(ix::swap_mode(
            current,
            self.wallet,
            self.direction,
            self.quote.amount_out,
            self.maximum_input,
            ix::Mode::ExactOut,
        ))
    }
}
