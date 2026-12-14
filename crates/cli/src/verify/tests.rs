use super::{
    kani::{Outcome, Output},
    verdict::{Broken, NoAnswer},
    *,
};

/// `mtx bot verify --bot bots/first-strategy --harness
/// adds_no_risk_on_the_last_step` on a 64 GB laptop (Kani 0.68, CBMC 6.11,
/// CaDiCaL): the dip buyer buys a dip on the last step, found in 22
/// minutes. CBMC's noise after its first 20 lines and the passing checks
/// after the first 20 are cut; the rest is as Kani printed it.
const FIRST_STRATEGY_LAST_STEP: &str = include_str!("testdata/first_strategy_last_step.txt");
/// `cargo kani --harness adds_no_risk_on_the_last_step -Z concrete-playback
/// --concrete-playback=print` on `bots/first-strategy` (Kani 0.68, CBMC
/// 6.11, CaDiCaL) on a 64 GB laptop: CBMC ran out of memory after 17
/// minutes. The build is cut, and CBMC's noise after its first 20 lines.
const FIRST_STRATEGY_OUT_OF_MEMORY: &str =
    include_str!("testdata/first_strategy_out_of_memory.txt");
/// `cargo kani -Z concrete-playback --concrete-playback=print`, as printed,
/// on a small synthetic crate whose four harnesses use the kit's
/// `mtx-verify:` messages: one breaks the last-step rule, one overflows,
/// one has an unreachable cover, and one proves.
const SAMPLE_FOUR_HARNESSES: &str = include_str!("testdata/sample_four_harnesses.txt");

/// One harness's part of a run that verified several, as `mtx bot verify`
/// sees it when it runs that harness alone.
fn harness_output(name: &str) -> &'static str {
    let start = SAMPLE_FOUR_HARNESSES
        .find(&format!("Checking harness proofs::{name}..."))
        .unwrap();
    let rest = &SAMPLE_FOUR_HARNESSES[start + 1..];
    let end = rest.find("Checking harness ").map_or(rest.len(), |e| e + 1);
    &SAMPLE_FOUR_HARNESSES[start..start + end]
}

fn check(name: &str, status: Status, description: &str) -> Check {
    Check {
        number: 1,
        name: name.into(),
        status,
        description: description.into(),
        location: "src/lib.rs:1:1 in function f".into(),
    }
}

fn output(checks: Vec<Check>, outcome: Outcome) -> Output {
    Output {
        checks,
        outcome: Some(outcome),
        verification_time_s: Some(1.0),
        is_out_of_memory: false,
        is_truncated: false,
    }
}

fn covers(first: Status, second: Status) -> Vec<Check> {
    vec![
        check(
            "h.cover.1",
            first,
            "mtx-verify: cover: a step places intents",
        ),
        check("h.cover.2", second, "mtx-verify: cover: a step places none"),
    ]
}

#[test]
fn the_first_strategys_real_counterexample_is_named_by_its_rule() {
    let parsed = kani::parse(FIRST_STRATEGY_LAST_STEP);
    assert_eq!(parsed.outcome, Some(Outcome::Failed));
    assert_eq!(parsed.verification_time_s, Some(1289.78));
    let failed: Vec<&Check> = parsed
        .checks
        .iter()
        .filter(|c| c.status == Status::Failure)
        .collect();
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(
        failed[0].name,
        "mtx_kit::prove::step::<BuyTheDip>.assertion.4"
    );
    assert!(
        failed[0]
            .location
            .starts_with("crates/addons/kit/src/prove.rs:140:5")
    );
    let covers = parsed.checks.iter().filter(|c| c.is_cover()).count();
    assert_eq!(covers, 2);
    assert_eq!(
        verdict::classify(Exit::Finished, &parsed),
        Verdict::Counterexample {
            broken: vec![Broken {
                name: "rule: no new risk on the last step".into(),
                is_named: true,
                location: "crates/addons/kit/src/prove.rs:140:5 in function mtx_kit::prove::step::<BuyTheDip>".into(),
            }]
        }
    );
}

#[test]
fn the_first_strategys_real_run_out_of_memory_is_no_answer() {
    let parsed = kani::parse(FIRST_STRATEGY_OUT_OF_MEMORY);
    assert!(parsed.is_out_of_memory);
    assert_eq!(parsed.outcome, Some(Outcome::Failed));
    // CBMC died before printing a check: the noise is no check either.
    assert!(parsed.checks.is_empty());
    assert!(kani::playback_tests(FIRST_STRATEGY_OUT_OF_MEMORY).is_empty());
    assert_eq!(
        verdict::classify(Exit::Finished, &parsed),
        Verdict::NoAnswer {
            reason: NoAnswer::OutOfMemory
        }
    );
}

#[test]
fn the_parser_reads_a_real_rule_failure() {
    let text = harness_output("adds_no_risk_on_the_last_step");
    let parsed = kani::parse(text);
    assert_eq!(parsed.outcome, Some(Outcome::Failed));
    assert!(!parsed.is_out_of_memory);
    assert!(parsed.verification_time_s.is_some_and(|t| t > 0.0));
    let failed: Vec<&Check> = parsed
        .checks
        .iter()
        .filter(|c| c.status == Status::Failure)
        .collect();
    assert_eq!(failed.len(), 1, "{failed:?}");
    // Kani prints an assert!'s message in two pairs of quotes.
    assert_eq!(
        failed[0].description,
        "mtx-verify: rule: no new risk on the last step"
    );
    assert_eq!(
        failed[0].name,
        "proofs::adds_no_risk_on_the_last_step.assertion.1"
    );
    assert!(
        failed[0].location.starts_with("src/proofs.rs:"),
        "{}",
        failed[0].location
    );
    let covers: Vec<&Check> = parsed.checks.iter().filter(|c| c.is_cover()).collect();
    assert_eq!(covers.len(), 2);
    assert!(covers.iter().all(|c| c.status == Status::Satisfied));
    assert!(parsed.checks.iter().all(|c| c.status != Status::Unknown));
    assert_eq!(
        verdict::classify(Exit::Finished, &parsed),
        Verdict::Counterexample {
            broken: vec![Broken {
                name: "rule: no new risk on the last step".into(),
                is_named: true,
                location: "src/proofs.rs:29:5 in function proofs::adds_no_risk_on_the_last_step"
                    .into(),
            }]
        }
    );
    // One playback test, for the failed assertion; the covers' are skipped.
    let tests = kani::playback_tests(text);
    assert_eq!(tests.len(), 1, "{tests:?}");
    let name = kani::playback_test_name(&tests[0]).unwrap();
    assert!(
        name.starts_with("kani_concrete_playback_adds_no_risk_on_the_last_step_"),
        "{name}"
    );
    assert!(tests[0].trim_end().ends_with('}'));
    assert!(tests[0].contains("kani::concrete_playback_run("));
}

#[test]
fn every_real_harness_gets_its_verdict() {
    let verdict = |name| verdict::classify(Exit::Finished, &kani::parse(harness_output(name)));
    assert_eq!(verdict("buys_at_most_one_lot"), Verdict::Proved);
    // Kani itself calls this one successful: a cover it can't reach is
    // what makes it vacuous.
    assert_eq!(
        verdict("never_buys_above_the_start"),
        Verdict::Vacuous {
            unreachable: vec!["cover: a step places intents".into()]
        }
    );
    assert_eq!(
        verdict("sizes_without_overflow"),
        Verdict::Counterexample {
            broken: vec![Broken {
                name: "panic: attempt to multiply with overflow at src/lib.rs:20:9 in function Dip::lot_bps".into(),
                is_named: false,
                location: "src/lib.rs:20:9 in function Dip::lot_bps".into(),
            }]
        }
    );
}

#[test]
fn the_parser_reads_a_block_noise_and_trailer() {
    let text = "\
Checking harness proofs::h...
aborting path on assume(false) at file x line 1
Check 1: h.assertion.1
\t - Status: SUCCESS
\t - Description: \"mtx-verify: holds() after the step\"
\t - Location: src/prove.rs:10:5 in function step

Check 2: h.cover.1
\t - Status: UNSATISFIABLE
\t - Description: \"mtx-verify: cover: a step places none\"
\t - Location: src/prove.rs:12:5 in function step

Unwinding loop x iteration 5
CBMC appears to have run out of memory
SUMMARY:
 ** 0 of 2 failed

VERIFICATION:- FAILED
Verification Time: 12.5s
";
    let parsed = kani::parse(text);
    assert_eq!(parsed.checks.len(), 2);
    assert_eq!(parsed.checks[1].status, Status::Unsatisfiable);
    assert_eq!(parsed.checks[1].number, 2);
    assert!(parsed.checks[1].is_cover());
    assert!(parsed.is_out_of_memory);
    assert_eq!(parsed.verification_time_s, Some(12.5));
    assert_eq!(parsed.outcome, Some(Outcome::Failed));
}

#[test]
fn every_check_passing_and_both_covers_reached_is_proved() {
    let mut checks = covers(Status::Satisfied, Status::Satisfied);
    checks.push(check(
        "h.assertion.1",
        Status::Success,
        "mtx-verify: holds() after the step",
    ));
    checks.push(check(
        "h.assertion.2",
        Status::Unreachable,
        "attempt to add with overflow",
    ));
    let verdict = verdict::classify(Exit::Finished, &output(checks, Outcome::Successful));
    assert_eq!(verdict, Verdict::Proved);
}

#[test]
fn a_failure_is_a_counterexample_named_by_rule_or_panic() {
    let mut checks = covers(Status::Satisfied, Status::Satisfied);
    checks.push(check(
        "h.assertion.1",
        Status::Failure,
        "mtx-verify: rule: no new risk on the last step",
    ));
    checks.push(check(
        "h.arithmetic_overflow.1",
        Status::Failure,
        "attempt to add with overflow",
    ));
    // A real failure stands even when another check went undecided.
    checks.push(check(
        "h.assertion.3",
        Status::Error,
        "mtx-verify: holds() after the step",
    ));
    let verdict = verdict::classify(Exit::Finished, &output(checks, Outcome::Failed));
    let Verdict::Counterexample { broken } = verdict else {
        panic!("{verdict:?}");
    };
    assert_eq!(broken[0].name, "rule: no new risk on the last step");
    assert!(broken[0].is_named);
    assert_eq!(
        broken[1].name,
        "panic: attempt to add with overflow at src/lib.rs:1:1 in function f"
    );
    assert!(!broken[1].is_named);
}

#[test]
fn a_timeout_out_of_memory_error_or_unwinding_is_no_answer() {
    let passing = output(
        covers(Status::Satisfied, Status::Satisfied),
        Outcome::Successful,
    );
    assert_eq!(
        verdict::classify(Exit::TimedOut, &passing),
        Verdict::NoAnswer {
            reason: NoAnswer::TimedOut
        }
    );
    let mut oom = passing.clone();
    oom.is_out_of_memory = true;
    assert_eq!(
        verdict::classify(Exit::Finished, &oom),
        Verdict::NoAnswer {
            reason: NoAnswer::OutOfMemory
        }
    );
    for status in [Status::Error, Status::Undetermined, Status::Unknown] {
        let mut checks = covers(Status::Satisfied, Status::Satisfied);
        checks.push(check(
            "h.assertion.1",
            status,
            "mtx-verify: holds() after the step",
        ));
        let verdict = verdict::classify(Exit::Finished, &output(checks, Outcome::Failed));
        assert!(
            matches!(
                verdict,
                Verdict::NoAnswer {
                    reason: NoAnswer::Undecided { .. }
                }
            ),
            "{status:?}: {verdict:?}"
        );
    }
    let mut checks = covers(Status::Satisfied, Status::Satisfied);
    checks.push(check(
        "h.unwind.0",
        Status::Failure,
        "unwinding assertion loop 0",
    ));
    let verdict = verdict::classify(Exit::Finished, &output(checks, Outcome::Failed));
    assert!(
        matches!(
            verdict,
            Verdict::NoAnswer {
                reason: NoAnswer::Unwinding { .. }
            }
        ),
        "{verdict:?}"
    );
    // No verdict line at all (a build that failed) is no answer, not a pass.
    assert_eq!(
        verdict::classify(Exit::Finished, &kani::parse("error: could not compile")),
        Verdict::NoAnswer {
            reason: NoAnswer::NoResult
        }
    );
}

#[test]
fn an_unreachable_cover_is_vacuous() {
    let mut checks = covers(Status::Satisfied, Status::Unsatisfiable);
    checks.push(check(
        "h.assertion.1",
        Status::Success,
        "mtx-verify: holds() after the step",
    ));
    let verdict = verdict::classify(Exit::Finished, &output(checks, Outcome::Failed));
    assert_eq!(
        verdict,
        Verdict::Vacuous {
            unreachable: vec!["cover: a step places none".into()]
        }
    );
}

#[test]
fn the_harness_declarations_are_read_from_the_source() {
    let source = include_str!("../../../../bots/first-strategy/src/proofs.rs");
    let (domain, rules) = prove_step_arguments(source, "adds_no_risk_on_the_last_step").unwrap();
    assert_eq!(domain, "Domain::default()");
    assert_eq!(
        rules,
        "Rules { no_new_risk_on_last_step: true, ..Rules::default() }"
    );
    assert!(prove_step_arguments(source, "no_such_harness").is_none());
}

#[test]
fn the_list_reads_every_standard_harness() {
    let list = r#"{"kani-version":"0.68.0","file-version":"0.1",
        "standard-harnesses":{"src/proofs.rs":["proofs::a","proofs::b"]},
        "contract-harnesses":{},"contracts":[],"totals":{}}"#;
    assert_eq!(
        harnesses_listed(list).unwrap(),
        vec!["proofs::a", "proofs::b"]
    );
    assert_eq!(short_name("proofs::a"), "a");
}

fn harness(name: &str, verdict: Verdict, lines: Vec<String>) -> HarnessReport {
    HarnessReport {
        name: name.into(),
        verdict,
        time_s: 245.0,
        verification_time_s: Some(240.0),
        check_counts: BTreeMap::new(),
        checks: Vec::new(),
        domain: None,
        rules: None,
        values: if lines.is_empty() {
            Vec::new()
        } else {
            vec![lines]
        },
        values_error: None,
        values_time_s: None,
        log: PathBuf::from("x.log"),
    }
}

fn last_step_counterexample() -> Verdict {
    Verdict::Counterexample {
        broken: vec![Broken {
            name: "rule: no new risk on the last step".into(),
            is_named: true,
            location: "src/proofs.rs:1:1".into(),
        }],
    }
}

#[test]
fn without_values_the_verdict_stands_and_the_brief_says_how_to_get_them() {
    let mut harnesses = vec![
        harness("proofs::last", last_step_counterexample(), Vec::new()),
        harness("proofs::band", Verdict::Proved, Vec::new()),
    ];
    note_values_not_asked(&mut harnesses);
    assert!(
        harnesses[0]
            .values_error
            .as_deref()
            .unwrap()
            .contains("--harness last --values")
    );
    assert!(harnesses[1].values_error.is_none());
    let report = Report {
        bot: PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../bots/first-strategy"
        )),
        krate: "mtx-bot-first-strategy".into(),
        runner: Runner::Native,
        solver: None,
        timeout_min: 30,
        values_timeout_min: None,
        jobs: 1,
        harnesses,
    };
    let text = summary(&report);
    assert!(text.contains("last  counterexample"), "{text}");
    assert!(
        text.contains("(no concrete values: not extracted"),
        "{text}"
    );
    let brief = explain::brief(&report, &report.bot).unwrap();
    assert!(
        brief.contains("no concrete example was extracted"),
        "{brief}"
    );
    assert!(
        brief.contains("`mtx bot verify --harness last --values`"),
        "{brief}"
    );
    assert!(brief.contains("`rule: no new risk on the last step`: on the session's last step"));
    assert!(
        brief.contains("struct BuyTheDip"),
        "the step's source is in the brief"
    );
}

#[test]
fn the_summary_is_one_line_a_harness_then_the_values() {
    let report = Report {
        bot: PathBuf::from("/bot"),
        krate: "bot".into(),
        runner: Runner::Native,
        solver: None,
        timeout_min: 30,
        values_timeout_min: Some(30),
        jobs: 2,
        harnesses: vec![
            harness(
                "proofs::band",
                Verdict::NoAnswer {
                    reason: NoAnswer::TimedOut,
                },
                Vec::new(),
            ),
            harness(
                "proofs::last",
                Verdict::Counterexample {
                    broken: vec![Broken {
                        name: "rule: no new risk on the last step".into(),
                        is_named: true,
                        location: "src/proofs.rs:1:1".into(),
                    }],
                },
                vec!["broken NewRiskOnLastStep".into()],
            ),
        ],
    };
    let text = summary(&report);
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with("band  no answer"), "{text}");
    assert!(lines[0].ends_with("timed out"), "{text}");
    assert!(lines[1].starts_with("last  counterexample"), "{text}");
    assert!(
        lines[1].ends_with("rule: no new risk on the last step"),
        "{text}"
    );
    assert!(text.contains("    broken NewRiskOnLastStep"), "{text}");
    assert_eq!(summary(&report), text);
}
