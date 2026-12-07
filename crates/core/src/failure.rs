//! Why a landed transaction failed, as the program that refused it says:
//! the failing instruction, its program, the error code, and the amounts the
//! program logged. Error codes are per program (Raydium CLMM's 0x1782 is not
//! Orca Whirlpool's), so a code means nothing without its program.
//!
//! [`Failure`] is what a receipt shows; [`explain`] reads it against a
//! catalog of the swap errors of the pool programs mtx trades, from each
//! program's source (`raydium-io/raydium-clmm` `programs/amm/src/error.rs`,
//! `orca-so/whirlpools` `programs/whirlpool/src/errors.rs`).
use serde::{Deserialize, Serialize};

/// The most log lines a receipt's failure is read from: Solana caps a
/// transaction's logs at 10 KB, a few hundred lines.
pub const LOG_LINES_MAX: usize = 512;
/// A program id in base58 is at most 44 characters.
const PROGRAM_CHARS_MAX: usize = 44;

/// What a failed receipt shows about its failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Failure {
    /// The top-level instruction that failed, from 0.
    pub instruction: u8,
    /// Its program, from the receipt's logs; none if they didn't say.
    pub program: Option<String>,
    /// The program's custom error code.
    pub code: u32,
    /// The two amounts the program logged with its check (`Left`, `Right`),
    /// in the order it logged them: what [`Explanation::actual_is_left`] reads.
    pub logged: Option<[u64; 2]>,
}

/// A pool program whose errors the catalog knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    OrcaWhirlpool,
    RaydiumClmm,
}

/// What kind of refusal an error is: which tells a strategy what to change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// The price moved past the order's limit: the order arrived late or
    /// its limit was tight. The guard working, not a fault.
    Slippage,
    /// The pool couldn't fill the order at all in that direction or size.
    Liquidity,
    /// The transaction lacked or misordered accounts the swap needed, often
    /// because the price crossed more tick arrays than it carried.
    Accounts,
    /// An amount overflowed: a bad input, or a fault on the sender's side.
    Arithmetic,
    Other,
}

/// A catalogued error: its program, name, kind and meaning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Explanation {
    pub protocol: Protocol,
    pub name: &'static str,
    pub kind: Kind,
    pub meaning: &'static str,
    /// Whether the logged `Left` is the actual amount and `Right` the limit
    /// (else the reverse); none when the program logs no amounts for it.
    pub actual_is_left: Option<bool>,
}

pub const ORCA_WHIRLPOOL: &str = "whirLbMiicVdio4qvUfM5KAg6Ct8VwpYzGff3uctyCc";
pub const RAYDIUM_CLMM: &str = "CAMMCzo5YL8w4VFF8KVHrK22GGUsp5VTaW7grrKgrWqK";

/// The catalogued error behind `failure`; none for another program or an
/// uncatalogued code.
pub fn explain(failure: &Failure) -> Option<Explanation> {
    match failure.program.as_deref()? {
        ORCA_WHIRLPOOL => orca(failure.code),
        RAYDIUM_CLMM => raydium(failure.code),
        _ => None,
    }
}

fn entry(
    protocol: Protocol,
    name: &'static str,
    kind: Kind,
    meaning: &'static str,
    actual_is_left: Option<bool>,
) -> Option<Explanation> {
    Some(Explanation {
        protocol,
        name,
        kind,
        meaning,
        actual_is_left,
    })
}

fn raydium(code: u32) -> Option<Explanation> {
    use Kind::*;
    let r = Protocol::RaydiumClmm;
    match code {
        6016 => entry(
            r,
            "LiquidityInsufficient",
            Liquidity,
            "The pool lacks the liquidity to fill the swap",
            None,
        ),
        6017 => entry(
            r,
            "PriceSlippageCheck",
            Slippage,
            "The swap would end past its price limit",
            None,
        ),
        6018 => entry(
            r,
            "TooLittleOutputReceived",
            Slippage,
            "The swap would pay out less than its minimum",
            Some(true),
        ),
        6019 => entry(
            r,
            "TooMuchInputPaid",
            Slippage,
            "The swap would cost more than its maximum",
            Some(false),
        ),
        6020 => entry(
            r,
            "ZeroAmountSpecified",
            Other,
            "The swap amount was zero",
            None,
        ),
        6022 => entry(
            r,
            "TooSmallInputOrOutputAmount",
            Other,
            "The swap's input or output rounds to nothing",
            None,
        ),
        6023 => entry(
            r,
            "NotEnoughTickArrayAccount",
            Accounts,
            "The price crossed more tick arrays than the transaction carried",
            None,
        ),
        6024 => entry(
            r,
            "InvalidFirstTickArrayAccount",
            Accounts,
            "The first tick array isn't the pool's current one",
            None,
        ),
        6035 => entry(
            r,
            "InsufficientLiquidityForDirection",
            Liquidity,
            "The pool can't fill the swap in this direction",
            None,
        ),
        6036 => entry(
            r,
            "MaxTokenOverflow",
            Arithmetic,
            "A token amount overflowed",
            None,
        ),
        6037 => entry(
            r,
            "CalculateOverflow",
            Arithmetic,
            "A swap calculation overflowed",
            None,
        ),
        _ => None,
    }
}

fn orca(code: u32) -> Option<Explanation> {
    use Kind::*;
    let o = Protocol::OrcaWhirlpool;
    match code {
        6003 => entry(
            o,
            "TickArrayIndexOutofBounds",
            Accounts,
            "The price moved past the tick arrays the transaction carried",
            None,
        ),
        6017 => entry(
            o,
            "TokenMaxExceeded",
            Slippage,
            "The operation needed more tokens than its maximum",
            None,
        ),
        6018 => entry(
            o,
            "TokenMinSubceeded",
            Slippage,
            "The operation produced fewer tokens than its minimum",
            None,
        ),
        6023 => entry(
            o,
            "InvalidTickArraySequence",
            Accounts,
            "The tick arrays don't follow the swap's path",
            None,
        ),
        6031 => entry(
            o,
            "MulDivOverflow",
            Arithmetic,
            "A swap calculation overflowed",
            None,
        ),
        6033 => entry(
            o,
            "MultiplicationOverflow",
            Arithmetic,
            "A swap calculation overflowed",
            None,
        ),
        6034 => entry(
            o,
            "InvalidSqrtPriceLimitDirection",
            Other,
            "The price limit points the wrong way for the swap",
            None,
        ),
        6035 => entry(
            o,
            "ZeroTradableAmount",
            Liquidity,
            "Nothing is tradable at this price",
            None,
        ),
        6036 => entry(
            o,
            "AmountOutBelowMinimum",
            Slippage,
            "The swap would pay out less than its minimum",
            None,
        ),
        6037 => entry(
            o,
            "AmountInAboveMaximum",
            Slippage,
            "The swap would cost more than its maximum",
            None,
        ),
        6039 => entry(
            o,
            "AmountCalcOverflow",
            Arithmetic,
            "A swap amount overflowed",
            None,
        ),
        6040 => entry(
            o,
            "AmountRemainingOverflow",
            Arithmetic,
            "A swap's remaining amount overflowed",
            None,
        ),
        6057 => entry(
            o,
            "PartialFillError",
            Liquidity,
            "The swap could only partly fill",
            None,
        ),
        6069 => entry(
            o,
            "PriceSlippageOutOfBounds",
            Slippage,
            "The price ended outside the slippage bounds",
            None,
        ),
        _ => None,
    }
}

/// Read the failure of top-level `instruction` with custom `code` from a
/// receipt's `logs`: its program is the one the `instruction`-th top-level
/// invocation names, and its amounts the first `Left`/`Right` pair that
/// program logged after that invocation.
pub fn read(instruction: u8, code: u32, logs: &[String]) -> Failure {
    let logs = &logs[..logs.len().min(LOG_LINES_MAX)];
    let invocations: Vec<(usize, &str)> = logs
        .iter()
        .enumerate()
        .filter_map(|(index, line)| top_level_program(line).map(|program| (index, program)))
        .collect();
    let Some(&(start, program)) = invocations.get(usize::from(instruction)) else {
        return Failure {
            instruction,
            program: None,
            code,
            logged: None,
        };
    };
    let end = invocations
        .get(usize::from(instruction) + 1)
        .map_or(logs.len(), |&(next, _)| next);
    let logged = logged_pair(&logs[start..end]);
    Failure {
        instruction,
        program: Some(program.to_string()),
        code,
        logged,
    }
}

/// The program a top-level invocation line names (`Program <id> invoke [1]`).
fn top_level_program(line: &str) -> Option<&str> {
    let program = line.strip_prefix("Program ")?.strip_suffix(" invoke [1]")?;
    (!program.is_empty() && program.len() <= PROGRAM_CHARS_MAX && !program.contains(' '))
        .then_some(program)
}

/// The first `Left: n` then `Right: m` the lines log.
fn logged_pair(lines: &[String]) -> Option<[u64; 2]> {
    let amount = |prefix: &str| {
        lines
            .iter()
            .find_map(|line| line.strip_prefix(prefix)?.trim().parse::<u64>().ok())
    };
    Some([
        amount("Program log: Left: ")?,
        amount("Program log: Right: ")?,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn logs(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|line| line.to_string()).collect()
    }

    #[test]
    fn a_raydium_minimum_miss_reads_its_program_and_amounts() {
        let logs = logs(&[
            "Program ComputeBudget111111111111111111111111111111 invoke [1]",
            "Program ComputeBudget111111111111111111111111111111 success",
            "Program ComputeBudget111111111111111111111111111111 invoke [1]",
            "Program ComputeBudget111111111111111111111111111111 success",
            "Program CAMMCzo5YL8w4VFF8KVHrK22GGUsp5VTaW7grrKgrWqK invoke [1]",
            "Program TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA invoke [2]",
            "Program CAMMCzo5YL8w4VFF8KVHrK22GGUsp5VTaW7grrKgrWqK success",
            "Program CAMMCzo5YL8w4VFF8KVHrK22GGUsp5VTaW7grrKgrWqK invoke [1]",
            "Program log: AnchorError thrown in programs/amm/src/instructions/swap_v2.rs:364. Error Code: TooLittleOutputReceived. Error Number: 6018.",
            "Program log: Left: 24832414",
            "Program log: Right: 24914595",
            "Program CAMMCzo5YL8w4VFF8KVHrK22GGUsp5VTaW7grrKgrWqK failed: custom program error: 0x1782",
        ]);
        let failure = read(3, 0x1782, &logs);
        assert_eq!(failure.program.as_deref(), Some(RAYDIUM_CLMM));
        assert_eq!(failure.logged, Some([24_832_414, 24_914_595]));
        let explained = explain(&failure).unwrap();
        assert_eq!(
            (explained.protocol, explained.name, explained.kind),
            (
                Protocol::RaydiumClmm,
                "TooLittleOutputReceived",
                Kind::Slippage
            )
        );
        assert_eq!(explained.actual_is_left, Some(true));
    }

    #[test]
    fn the_same_code_means_different_errors_on_different_programs() {
        let on = |program: &str| Failure {
            instruction: 2,
            program: Some(program.into()),
            code: 6037,
            logged: None,
        };
        assert_eq!(
            explain(&on(ORCA_WHIRLPOOL)).unwrap().name,
            "AmountInAboveMaximum"
        );
        assert_eq!(
            explain(&on(RAYDIUM_CLMM)).unwrap().name,
            "CalculateOverflow"
        );
        assert!(
            explain(&on("11111111111111111111111111111111")).is_none(),
            "another program is never guessed"
        );
        assert!(
            explain(&Failure {
                code: 1,
                ..on(ORCA_WHIRLPOOL)
            })
            .is_none(),
            "an uncatalogued code"
        );
    }

    #[test]
    fn logs_that_dont_say_leave_the_program_unknown() {
        let only_budget = logs(&["Program ComputeBudget111111111111111111111111111111 invoke [1]"]);
        let failure = read(2, 0x1795, &only_budget);
        assert_eq!((failure.program, failure.logged), (None, None));
        assert!(explain(&read(2, 0x1795, &[])).is_none());
        // A malformed or nested invocation never counts as a top-level instruction.
        assert!(top_level_program("Program  invoke [1]").is_none());
        assert!(top_level_program("Program a b invoke [1]").is_none());
        assert!(top_level_program("Program abc invoke [2]").is_none());
        // Amounts come from the failing instruction's own lines only.
        let earlier = logs(&[
            "Program A invoke [1]",
            "Program log: Left: 1",
            "Program log: Right: 2",
            "Program A success",
            "Program B invoke [1]",
            "Program B failed: custom program error: 0x1",
        ]);
        assert_eq!(read(1, 1, &earlier).logged, None);
    }

    #[test]
    fn reading_stops_at_the_log_bound() {
        let mut long: Vec<String> = (0..LOG_LINES_MAX)
            .map(|_| "Program log: noise".to_string())
            .collect();
        long.push(format!("Program {RAYDIUM_CLMM} invoke [1]"));
        assert_eq!(
            read(0, 6018, &long).program,
            None,
            "past the bound is not read"
        );
    }
}
