//! Reading `cargo kani`'s text output: the per-check blocks, the verdict
//! line, the time, and the concrete-playback tests it prints. Pure functions
//! over the text, so they test on captured output.

use serde::Serialize;

/// The most checks one harness's output is read for. A prove_step harness
/// reports a few thousand (every overflow and unwrap in the kit's sheet);
/// a hundred thousand is far past any real one, and stops a runaway read.
pub const CHECKS_MAX: usize = 100_000;
/// The most playback tests read from one output: Kani prints one per failing
/// assertion and one per reachable cover, and a prove_step harness has five
/// rule assertions and two covers. Room for plain harnesses with more.
pub const PLAYBACK_TESTS_MAX: usize = 64;
/// The longest a playback test is read for, in lines: one `vec![…]` and one
/// comment a `kani::any()`, and a step draws a few dozen.
const PLAYBACK_TEST_LINES_MAX: usize = 4_096;

/// What CBMC said of one check, as Kani prints it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Status {
    Success,
    Failure,
    Unreachable,
    Undetermined,
    Satisfied,
    Unsatisfiable,
    Error,
    /// A status this parser doesn't know: read as no answer, never as a pass.
    Unknown,
}

impl Status {
    fn parse(text: &str) -> Status {
        match text.trim() {
            "SUCCESS" => Status::Success,
            "FAILURE" => Status::Failure,
            "UNREACHABLE" => Status::Unreachable,
            "UNDETERMINED" => Status::Undetermined,
            "SATISFIED" => Status::Satisfied,
            "UNSATISFIABLE" => Status::Unsatisfiable,
            "ERROR" => Status::Error,
            _ => Status::Unknown,
        }
    }
}

/// One `Check N:` block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Check {
    pub number: u32,
    /// CBMC's property name, such as `foo.assertion.3` or `foo.cover.1`.
    pub name: String,
    pub status: Status,
    pub description: String,
    pub location: String,
}

impl Check {
    /// A `kani::cover!`, whose statuses are SATISFIED and UNSATISFIABLE.
    pub fn is_cover(&self) -> bool {
        self.name.contains(".cover.")
            || matches!(self.status, Status::Satisfied | Status::Unsatisfiable)
    }

    /// An unwinding assertion: a loop needed more iterations than the
    /// harness unrolls, so the proof is cut short there.
    pub fn is_unwinding(&self) -> bool {
        self.name.contains(".unwind.") || self.description.starts_with("unwinding assertion")
    }
}

/// The line `VERIFICATION:- …`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Successful,
    Failed,
}

/// Everything read off one run's output.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Output {
    pub checks: Vec<Check>,
    pub outcome: Option<Outcome>,
    pub verification_time_s: Option<f64>,
    /// "CBMC appears to have run out of memory".
    pub is_out_of_memory: bool,
    /// More checks than [`CHECKS_MAX`]: the rest were not read.
    pub is_truncated: bool,
}

/// Read Kani's output. Lines it doesn't know (the build, CBMC's progress,
/// `aborting path`, `Unwinding loop`, `Not unwinding`) are skipped.
pub fn parse(text: &str) -> Output {
    let mut output = Output::default();
    let mut current: Option<Check> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Check ") {
            if let Some(check) = current.take() {
                push(&mut output, check);
            }
            current = check_header(rest);
            continue;
        }
        if let Some(check) = current.as_mut()
            && let Some(field) = trimmed.strip_prefix("- ")
        {
            check_field(check, field);
            continue;
        }
        if let Some(check) = current.take() {
            push(&mut output, check);
        }
        read_trailer(&mut output, trimmed);
    }
    if let Some(check) = current.take() {
        push(&mut output, check);
    }
    output
}

fn push(output: &mut Output, check: Check) {
    if output.checks.len() < CHECKS_MAX {
        output.checks.push(check);
    } else {
        output.is_truncated = true;
    }
}

/// `N: <name>` after `Check `.
fn check_header(rest: &str) -> Option<Check> {
    let (number, name) = rest.split_once(':')?;
    let number: u32 = number.trim().parse().ok()?;
    Some(Check {
        number,
        name: name.trim().to_string(),
        status: Status::Unknown,
        description: String::new(),
        location: String::new(),
    })
}

fn check_field(check: &mut Check, field: &str) {
    if let Some(status) = field.strip_prefix("Status:") {
        check.status = Status::parse(status);
    } else if let Some(description) = field.strip_prefix("Description:") {
        check.description = unquote(description.trim()).to_string();
    } else if let Some(location) = field.strip_prefix("Location:") {
        check.location = location.trim().to_string();
    }
}

/// The description without its quotes: Kani prints a cover's message in one
/// pair (`"…"`) and an `assert!`'s in two (`""…""`).
fn unquote(text: &str) -> &str {
    let mut text = text;
    for _ in 0..2 {
        match text.strip_prefix('"').and_then(|t| t.strip_suffix('"')) {
            Some(inner) => text = inner,
            None => break,
        }
    }
    text
}

fn read_trailer(output: &mut Output, line: &str) {
    if line.contains("CBMC appears to have run out of memory") {
        output.is_out_of_memory = true;
    } else if let Some(verdict) = line.strip_prefix("VERIFICATION:-") {
        output.outcome = match verdict.trim() {
            "SUCCESSFUL" => Some(Outcome::Successful),
            "FAILED" => Some(Outcome::Failed),
            _ => None,
        };
    } else if let Some(time) = line.strip_prefix("Verification Time:") {
        output.verification_time_s = time.trim().trim_end_matches('s').parse().ok();
    }
}

/// The `#[test] fn kani_concrete_playback_…` blocks `--concrete-playback=print`
/// printed for failed checks, each from `#[test]` to the brace closing it.
/// Kani also prints one for each reachable cover (its doc comment says
/// ``Check for `cover` ``): those replay a passing path and are skipped.
pub fn playback_tests(text: &str) -> Vec<String> {
    let mut tests = Vec::new();
    let mut is_cover = false;
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        if tests.len() == PLAYBACK_TESTS_MAX {
            break;
        }
        if let Some(kind) = line.trim().strip_prefix("/// Check for `") {
            is_cover = kind.starts_with("cover`");
            continue;
        }
        if line.trim() != "#[test]" {
            continue;
        }
        let is_playback = lines
            .peek()
            .is_some_and(|next| next.trim_start().starts_with("fn kani_concrete_playback_"));
        if !is_playback || is_cover {
            continue;
        }
        if let Some(test) = test_body(&mut lines) {
            tests.push(test);
        }
    }
    tests
}

/// The lines after `#[test]` up to the brace that closes the function, or
/// `None` if they don't close within [`PLAYBACK_TEST_LINES_MAX`].
fn test_body<'a>(lines: &mut impl Iterator<Item = &'a str>) -> Option<String> {
    let mut test = String::from("#[test]\n");
    let mut depth: usize = 0;
    for body in lines.take(PLAYBACK_TEST_LINES_MAX) {
        test.push_str(body);
        test.push('\n');
        let opened = body.matches('{').count();
        let closed = body.matches('}').count();
        // More closing than opening means this isn't a test Kani printed.
        depth = (depth + opened).checked_sub(closed)?;
        if depth == 0 && closed > 0 {
            return Some(test);
        }
    }
    None
}

/// A playback test's function name.
pub fn playback_test_name(test: &str) -> Option<&str> {
    let after = test.split("fn ").nth(1)?;
    let name = after.split('(').next()?.trim();
    name.starts_with("kani_concrete_playback_").then_some(name)
}

/// The `mtx-verify:` lines a replay printed, without the prefix.
pub fn verify_lines(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| line.trim_start().strip_prefix("mtx-verify: "))
        .map(str::to_string)
        .collect()
}
