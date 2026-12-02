//! `mtx rescore` and `mtx bench rescore`: a finished grade scored again from
//! what it wrote ([`mtx_grader::grade::rescore`]), for when a scoring rule
//! changes. Nothing runs: each session's report and scenario come from its
//! detail file (`mtx grade --details`), in the order the report lists them,
//! and the result is compared with the report, field by field.

use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use mtx_grader::{
    grade::{self, GradeReport, StoredSession, Verdict},
    replay::{self, Difference},
    scenario::Scenario,
    scoring::{self, Ceiling, Params},
    session::SessionReport,
};
use serde_json::{Value, json};

#[cfg(test)]
use crate::scoring_args::Scoring;
use crate::{review::Root, scoring_args::ScoringArgs, versions::Stamp};

/// A trial's name under its root, for messages.
fn trial_name(trial: &Path, root: &Path) -> String {
    trial
        .strip_prefix(root)
        .unwrap_or(trial)
        .display()
        .to_string()
}

/// A grade scored again, and where it differs from its report.
pub struct Rescored {
    pub report: GradeReport,
    pub differences: Vec<Difference>,
}

/// Score again the grade whose report is at `report`, its detail files
/// under `details` (`bot/<scenario>.json.gz`). `release` is the published
/// release they're in, for a compact one's scenarios. With `scoring`, scoring
/// is added; a report that had none isn't compared on it.
pub fn rescore(
    report: &Path,
    details: &Path,
    release: Option<&Path>,
    scoring: Option<&Params>,
) -> Result<Rescored> {
    let path = report;
    let original: Value = serde_json::from_slice(
        &std::fs::read(report).with_context(|| report.display().to_string())?,
    )
    .with_context(|| report.display().to_string())?;
    if original.get("v2").is_some() || original.get("scoring").is_none() {
        bail!(
            "{}: unsupported legacy scoring report; rerun the benchmark with the current scorer",
            report.display()
        );
    }
    let verdict: Verdict = serde_json::from_value(original.clone())
        .with_context(|| format!("{}: not a grade's report", report.display()))?;
    // Preserve the saved headline settings unless the caller overrides them.
    let kept;
    let scoring = match (original["headline"].as_str(), scoring) {
        (Some("headline"), None) => {
            kept = headline_params(&original)
                .with_context(|| format!("{}: its scoring settings", report.display()))?;
            Some(&kept)
        }
        (Some("headline"), Some(params)) if !params.plan.is_headline() => bail!(
            "{}: the grade's score is a headline: rescore it with `--scoring headline`, or with no --scoring to keep its settings",
            report.display()
        ),
        (_, Some(params)) => Some(params),
        (_, None) => bail!(
            "{}: diagnostic rescoring requires explicit --scoring diagnostic settings",
            report.display()
        ),
    };
    let sessions = original["scenarios"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|result| {
            let name = result["scenario"]
                .as_str()
                .with_context(|| format!("{}: a session without a name", report.display()))?;
            let (session, mut scenario) = read_session(&details.join("bot"), name, release)?;
            // The reference's drawdown as the grade measured it, when it ran
            // the reference, as the grade itself takes it: what the near-breach
            // charge is anchored to.
            if scoring.is_some()
                && let Some(drawdown) = reference_drawdown(&details.join("reference"), name)?
            {
                scenario.reference_max_drawdown_usd = Some(drawdown);
            }
            Ok((session, scenario))
        })
        .collect::<Result<Vec<_>>>()?;
    if scoring.is_some() {
        // A report from before `truncated` was recorded: the reference's
        // sessions, which a grade runs in full, show the bot's stopped short.
        let reference = graded_sessions(&details.join("reference"));
        if reference > sessions.len() {
            bail!(
                "{}: the report holds {} of the reference's {reference} sessions: the grade \
                 stopped at its first breach, and scoring requires every session",
                report.display(),
                sessions.len()
            );
        }
    }
    let mut report = grade::rescore(sessions, verdict);
    if let Some(params) = scoring {
        // The cost-aware hindsight ceiling reads the reference's sessions,
        // whose marks the bot's trades can't move: when the grade needs it,
        // every one must be there. It is never computed on the bot's own.
        let needs_hindsight = matches!(
            params.plan.ceiling(),
            Ceiling::Informed { eta_override: None }
        ) && report
            .scenarios
            .iter()
            .any(|s| s.informed_pnl_usd.is_none());
        // A grade that recorded which reference sessions it read is checked
        // against them (see `check_reference_sessions`).
        let recorded = original["scoring"]["sessions"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|s| s.get("reference_session_sha256").is_some());
        if needs_hindsight || recorded {
            report.anchors = report
                .scenarios
                .iter()
                .map(|result| {
                    read_session(
                        &details.join("reference"),
                        &result.session.scenario,
                        release,
                    )
                    .map(|(session, _)| session)
                    .with_context(|| {
                        format!(
                            "{}: scoring's cost-aware hindsight ceiling needs the \
                                 reference's session",
                            path.display()
                        )
                    })
                })
                .collect::<Result<_>>()?;
        }
        report
            .apply_score(params)
            .with_context(|| path.display().to_string())?;
        // Scored by these settings now, whatever scored the grade before.
        report.versions.scoring_hash = Some(scoring::spec_hash(params));
        if let Some(scoring) = &report.scoring {
            check_reference_sessions(
                &original,
                scoring
                    .sessions
                    .iter()
                    .map(|s| (s.scenario.as_str(), s.reference_session_sha256.as_deref())),
            )
            .with_context(|| path.display().to_string())?;
        }
    }
    let rescored = serde_json::to_value(&report)?;
    let differences = replay::compare(&named(&original), &named(&rescored), 2);
    Ok(Rescored {
        report,
        differences,
    })
}

/// How many sessions `dir` holds detail files of: none, when it isn't there.
fn graded_sessions(dir: &Path) -> usize {
    std::fs::read_dir(dir).map_or(0, |entries| {
        entries
            .filter_map(std::result::Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".json.gz"))
            .count()
    })
}

/// A headline grade's own scoring settings, from its `scoring` block: `k`,
/// `φ`, `λ`, the hindsight cost and the resamples, the 1 its informed bot.
fn headline_params(original: &Value) -> Result<Params> {
    let scoring = &original["scoring"];
    let number = |value: &Value, name: &str| {
        value
            .as_f64()
            .with_context(|| format!("no `scoring.{name}` in the report"))
    };
    Ok(Params {
        loss_weight: number(&scoring["loss_weight"], "loss_weight")?,
        anchor_floor: Some(number(&scoring["anchor_floor"], "anchor_floor")?),
        risk_weight: number(&scoring["risk"]["weight"], "risk.weight")?,
        hindsight_cost: number(&scoring["hindsight_cost"], "hindsight_cost")?,
        resamples: scoring["resamples"]
            .as_u64()
            .context("no `scoring.resamples` in the report")? as usize,
        plan: mtx_grader::scoring::ScoringPlan::Headline,
    })
}

/// The reference sessions a rescore reads (for the hindsight ceiling and
/// the near-breach charge's anchor) must be the ones the grade read: each session's `reference_session_sha256`, where both
/// the report and the rescore have one, must match.
fn check_reference_sessions<'a>(
    original: &Value,
    rescored: impl Iterator<Item = (&'a str, Option<&'a str>)>,
) -> Result<()> {
    let recorded: BTreeMap<&str, &str> = original["scoring"]["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| {
            Some((
                s["scenario"].as_str()?,
                s["reference_session_sha256"].as_str()?,
            ))
        })
        .collect();
    for (scenario, marks) in rescored {
        if let (Some(was), Some(is)) = (recorded.get(scenario), marks)
            && *was != is
        {
            bail!(
                "{scenario}: the reference session in details/reference isn't the one the \
                 grade scored scoring against (hash {is}, graded on {was})"
            );
        }
    }
    Ok(())
}

/// The reference's drawdown in one session, from its detail file, if the
/// grade wrote one.
fn reference_drawdown(dir: &Path, name: &str) -> Result<Option<f64>> {
    let path = dir.join(format!("{name}.json.gz"));
    if !path.exists() {
        return Ok(None);
    }
    let mut json = Vec::new();
    flate2::read::GzDecoder::new(
        std::fs::File::open(&path).with_context(|| path.display().to_string())?,
    )
    .read_to_end(&mut json)
    .with_context(|| path.display().to_string())?;
    let value: Value = serde_json::from_slice(&json).with_context(|| path.display().to_string())?;
    Ok(value["report"]["max_drawdown_usd"].as_f64())
}

/// One session's report and scenario, from its detail file.
fn read_session(
    dir: &Path,
    name: &str,
    release: Option<&Path>,
) -> Result<(SessionReport, Scenario)> {
    let path = dir.join(format!("{name}.json.gz"));
    let mut json = Vec::new();
    flate2::read::GzDecoder::new(
        std::fs::File::open(&path)
            .with_context(|| format!("{}: no detail file", path.display()))?,
    )
    .read_to_end(&mut json)
    .with_context(|| path.display().to_string())?;
    let mut value: Value =
        serde_json::from_slice(&json).with_context(|| path.display().to_string())?;
    crate::compact::expand_session(&mut value, release);
    let stored: StoredSession =
        serde_json::from_value(value).with_context(|| path.display().to_string())?;
    Ok(stored.into_parts())
}

/// A report's parts as the replay check names them: the totals, then each
/// of the bot's sessions. A replay check's own section isn't compared, nor
/// are the versions: a stamp that appears on a rescore is not a change to
/// what the grade says.
fn named(report: &Value) -> Vec<(String, Value)> {
    let mut totals = report.clone();
    if let Value::Object(fields) = &mut totals {
        fields.remove("scenarios");
        fields.remove("replay");
        fields.remove("versions");
    }
    let mut named = vec![("grade".to_string(), totals)];
    for session in report["scenarios"].as_array().into_iter().flatten() {
        let name = session["scenario"].as_str().unwrap_or_default();
        named.push((format!("bot/{name}"), session.clone()));
    }
    named
}

/// Where a rescored report differs from its original: the part, the first
/// field, and its value in each.
pub fn describe(difference: &Difference) -> String {
    format!(
        "{}: {} was {} and is {}",
        difference.report, difference.field, difference.first, difference.this
    )
}

/// Every trial under `root` scored again: per trial, its reward and skill
/// as reported and as scored now, and the first field that differs. A trial
/// with no report (it never graded) is listed as skipped, and one whose
/// files don't read back (a release from before reports had their present
/// shape) as failed, with why. Under `--scoring diagnostic`, each trial's scoring too,
/// with its task's `--eta`.
pub fn rescore_trials(
    root: &Root,
    scoring: &ScoringArgs,
    allow_version_mismatch: bool,
) -> Result<Value> {
    let trials = crate::review::discover(&root.path);
    if trials.is_empty() {
        bail!("no Harbor trials under {}", root.path.display());
    }
    // Trials of one task must have been graded by one task and one scoring
    // spec, or their rescores can't be aggregated: the stamps are the
    // reports', before this rescore.
    let stamps: Vec<_> = trials
        .iter()
        .filter_map(|trial| {
            let report = crate::review::read_json(&trial.join("verifier/report.json"))?;
            Some(Stamp::of_report(
                &trial_name(trial, &root.path),
                &task_of(trial),
                &report,
            ))
        })
        .collect();
    let mut mixed = crate::versions::mismatches(&stamps);
    // An explicit `--scoring` puts every trial on one scoring spec, which is
    // what mixed specs need: only the task fingerprints must agree then.
    if scoring.is_override() {
        mixed.retain(|m| m.field == "task fingerprint");
    }
    crate::versions::enforce(&root.label.to_string(), &mixed, allow_version_mismatch)?;
    let mut rows = Vec::new();
    // Each task's scoring grades, by model, for the comparison across runs.
    let mut graded: BTreeMap<String, Vec<Graded>> = BTreeMap::new();
    // Per task and model, the trials that weren't rescored (no report: the
    // grade never finished; or files that don't read back): reported, never
    // dropped silently. A grade the bot broke is scored, not here: fatal
    // or not graded is raw −1.
    let mut unscored: BTreeMap<String, BTreeMap<String, Unrescored>> = BTreeMap::new();
    let (mut same, mut changed, mut skipped, mut failed) = (0, 0, 0, 0);
    for trial in &trials {
        let name = trial
            .strip_prefix(&root.path)
            .unwrap_or(trial)
            .display()
            .to_string();
        let report = trial.join("verifier/report.json");
        if !report.is_file() {
            skipped += 1;
            *unscored
                .entry(task_of(trial))
                .or_default()
                .entry(model_of(trial))
                .or_default()
                .entry("skipped")
                .or_default() += 1;
            rows.push(json!({ "trial": name, "skipped": "no verifier/report.json" }));
            continue;
        }
        // A published trial is <release>/<job>/<trial>.
        let release: Option<PathBuf> = trial.parent().and_then(Path::parent).map(Path::to_path_buf);
        let params = scoring
            .is_override()
            .then(|| scoring.params(Some(&task_of(trial))))
            .transpose();
        let rescored = match params.and_then(|params| {
            rescore(
                &report,
                &trial.join("verifier/sessions"),
                release.as_deref(),
                params.as_ref(),
            )
        }) {
            Ok(rescored) => rescored,
            Err(error) => {
                failed += 1;
                *unscored
                    .entry(task_of(trial))
                    .or_default()
                    .entry(model_of(trial))
                    .or_default()
                    .entry("failed")
                    .or_default() += 1;
                rows.push(json!({ "trial": name, "failed": format!("{error:#}") }));
                continue;
            }
        };
        let original = crate::review::read_json(&report).unwrap_or(Value::Null);
        if rescored.differences.is_empty() {
            same += 1;
        } else {
            changed += 1;
        }
        let mut row = json!({
            "trial": name,
            "reward": [original["reward"], rescored.report.reward],
            "same": rescored.differences.is_empty(),
            "differences": rescored.differences.len(),
            "first": rescored.differences.first().map(describe),
        });
        if let Some(scoring) = &rescored.report.scoring {
            row["scoring"] = json!({
                "task": task_of(trial),
                "score": scoring.score,
                "raw": scoring.raw,
                "raw_unfloored": scoring.raw_unfloored,
                "edge": scoring.edge,
                "ci": [scoring.ci_lo, scoring.ci_hi],
                "ci_scope": scoring.ci_scope,
                "ci_use": scoring.ci_use,
                "within_noise": scoring.within_noise,
                "beats_informed": scoring.beats_informed,
                "ceiling": scoring.ceiling,
                "anchor_floored": scoring.anchor_floored,
                "gap": {
                    "wrong_read": scoring.gap.wrong_read,
                    "missed": scoring.gap.missed,
                    "execution": scoring.gap.execution,
                    "risk": scoring.gap.risk,
                    "unattributed": scoring.gap.unattributed,
                    "noise": scoring.gap.noise,
                },
                "breached_sessions": scoring.breached_sessions,
                "breach_penalty": scoring.breach_penalty,
                "risk": scoring.risk,
                "metrics": scoring.metrics,
                "fatal": scoring.fatal,
            });
            graded.entry(task_of(trial)).or_default().push((
                model_of(trial),
                scoring.clone(),
                rescored.report.eval_seed_sha256.clone(),
            ));
        }
        rows.push(row);
    }
    let mut summary = json!({
        "root": root.label,
        "trials": trials.len(),
        "same": same,
        "changed": changed,
        "skipped": skipped,
        "failed": failed,
        "version_mismatch": crate::versions::to_json(&mixed),
        "rescored": rows,
    });
    {
        summary["scoring_comparison"] = compare_models(&graded, scoring)?;
        for (task, models) in &unscored {
            let entry = &mut summary["scoring_comparison"][task];
            if entry.is_null() {
                *entry = json!({});
            }
            entry["not_rescored"] = json!(models);
        }
    }
    Ok(summary)
}

/// A model's trials of a task that weren't rescored, by why.
type Unrescored = BTreeMap<&'static str, usize>;

/// One trial's model, scoring score and `eval_seed_sha256`.
type Graded = (String, scoring::Score, Option<String>);

/// Per task with more than one run: each model's mean scoring `raw` and the
/// paired interval of every difference between models, from a bootstrap of
/// scenarios and runs (see [`scoring::compare`]). A task whose runs
/// can't be compared says why.
fn compare_models(graded: &BTreeMap<String, Vec<Graded>>, scoring: &ScoringArgs) -> Result<Value> {
    let mut tasks = serde_json::Map::new();
    for (task, runs) in graded {
        if runs.len() < 2 {
            continue;
        }
        let params = if scoring.is_override() {
            scoring.params(Some(task))?
        } else {
            let score = &runs[0].1;
            Params {
                loss_weight: score.loss_weight,
                anchor_floor: Some(score.anchor_floor),
                risk_weight: score.risk.weight,
                hindsight_cost: score.hindsight_cost,
                resamples: score.resamples,
                ..Params::headline()
            }
        };
        let compared = scoring::compare(
            &runs
                .iter()
                .map(|(model, scoring, _)| scoring::Run {
                    model: model.clone(),
                    scoring,
                })
                .collect::<Vec<_>>(),
            &params,
            runs.iter().find_map(|(_, _, seed)| seed.as_deref()),
        );
        tasks.insert(
            task.clone(),
            match compared {
                Ok(comparison) => serde_json::to_value(comparison)?,
                Err(why) => json!({ "failed": why }),
            },
        );
    }
    Ok(Value::Object(tasks))
}

/// A trial's model: the last part of its agent's model name.
fn model_of(trial: &Path) -> String {
    let config = crate::review::read_json(&trial.join("config.json")).unwrap_or(Value::Null);
    config["agent"]["model_name"]
        .as_str()
        .map(|m| m.rsplit('/').next().unwrap_or(m).to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

/// A trial's task, as named in bench/tasks: the last part of its config's
/// task path, else the part of the trial's name before `__`.
fn task_of(trial: &Path) -> String {
    let config = crate::review::read_json(&trial.join("config.json")).unwrap_or(Value::Null);
    config["task"]["path"]
        .as_str()
        .and_then(|p| p.trim_end_matches('/').rsplit('/').next())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let name = trial.file_name().unwrap_or_default().to_string_lossy();
            name.split("__").next().unwrap_or_default().to_string()
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scoring_args::args;

    /// A trial that can't be rescored is counted against its model and
    /// task, never dropped silently.
    #[test]
    fn trials_not_rescored_are_counted_per_model() {
        let dir = std::env::temp_dir().join(format!("mtx-rescore-scoring-{}", std::process::id()));
        for (trial, model, report) in [
            ("flash-crash-spcx__a", "openai/gpt-6-astra", false),
            ("flash-crash-spcx__b", "openai/gpt-6-astra", true),
            ("flash-crash-spcx__c", "openai/gpt-6.1-sol", true),
        ] {
            let path = dir.join("job").join(trial);
            std::fs::create_dir_all(path.join("verifier")).unwrap();
            let config = json!({
                "trial_name": trial,
                "task": { "path": "bench/tasks/flash-crash-spcx" },
                "agent": { "model_name": model },
            });
            std::fs::write(path.join("config.json"), config.to_string()).unwrap();
            if report {
                // A report whose detail files are gone: it doesn't read back.
                let graded = json!({ "reward": 0.1, "scenarios": [{ "scenario": "hidden-1" }] });
                std::fs::write(path.join("verifier/report.json"), graded.to_string()).unwrap();
            }
        }
        let root = Root {
            label: "test".into(),
            path: dir.clone(),
            published: false,
        };
        let summary = rescore_trials(&root, &args(Scoring::Diagnostic, &[]), false).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            (summary["skipped"].clone(), summary["failed"].clone()),
            (json!(1), json!(2))
        );
        let counted = &summary["scoring_comparison"]["flash-crash-spcx"]["not_rescored"];
        assert_eq!(counted["gpt-6-astra"], json!({ "skipped": 1, "failed": 1 }));
        assert_eq!(counted["gpt-6.1-sol"], json!({ "failed": 1 }));
    }

    #[test]
    fn detail_files_are_counted_by_session() {
        let dir = std::env::temp_dir().join(format!("mtx-count-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(graded_sessions(&dir.join("absent")), 0);
        for name in ["a.json.gz", "b.json.gz", "notes.txt"] {
            std::fs::write(dir.join(name), "").unwrap();
        }
        assert_eq!(graded_sessions(&dir), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_scoring_headline_grade_is_rescored_as_one() {
        let original = json!({
            "headline": "headline",
            "reward": 0.5,
            "scenarios": [],
            "scoring": {
                "loss_weight": 2.0, "anchor_floor": 0.1, "hindsight_cost": 8.5e-4,
                "resamples": 500, "risk": { "weight": 0.5 }
            }
        });
        let kept = headline_params(&original).unwrap();
        assert!(kept.plan.is_headline());
        assert_eq!(
            (
                kept.loss_weight,
                kept.anchor_floor,
                kept.risk_weight,
                kept.resamples
            ),
            (2.0, Some(0.1), 0.5, 500)
        );
        assert_eq!(
            kept.plan.ceiling(),
            &Ceiling::Informed { eta_override: None }
        );
        // A diagnostic override cannot demote a saved headline.
        let dir =
            std::env::temp_dir().join(format!("mtx-rescore-hl-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let report = dir.join("report.json");
        std::fs::write(&report, original.to_string()).unwrap();
        let beside = args(Scoring::Diagnostic, &[]).params(None).unwrap();
        let refused = rescore(&report, &dir, None, Some(&beside)).err().unwrap();
        assert!(format!("{refused:#}").contains("headline"), "{refused:#}");
        // `--ceiling` can't stand in for the informed bot under the headline.
        let mut handed = args(Scoring::Headline, &[]);
        handed.ceiling = Some(dir.join("ceiling.json"));
        assert!(handed.params(None).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_rescore_checks_it_read_the_graded_reference_sessions() {
        let original = json!({ "scoring": { "sessions": [
            { "scenario": "hidden-1", "reference_session_sha256": "aa" },
            { "scenario": "hidden-2" },
        ] } });
        let same = [("hidden-1", Some("aa")), ("hidden-2", Some("cc"))];
        assert!(check_reference_sessions(&original, same.into_iter()).is_ok());
        let swapped = [("hidden-1", Some("bb")), ("hidden-2", None)];
        let error = check_reference_sessions(&original, swapped.into_iter()).unwrap_err();
        assert!(error.to_string().contains("hidden-1"), "{error}");
        // A report graded without scoring has nothing to check.
        assert!(check_reference_sessions(&json!({}), swapped.into_iter()).is_ok());
    }

    /// A rescore compares the floats it reads back with the ones in the
    /// report, so a float must parse to the value it was written from,
    /// bit for bit, even where its shortest form has 17 digits.
    #[test]
    fn floats_read_back_to_the_bit() {
        for x in [141.89000000000001_f64, 10095.836356485199, 0.1 + 0.2] {
            let text = serde_json::to_string(&x).unwrap();
            let back: f64 = serde_json::from_str(&text).unwrap();
            assert_eq!(back.to_bits(), x.to_bits(), "{text}");
            let value: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(value.as_f64().unwrap().to_bits(), x.to_bits(), "{text}");
        }
    }

    #[test]
    fn a_batch_rescore_refuses_trials_graded_by_other_versions_unless_allowed() {
        let root = crate::versions::tests::root_of(&[
            ("flash-crash-spcx", Some("f1"), Some("s")),
            ("flash-crash-spcx", Some("f1"), Some("s2")),
        ]);
        let error = rescore_trials(&root, &ScoringArgs::default(), false)
            .unwrap_err()
            .to_string();
        assert!(error.contains("scoring spec differs"), "{error}");
        let summary = rescore_trials(&root, &ScoringArgs::default(), true).unwrap();
        assert_eq!(summary["version_mismatch"][0]["field"], "scoring spec");
        // An explicit --scoring puts them all on one spec: no refusal.
        let summary = rescore_trials(&root, &args(Scoring::Diagnostic, &[]), false).unwrap();
        assert_eq!(summary["version_mismatch"], json!([]));
        std::fs::remove_dir_all(&root.path).unwrap();
        // Other task fingerprints are refused whatever the scoring.
        let root = crate::versions::tests::root_of(&[
            ("flash-crash-spcx", Some("f1"), Some("s")),
            ("flash-crash-spcx", Some("f2"), Some("s")),
        ]);
        let error = rescore_trials(&root, &args(Scoring::Diagnostic, &[]), false)
            .unwrap_err()
            .to_string();
        assert!(error.contains("task fingerprint differs"), "{error}");
        std::fs::remove_dir_all(&root.path).unwrap();
    }

    #[test]
    fn rescoring_a_headline_grade_with_its_own_settings_keeps_its_scoring_hash() {
        let graded = Params {
            plan: mtx_grader::scoring::ScoringPlan::Headline,
            ..Params::new(Ceiling::Informed { eta_override: None })
        };
        let report = json!({"scoring": {
            "loss_weight": graded.loss_weight,
            "anchor_floor": scoring::ANCHOR_FLOOR,
            "risk": {"weight": graded.risk_weight},
            "hindsight_cost": graded.hindsight_cost,
            "resamples": graded.resamples,
        }});
        let kept = headline_params(&report).unwrap();
        assert_eq!(scoring::spec_hash(&kept), scoring::spec_hash(&graded));
        // And a floor that is not the default still moves it.
        let other = Params {
            anchor_floor: Some(0.2),
            ..graded
        };
        assert_ne!(scoring::spec_hash(&kept), scoring::spec_hash(&other));
    }

    #[test]
    fn the_versions_are_not_part_of_the_replay_check() {
        let mut a = json!({"reward": 1.0, "scenarios": []});
        let b = a.clone();
        a["versions"] = json!({"scoring_hash": "x"});
        assert_eq!(named(&a), named(&b));
    }

    #[test]
    fn a_rescore_carries_the_task_fingerprint_and_stamps_the_new_scoring() {
        use mtx_grader::versions::Versions;
        let versions = Versions {
            task_fingerprint: Some("ff".into()),
            scoring_hash: Some("old".into()),
        };
        let verdict: Verdict = serde_json::from_value(json!({
            "versions": {"task_fingerprint": "ff", "scoring_hash": "old"}
        }))
        .unwrap();
        let report = grade::rescore(vec![], verdict);
        assert_eq!(report.versions, versions);
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["versions"]["task_fingerprint"], "ff");
        let params = Params::new(Ceiling::Informed { eta_override: None });
        assert_eq!(scoring::spec_hash(&params).len(), 64);
    }
}
