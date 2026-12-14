use mtx_addon_kit::solana::token::{Mint, TOKEN_PROGRAM_ID, TokenAccountInfo};
use solana_pubkey::Pubkey;

use super::{
    BISONFI_MARKET_TICK, BISONFI_TICK_PROGRAM, CLOCK, Error, Market, Publication, SYSVAR_PROGRAM,
    Venue, market::word,
};

/// Borrowed accounts from one bank. Publishers must retain the RPC context slot.
#[derive(Clone, Copy)]
pub struct AccountView<'a> {
    pub address: Pubkey,
    pub owner: Pubkey,
    pub data: &'a [u8],
    pub slot: u64,
    pub executable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Clock {
    pub slot: u64,
    pub timestamp_s: u64,
}

/// Screening is a reason to skip simulation, never permission to submit a swap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screening {
    NeedsExactSimulation,
    StaleObservation,
    FuturePublication,
    StalePublication,
    Halted,
    EmptyVault,
    TickMismatch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    address: Pubkey,
    market: Market,
    bank_slot: u64,
    clock: Clock,
    vault_balances: [u64; 2],
    decimals: [u8; 2],
    tick: Option<(u64, u64)>,
}

impl Snapshot {
    pub fn validate(
        market: AccountView<'_>,
        mints: [AccountView<'_>; 2],
        vaults: [AccountView<'_>; 2],
        clock: AccountView<'_>,
        tick: Option<AccountView<'_>>,
    ) -> Result<Self, Error> {
        if market.executable || market.address == Pubkey::default() {
            return Err(Error::Market);
        }
        let decoded = Market::decode(&market.owner, market.data)?;
        let observed = read_clock(clock, market.slot)?;
        let mut decimals = [0; 2];
        let mut balances = [0; 2];
        for index in 0..2 {
            if mints[index].slot != market.slot || vaults[index].slot != market.slot {
                return Err(Error::Context);
            }
            if mints[index].address != decoded.mints[index]
                || vaults[index].address != decoded.vaults[index]
                || market.address == decoded.mints[index]
                || market.address == decoded.vaults[index]
            {
                return Err(Error::Identity);
            }
            decimals[index] = read_mint(mints[index])?;
            balances[index] = read_vault(vaults[index], decoded.mints[index], market.address)?;
        }
        let tick = match (decoded.venue, tick) {
            (Venue::BisonFi, Some(value)) => Some(read_tick(value, market.slot)?),
            (Venue::HumidiFi, None) => None,
            (Venue::BisonFi, None) | (Venue::HumidiFi, Some(_)) => return Err(Error::Tick),
        };
        assert!(observed.slot >= market.slot && observed.slot - market.slot <= 1);
        assert_eq!(tick.is_some(), decoded.venue == Venue::BisonFi);
        Ok(Self {
            address: market.address,
            market: decoded,
            bank_slot: market.slot,
            clock: observed,
            vault_balances: balances,
            decimals,
            tick,
        })
    }

    pub fn address(&self) -> Pubkey {
        self.address
    }
    pub fn market(&self) -> &Market {
        &self.market
    }
    pub fn bank_slot(&self) -> u64 {
        self.bank_slot
    }
    pub fn clock(&self) -> Clock {
        self.clock
    }
    pub fn vault_balances(&self) -> [u64; 2] {
        self.vault_balances
    }
    pub fn decimals(&self) -> [u8; 2] {
        self.decimals
    }

    /// Conservative two-sided market intake. A funded market still needs an exact
    /// transaction simulation with its real router, program and auxiliary state.
    /// The caller supplies a bank-age bound; the venue's publication limit cannot
    /// enlarge it. Zero permits only the current bank.
    pub fn screen(&self, current_slot: u64, age_slots_max: u64) -> Screening {
        let Some(age) = current_slot.checked_sub(self.bank_slot) else {
            return Screening::StaleObservation;
        };
        if age > age_slots_max {
            return Screening::StaleObservation;
        }
        let slot = current_slot.max(self.clock.slot);
        let Some(age) = slot.checked_sub(self.market.publication_slot) else {
            return Screening::FuturePublication;
        };
        if self.market.publication_slot == 0 || age > self.market.age_slots_max.min(age_slots_max) {
            return Screening::StalePublication;
        }
        if let Publication::BisonFi {
            is_halted: true, ..
        } = self.market.publication
        {
            return Screening::Halted;
        }
        if self.vault_balances.contains(&0) {
            return Screening::EmptyVault;
        }
        if let Some((tick_slot, timestamp_ns)) = self.tick {
            // Clock has seconds precision; do not synthesize nanoseconds or
            // republish the maker's tick to make an old observation look fresh.
            let Some(clock_ns) = self.clock.timestamp_s.checked_mul(1_000_000_000) else {
                return Screening::TickMismatch;
            };
            if tick_slot != slot || timestamp_ns.abs_diff(clock_ns) > 1_000_000_000 {
                return Screening::TickMismatch;
            }
        }
        Screening::NeedsExactSimulation
    }
}

fn read_clock(account: AccountView<'_>, slot: u64) -> Result<Clock, Error> {
    if account.address != CLOCK
        || account.owner != SYSVAR_PROGRAM
        || account.executable
        || account.data.len() != 40
        || account.slot != slot
        || slot == 0
    {
        return Err(Error::Context);
    }
    let clock_slot = word(account.data, 0);
    let seconds = i64::from_le_bytes(
        account.data[32..40]
            .try_into()
            .expect("Clock length checked"),
    );
    let timestamp_s = u64::try_from(seconds).map_err(|_| Error::Context)?;
    if clock_slot < slot || clock_slot - slot > 1 || timestamp_s == 0 {
        return Err(Error::Context);
    }
    Ok(Clock {
        slot: clock_slot,
        timestamp_s,
    })
}

fn read_mint(account: AccountView<'_>) -> Result<u8, Error> {
    // Exact classic SPL sizes exclude Token-2022 hooks, fees and extensions.
    if account.owner != TOKEN_PROGRAM_ID || account.executable || account.data.len() != 82 {
        return Err(Error::Token);
    }
    Mint::decode(&account.owner, account.data)
        .map(|mint| mint.decimals)
        .map_err(|_| Error::Token)
}

fn read_vault(account: AccountView<'_>, mint: Pubkey, authority: Pubkey) -> Result<u64, Error> {
    if account.owner != TOKEN_PROGRAM_ID
        || account.executable
        || account.data.len() != 165
        || account.data[108] != 1
    {
        return Err(Error::Token);
    }
    let token = TokenAccountInfo::decode(&account.owner, account.data).map_err(|_| Error::Token)?;
    if token.mint != mint || token.owner != authority {
        return Err(Error::Identity);
    }
    Ok(token.amount)
}

fn read_tick(account: AccountView<'_>, slot: u64) -> Result<(u64, u64), Error> {
    // Only the documented metadata prefix is read. Bound auxiliary data before
    // parsing; 4 KiB leaves room for the publisher's unrelated trailing fields.
    const TICK_BYTES_MAX: usize = 4096;
    if account.address != BISONFI_MARKET_TICK
        || account.owner != BISONFI_TICK_PROGRAM
        || account.executable
        || !(64..=TICK_BYTES_MAX).contains(&account.data.len())
    {
        return Err(Error::Tick);
    }
    if account.slot != slot {
        return Err(Error::Context);
    }
    Ok((word(account.data, 40), word(account.data, 56)))
}
