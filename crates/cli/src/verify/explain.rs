//! The explanation: a coding agent, over ACP and read-only, explains the
//! verdicts mtx already decided. The verdicts are stated to it as facts; it
//! adds the reading of the code, never a verdict of its own.

use std::{io::Write as _, path::Path, process::Stdio};

use anyhow::{Context, Result, bail};

use super::{Report, verdict::Verdict};
use crate::{
    acp::{AgentClient, PermissionPolicy, TurnEvent},
    author::Agent,
    ui,
};

/// The most of the strategy's source put in the brief, in bytes: a strategy
/// file is a few kilobytes; the agent can read the rest itself.
const SOURCE_BYTES_MAX: usize = 64 * 1024;
/// The most of the explanation kept, in bytes: six short sections are a few
/// kilobytes; past this, the agent is rambling.
const EXPLANATION_BYTES_MAX: usize = 256 * 1024;

/// What the agent is told to write, section by section.
const GUIDE: &str = "\
Write only the explanation, in Markdown: no preamble and no narration of what you
are reading, since every word you write is printed and saved. Six sections, in order:

1. **Summary.** One sentence: what was checked and the overall result.
2. **In plain words.** What this means for the bot, as you would explain it to a
   five-year-old: no jargon.
3. **A concrete example.** For each counterexample, walk it through the step's code,
   line by line, using the actual values from the `mtx-verify:` lines. Give prices in
   human units when the scale allows (the perp's `scale` says how ticks map to
   dollars). When no values were extracted, walk the code path that breaks the rule
   with the inputs that reach it instead, say no concrete example was extracted, and
   give the command that extracts one. If there is no counterexample, say so and
   skip the walk-through.
4. **Precisely.** What is proven and within which bounds (the domain: prices, caps,
   steps, drawdown, the book). A timeout or out-of-memory never means safe: say so for
   any harness with no answer.
5. **What it doesn't cover.** Inputs outside the domain, profitability, and any rule
   the harnesses don't state.
6. **How to fix it.** A suggested code change for each counterexample, as a diff or a
   snippet. Do not apply it.

You are read-only. Read and search files with your read, search and list tools
only. Do not run shell commands and do not edit any file: each one is refused, and a
refusal ends your turn before you have written the explanation.";

/// What each named check means, after `mtx_kit::decide::rules` and
/// `mtx_kit::prove`, so the agent can explain a broken rule without values.
const RULES: &str = "\
What each named check means:

- `a step places at most LINES_PROVED lines`: one step places at most 4 intent lines
  (a quote is three, a target or a take one); the proof unrolls its loops that far.
- `holds() after the step`: the strategy's own invariant, `Strategy::holds`, is still
  true after the step.
- `rule: every price within the band of the mark`: every price on the perp (a take's
  limit, a resting order's price) is within the band's share of the mark, either way.
- `rule: no new risk on the last step`: on the session's last step (`now.is_last()`),
  nothing that could leave the account holding more, either way, than before it.
- `rule: no new risk without drawdown room`: with no drawdown room left
  (`now.drawdown_room()` is zero), the same.
- `panic: …`: the step (or the kit, called by it) panicked: an overflow, an `unwrap`
  or `expect` on nothing, an index out of range.
";

/// Ask `agent` to explain `report`; stream its text to stdout and save it to
/// `out`. The session runs in `workspace`, the directory holding the bot
/// and the kit: Claude Code asks before reading outside its session's
/// directory, and a refused request ends the turn.
pub fn explain(
    agent: Agent,
    report: &Report,
    bot: &Path,
    workspace: &Path,
    out: &Path,
) -> Result<()> {
    assert!(bot.starts_with(workspace), "the workspace holds the bot");
    let mut brief = brief(report, bot)?;
    brief.push_str(&format!(
        "\nThe bot is `{}`, inside your working directory `{}`, which also holds the kit \
         it depends on (the harness is `mtx_kit::prove::step`, in the kit's `prove.rs`).\n",
        bot.display(),
        workspace.display()
    ));
    let log = out.with_extension("agent.log");
    let name = agent.name();
    ui::start(format!("Starting {name} to explain"));
    let stderr: Stdio = std::fs::File::create(&log)
        .with_context(|| log.display().to_string())?
        .into();
    // Read-only: every permission the agent asks for (an edit, a command) is
    // refused. Claude Code's default mode asks for each; Codex's default
    // lets workspace edits through, so its session runs in its read-only
    // sandbox (`plan`). Claude Code's plan mode would hand the answer in as
    // a plan to approve instead of as text, so it stays in its default.
    let client =
        AgentClient::spawn_with_stderr(agent.command(None), PermissionPolicy::RejectAll, stderr)
            .with_context(|| agent.how_to_install())?;
    client.initialize().context("ACP initialize")?;
    let session = client
        .new_session(workspace, &[])
        .context("ACP session/new")?;
    if agent == Agent::Codex {
        client
            .request(
                "session/set_mode",
                serde_json::json!({ "sessionId": session, "modeId": "plan" }),
            )
            .context("ACP session/set_mode plan")?;
    }
    ui::done(format!("{name} connected"));
    let text = stream(&client, &session, &brief)?;
    std::fs::write(out, &text).with_context(|| out.display().to_string())?;
    eprintln!();
    ui::done(format!("explanation saved to {}", out.display()));
    Ok(())
}

/// One turn: its text streamed to stdout as it comes, and returned.
fn stream(client: &AgentClient, session: &str, brief: &str) -> Result<String> {
    let mut text = String::new();
    let mut stdout = std::io::stdout();
    for event in client.prompt(session, brief)? {
        match event {
            TurnEvent::Text(chunk) => {
                if text.len() + chunk.len() > EXPLANATION_BYTES_MAX {
                    bail!("the explanation ran past {EXPLANATION_BYTES_MAX} bytes");
                }
                // A closed stdout (a pipe to `head`) loses only the echo; the
                // file still gets the whole explanation.
                let _ = write!(stdout, "{chunk}");
                let _ = stdout.flush();
                text.push_str(&chunk);
            }
            TurnEvent::Thought(_) | TurnEvent::ToolCall { .. } => {}
            TurnEvent::Done(_) => break,
            TurnEvent::Failed(error) => return Err(error).context("the agent's turn failed"),
        }
    }
    if text.trim().is_empty() {
        bail!("the agent wrote no explanation");
    }
    Ok(text)
}

/// The prompt: the verdicts as facts, the counterexamples' lines, the
/// strategy's source, and the guide.
pub fn brief(report: &Report, bot: &Path) -> Result<String> {
    let mut brief = String::from(
        "You are explaining the result of a formal verification (Kani, a bounded model \
         checker) of a trading strategy's step. mtx ran it and decided the verdicts below. \
         They are facts: do not change, doubt or re-derive them, and do not claim more \
         than they say.\n\n## Verdicts\n\n",
    );
    for harness in &report.harnesses {
        brief.push_str(&format!(
            "- `{}`: **{}**{}. Domain: `{}`. Rules: `{}`.\n",
            harness.name,
            harness.verdict.label(),
            match harness.verdict.detail() {
                detail if detail.is_empty() => String::new(),
                detail => format!(" ({detail})"),
            },
            harness.domain.as_deref().unwrap_or("unknown"),
            harness.rules.as_deref().unwrap_or("unknown"),
        ));
    }
    brief.push_str("\n## Counterexamples\n\n");
    brief.push_str(&counterexamples(report));
    brief.push_str("\n## The strategy's source\n\n");
    brief.push_str(&strategy_source(bot)?);
    brief.push_str("\n## How the harness works\n\nEach harness proves one step of the strategy (`mtx_kit::prove::step`, in the kit's `prove.rs`): from any state where `holds()` is true, on any perp and moment in the domain, the step must not panic, must leave `holds()` true, and must keep the stated rules.\n\n");
    brief.push_str(RULES);
    brief.push_str("\n## Your task\n\n");
    brief.push_str(GUIDE);
    brief.push('\n');
    Ok(brief)
}

/// Each counterexample's values, or that none were extracted, why, and how
/// to get them: the explanation runs either way.
fn counterexamples(report: &Report) -> String {
    let mut text = String::new();
    for harness in &report.harnesses {
        if !matches!(harness.verdict, Verdict::Counterexample { .. }) {
            continue;
        }
        for (index, lines) in harness.values.iter().enumerate() {
            text.push_str(&format!(
                "`{}`, replay {}:\n```\n{}\n```\n",
                harness.name,
                index + 1,
                lines.join("\n")
            ));
        }
        if harness.values.is_empty() {
            text.push_str(&format!(
                "`{}`: no concrete example was extracted ({}). Explain the broken rule from the step's code and the rule's definition: which inputs reach the line that breaks it. Say that no concrete example was extracted, and that `mtx bot verify --harness {} --values` extracts one (it can take far longer than finding the counterexample).\n",
                harness.name,
                harness.values_error.as_deref().unwrap_or("no reason given"),
                super::short_name(&harness.name),
            ));
        }
    }
    if text.is_empty() {
        text.push_str("None.\n");
    }
    text
}

/// `src/lib.rs`, up to [`SOURCE_BYTES_MAX`].
fn strategy_source(bot: &Path) -> Result<String> {
    let path = bot.join("src/lib.rs");
    let text = std::fs::read_to_string(&path).with_context(|| path.display().to_string())?;
    let mut end = text.len().min(SOURCE_BYTES_MAX);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let cut = if end < text.len() {
        "\n// … cut: read the rest yourself\n"
    } else {
        ""
    };
    Ok(format!(
        "`src/lib.rs`:\n```rust\n{}{cut}```\n",
        &text[..end]
    ))
}
