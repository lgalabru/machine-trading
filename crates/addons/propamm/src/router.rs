//! Validated Jupiter RouteV2 legs and atomic settlement cycles.
//!
//! A leg is an instruction template, not a quote. The assembled cycle must be
//! simulated against fresh state and admitted by the host's fee/inventory policy.
use mtx_addon_kit::solana::token::{TOKEN_PROGRAM_ID, associated_token_address};
use solana_instruction::{AccountMeta, Instruction};
use solana_pubkey::Pubkey;

use super::{BISONFI_MARKET_TICK, BISONFI_PROGRAM, CLOCK, HUMIDIFI_PROGRAM, Market, Venue};

pub const PROGRAM: Pubkey = solana_pubkey::pubkey!("JUP6LkbZbjS1jKKwapdHNy74zcZ3tLUZoi5QNyVTaV4");
const EVENT: Pubkey = solana_pubkey::pubkey!("D8cy77BBepLMngZx6ZukaTff5hCt1HrWyKk3Hnd9oitf");
const DISCRIMINATOR: [u8; 8] = [187, 100, 250, 204, 49, 196, 175, 20];
const INSTRUCTIONS: Pubkey = solana_pubkey::pubkey!("Sysvar1nstructions1111111111111111111111111");
// RouteV2's fixed prefix and ten fixed account metas, verified against the deployed router.
const ROUTE_HEADER_LEN: usize = 34;
const FIXED_ACCOUNTS_LEN: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("unsupported router instruction encoding")]
    Encoding,
    #[error("router account identities or privileges differ from the admitted market")]
    Identity,
    #[error("the route template is outside its signed slot window")]
    Expired,
    #[error("route legs do not form a two-market settlement cycle")]
    Cycle,
    #[error("settlement input and guaranteed profit must be positive and bounded")]
    Bounds,
}

/// Additional accounts explicitly approved by the host, independently of an API
/// response. These bindings are part of the supported router ABI, not instructions
/// to trust arbitrary accounts supplied by a quote service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Auxiliary {
    BisonFi { accounts: [Pubkey; 2] },
    HumidiFi { accounts: [Pubkey; 7] },
}

#[derive(Debug, Clone)]
pub struct Leg {
    instruction: Instruction,
    market: Pubkey,
    window: Option<(u64, u64)>,
    auxiliary: Auxiliary,
}

impl Leg {
    /// Accept only the captured classic-token BisonFi/HumidiFi RouteV2 ABIs.
    /// Unknown variants, fees, extra signers and unrelated destinations fail closed.
    pub fn validate(
        instruction: Instruction,
        address: Pubkey,
        market: &Market,
        wallet: Pubkey,
        auxiliary: Auxiliary,
    ) -> Result<Self, Error> {
        let (length, accounts, variant) = match market.venue {
            Venue::BisonFi => (40, 26, 205),
            Venue::HumidiFi => (120, 31, 190),
        };
        let data = &instruction.data;
        if instruction.program_id != PROGRAM
            || data.len() != length
            || instruction.accounts.len() != accounts
        {
            return Err(Error::Encoding);
        }
        if data[..8] != DISCRIMINATOR
            || data[24..30] != [0; 6]
            || data[30..34] != 1_u32.to_le_bytes()
            || data[ROUTE_HEADER_LEN] != variant
            || data[length - 4..] != [16, 39, 0, 1]
        {
            return Err(Error::Encoding);
        }
        let direction = data[length - 5];
        if direction > 1 {
            return Err(Error::Encoding);
        }
        validate_accounts(
            &instruction.accounts,
            address,
            market,
            wallet,
            direction == 1,
        )?;
        validate_auxiliary(&instruction.accounts, market.venue, auxiliary)?;
        let window = slot_window(market.venue, data)?;
        assert_eq!(instruction.accounts[0].pubkey, wallet);
        assert_ne!(
            instruction.accounts[1].pubkey,
            instruction.accounts[2].pubkey
        );
        Ok(Self {
            instruction,
            market: address,
            window,
            auxiliary,
        })
    }

    pub fn check_slot(&self, slot: u64) -> Result<(), Error> {
        if self
            .window
            .is_some_and(|(start, end)| slot < start || slot > end)
        {
            return Err(Error::Expired);
        }
        Ok(())
    }

    /// Jupiter passes the actual first-hop output to the second hop. The final
    /// floor includes the input, transaction-cost allowance and desired profit.
    pub fn cycle(
        &self,
        exit: &Self,
        input_units: u64,
        cost_units: u64,
        profit_units: u64,
        slot: u64,
    ) -> Result<Instruction, Error> {
        self.check_slot(slot)?;
        exit.check_slot(slot)?;
        let entry_accounts = &self.instruction.accounts;
        let exit_accounts = &exit.instruction.accounts;
        if self.market == exit.market
            || entry_accounts[0] != exit_accounts[0]
            || entry_accounts[1] != exit_accounts[2]
            || entry_accounts[2] != exit_accounts[1]
            || entry_accounts[3] != exit_accounts[4]
            || entry_accounts[4] != exit_accounts[3]
        {
            return Err(Error::Cycle);
        }
        validate_cross_accounts(self, exit)?;
        if input_units == 0 || profit_units == 0 {
            return Err(Error::Bounds);
        }
        let floor = input_units
            .checked_add(cost_units)
            .and_then(|v| v.checked_add(profit_units))
            .ok_or(Error::Bounds)?;
        let mut instruction = self.instruction.clone();
        instruction.accounts[2] = exit_accounts[2].clone();
        instruction.accounts[4] = exit_accounts[4].clone();
        instruction
            .accounts
            .extend_from_slice(&exit_accounts[FIXED_ACCOUNTS_LEN..]);
        instruction.data[8..16].copy_from_slice(&input_units.to_le_bytes());
        instruction.data[16..24].copy_from_slice(&floor.to_le_bytes());
        instruction.data[30..34].copy_from_slice(&2_u32.to_le_bytes());
        instruction
            .data
            .extend_from_slice(&exit.instruction.data[ROUTE_HEADER_LEN..]);
        let length = instruction.data.len();
        instruction.data[length - 2] = 1;
        instruction.data[length - 1] = 2;
        assert_eq!(instruction.accounts[1], instruction.accounts[2]);
        assert!(read_u64(&instruction.data, 16) > read_u64(&instruction.data, 8));
        Ok(instruction)
    }
}

fn validate_accounts(
    accounts: &[AccountMeta],
    address: Pubkey,
    market: &Market,
    wallet: Pubkey,
    sell: bool,
) -> Result<(), Error> {
    validate_market(address, market, wallet)?;
    let source = if sell { 0 } else { 1 };
    let destination = 1 - source;
    let atas = market
        .mints
        .map(|mint| associated_token_address(&wallet, &mint, &TOKEN_PROGRAM_ID));
    let program = match market.venue {
        Venue::BisonFi => BISONFI_PROGRAM,
        Venue::HumidiFi => HUMIDIFI_PROGRAM,
    };
    let header = [
        wallet,
        atas[source],
        atas[destination],
        market.mints[source],
        market.mints[destination],
        TOKEN_PROGRAM_ID,
        TOKEN_PROGRAM_ID,
        PROGRAM,
        EVENT,
        PROGRAM,
        program,
        wallet,
        address,
        market.vaults[0],
        market.vaults[1],
        atas[0],
        atas[1],
    ];
    for (meta, key) in accounts.iter().zip(header) {
        if meta.pubkey != key {
            return Err(Error::Identity);
        }
    }
    validate_tail(accounts, market)
}

fn validate_market(address: Pubkey, market: &Market, wallet: Pubkey) -> Result<(), Error> {
    let identities = [
        wallet,
        address,
        market.mints[0],
        market.mints[1],
        market.vaults[0],
        market.vaults[1],
    ];
    for (index, identity) in identities.iter().enumerate() {
        if *identity == Pubkey::default() || identities[..index].contains(identity) {
            return Err(Error::Identity);
        }
    }
    let supported = match market.venue {
        Venue::BisonFi => market.version == 3,
        Venue::HumidiFi => matches!(market.version, 8 | 9),
    };
    if !supported {
        return Err(Error::Encoding);
    }
    Ok(())
}

fn validate_tail(accounts: &[AccountMeta], market: &Market) -> Result<(), Error> {
    for (index, meta) in accounts.iter().enumerate() {
        if meta.is_signer != (index == 0) {
            return Err(Error::Identity);
        }
        let writable = matches!(index, 1 | 2 | 12 | 13 | 14 | 15 | 16)
            || (market.venue == Venue::HumidiFi && index == 30);
        if meta.is_writable != writable {
            return Err(Error::Identity);
        }
    }
    let identities: &[(usize, Pubkey)] = match market.venue {
        Venue::BisonFi => &[
            (17, TOKEN_PROGRAM_ID),
            (18, TOKEN_PROGRAM_ID),
            (19, market.mints[0]),
            (20, market.mints[1]),
            (21, INSTRUCTIONS),
            (23, PROGRAM),
            (24, BISONFI_MARKET_TICK),
        ],
        Venue::HumidiFi => &[
            (17, CLOCK),
            (18, TOKEN_PROGRAM_ID),
            (19, TOKEN_PROGRAM_ID),
            (20, INSTRUCTIONS),
            (21, market.mints[0]),
            (22, market.mints[1]),
        ],
    };
    for (index, key) in identities {
        if accounts[*index].pubkey != *key {
            return Err(Error::Identity);
        }
    }
    Ok(())
}
fn read_u64(data: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(
        data[offset..offset + 8]
            .try_into()
            .expect("validated RouteV2 layout"),
    )
}

fn validate_auxiliary(
    accounts: &[AccountMeta],
    venue: Venue,
    approved: Auxiliary,
) -> Result<(), Error> {
    let (indices, keys): (&[usize], &[Pubkey]) = match (&approved, venue) {
        (Auxiliary::BisonFi { accounts }, Venue::BisonFi) => (&[22, 25], accounts),
        (Auxiliary::HumidiFi { accounts }, Venue::HumidiFi) => {
            (&[23, 24, 26, 27, 28, 29, 30], accounts)
        }
        _ => return Err(Error::Identity),
    };
    for (position, (index, key)) in indices.iter().zip(keys).enumerate() {
        // Message compilation merges privileges across duplicate keys. Even a
        // nominally read-only auxiliary cannot alias a signer or token account.
        if *key == Pubkey::default()
            || accounts[..17].iter().any(|a| a.pubkey == *key)
            || keys[..position].contains(key)
            || accounts[*index].pubkey != *key
        {
            return Err(Error::Identity);
        }
    }
    if venue == Venue::HumidiFi && accounts[25].pubkey != Pubkey::default() {
        return Err(Error::Identity);
    }
    Ok(())
}

fn validate_cross_accounts(entry: &Leg, exit: &Leg) -> Result<(), Error> {
    for (first, second) in [(entry, exit), (exit, entry)] {
        let accounts = &second.instruction.accounts;
        let keys = match &first.auxiliary {
            Auxiliary::BisonFi { accounts } => accounts.as_slice(),
            Auxiliary::HumidiFi { accounts } => accounts.as_slice(),
        };
        if keys
            .iter()
            .any(|key| accounts[..17].iter().any(|account| account.pubkey == *key))
        {
            return Err(Error::Identity);
        }
        // Distinct market addresses must not hide a shared vault or pool account.
        if first.instruction.accounts[12..15].iter().any(|left| {
            accounts[12..15]
                .iter()
                .any(|right| left.pubkey == right.pubkey)
        }) {
            return Err(Error::Identity);
        }
    }
    Ok(())
}

fn slot_window(venue: Venue, data: &[u8]) -> Result<Option<(u64, u64)>, Error> {
    let window = match venue {
        Venue::BisonFi => None,
        Venue::HumidiFi => {
            let start = read_u64(data, 51);
            let end = read_u64(data, 59);
            // This supported authorization variant has two fixed version
            // words. Do not reinterpret a future ABI as a known template.
            if data[35..43] != 1_u64.to_le_bytes() || data[43..51] != 1_u64.to_le_bytes() {
                return Err(Error::Encoding);
            }
            if start > end {
                return Err(Error::Encoding);
            }
            Some((start, end))
        }
    };
    Ok(window)
}
