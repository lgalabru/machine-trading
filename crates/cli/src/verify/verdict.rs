//! What one harness's run means: a closed set of four verdicts, decided from
//! the checks Kani reported and how the run ended. Text only at the edges
//! ([`Verdict::label`], the report's JSON).

use serde::Serialize;

use super::kani::{Check, Outcome, Output, Status};

/// The prefix the kit's harness puts on every assertion and cover it names.
pub const PREFIX: &str = "mtx-verify: ";

/// How the Kani process ended, before its output is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Exit {
    /// It exited on its own (successfully or not).
    Finished,
    /// It ran past `--timeout` and was killed.
    TimedOut,
}

/// One harness's result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum Verdict {
    /// Every check passed and every cover was reached: the step holds for
    /// every input in the domain.
    Proved,
    /// A check failed: there is an input in the domain that breaks it.
    Counterexample { broken: Vec<Broken> },
    /// The solver gave no answer: nothing is known either way.
    NoAnswer { reason: NoAnswer },
    /// A cover can't be reached: the assumptions rule out the steps the
    /// proof is about, so its passing checks say nothing.
    Vacuous { unreachable: Vec<String> },
}

/// A failed check, named.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Broken {
    /// The rule's `mtx-verify:` message without the prefix, or
    /// `panic: <description> at <location>`.
    pub name: String,
    /// Whether it is one of the harness's own named assertions (a rule,
    /// `holds()`, the line bound), not a panic in the strategy or the kit.
    pub is_named: bool,
    /// Where the check failed, as Kani reports it.
    pub location: String,
}

/// Why there is no answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "why", rename_all = "snake_case")]
pub enum NoAnswer {
    TimedOut,
    OutOfMemory,
    /// The solver returned ERROR, UNDETERMINED or a status mtx doesn't know.
    Undecided {
        checks: Vec<String>,
    },
    /// A loop needs more unwinding than the harness gives it.
    Unwinding {
        checks: Vec<String>,
    },
    /// The output has no verdict: the build failed, or Kani crashed.
    NoResult,
}

impl Verdict {
    /// The verdict's name, as the summary prints it.
    pub fn label(&self) -> &'static str {
        match self {
            Verdict::Proved => "proved",
            Verdict::Counterexample { .. } => "counterexample",
            Verdict::NoAnswer { .. } => "no answer",
            Verdict::Vacuous { .. } => "vacuous",
        }
    }

    /// What the verdict is about, in a few words: the broken rule, why no
    /// answer, the unreachable cover.
    pub fn detail(&self) -> String {
        match self {
            Verdict::Proved => String::new(),
            Verdict::Counterexample { broken } => broken
                .iter()
                .map(|b| b.name.as_str())
                .collect::<Vec<_>>()
                .join("; "),
            Verdict::NoAnswer { reason } => match reason {
                NoAnswer::TimedOut => "timed out".into(),
                NoAnswer::OutOfMemory => "out of memory".into(),
                NoAnswer::Undecided { checks } => {
                    format!("the solver could not decide {} check(s)", checks.len())
                }
                NoAnswer::Unwinding { checks } => {
                    format!("{} loop(s) need more unwinding", checks.len())
                }
                NoAnswer::NoResult => "Kani gave no result (see the log)".into(),
            },
            Verdict::Vacuous { unreachable } => format!("unreachable: {}", unreachable.join("; ")),
        }
    }
}

/// Decide a harness's verdict. A real failure wins over everything after
/// the run ended on its own: it is a definite answer even when other checks
/// went undecided. A timeout or out-of-memory is never a pass.
pub fn classify(exit: Exit, output: &Output) -> Verdict {
    if exit == Exit::TimedOut {
        return Verdict::NoAnswer {
            reason: NoAnswer::TimedOut,
        };
    }
    if output.is_out_of_memory {
        return Verdict::NoAnswer {
            reason: NoAnswer::OutOfMemory,
        };
    }
    if output.checks.is_empty() || output.outcome.is_none() || output.is_truncated {
        return Verdict::NoAnswer {
            reason: NoAnswer::NoResult,
        };
    }
    let broken: Vec<Broken> = output
        .checks
        .iter()
        .filter(|c| c.status == Status::Failure && !c.is_unwinding())
        .map(broken)
        .collect();
    if !broken.is_empty() {
        return Verdict::Counterexample { broken };
    }
    if let Some(reason) = undecided(&output.checks) {
        return Verdict::NoAnswer { reason };
    }
    let unreachable: Vec<String> = output
        .checks
        .iter()
        .filter(|c| c.is_cover() && c.status != Status::Satisfied)
        .map(|c| named(c).unwrap_or(&c.description).to_string())
        .collect();
    if !unreachable.is_empty() {
        return Verdict::Vacuous { unreachable };
    }
    // Every assertion passed (or sits on a path no input reaches), and every
    // cover was reached. Kani must agree; if it reports failure with no
    // failing check, this parser missed something, and that is no pass.
    if output.outcome != Some(Outcome::Successful) {
        return Verdict::NoAnswer {
            reason: NoAnswer::NoResult,
        };
    }
    Verdict::Proved
}

/// The checks that leave the run without an answer: an unwinding failure,
/// or a status that is neither a pass nor a failure.
fn undecided(checks: &[Check]) -> Option<NoAnswer> {
    let unwinding: Vec<String> = checks
        .iter()
        .filter(|c| c.status == Status::Failure && c.is_unwinding())
        .map(|c| format!("{} at {}", c.description, c.location))
        .collect();
    let undecided: Vec<String> = checks
        .iter()
        .filter(|c| {
            matches!(
                c.status,
                Status::Error | Status::Undetermined | Status::Unknown
            )
        })
        .map(|c| named(c).unwrap_or(&c.name).to_string())
        .collect();
    if !undecided.is_empty() {
        return Some(NoAnswer::Undecided { checks: undecided });
    }
    if !unwinding.is_empty() {
        return Some(NoAnswer::Unwinding { checks: unwinding });
    }
    None
}

fn broken(check: &Check) -> Broken {
    assert_eq!(check.status, Status::Failure);
    match named(check) {
        Some(name) => Broken {
            name: name.to_string(),
            is_named: true,
            location: check.location.clone(),
        },
        None => Broken {
            name: format!("panic: {} at {}", check.description, check.location),
            is_named: false,
            location: check.location.clone(),
        },
    }
}

/// The check's `mtx-verify:` message without the prefix, if it has one.
fn named(check: &Check) -> Option<&str> {
    check.description.strip_prefix(PREFIX)
}
