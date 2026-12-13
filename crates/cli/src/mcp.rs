//! `mtx mcp`: serves one of `mtx-mcp`'s toolsets on stdio. The tools are
//! that crate's; what lives here is the author toolset's port, implemented
//! over [`crate::authoring`], which the CLI owns. See ADR 0013.

use std::path::PathBuf;

use clap::ValueEnum;
use mtx_mcp::bot::{BotConfig, BotTools};

/// Which tools `mtx mcp` serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Toolset {
    /// Making a benchmark task: an interview, its checklist, each step's
    /// procedure. Writes in this checkout.
    #[cfg(feature = "generate")]
    Author,
    /// Developing a bot against a task's practice set: its scenarios and
    /// mandates, and what practice runs' sessions did. Read-only.
    Bot,
}

impl Default for Toolset {
    /// The author tools where the CLI can author (a host build), else the
    /// bot tools: an agent's `mtx` built with `bot-tools` serves only those.
    fn default() -> Self {
        #[cfg(feature = "generate")]
        return Toolset::Author;
        #[cfg(not(feature = "generate"))]
        return Toolset::Bot;
    }
}

/// Serve `toolset` until the client disconnects.
pub async fn serve(
    toolset: Toolset,
    practice_dir: PathBuf,
    details_dir: PathBuf,
) -> anyhow::Result<()> {
    match toolset {
        #[cfg(feature = "generate")]
        Toolset::Author => {
            let tools = mtx_mcp::author::AuthorTools::new(
                author::Authoring {
                    root: crate::authoring::repo_root(),
                },
                env!("CARGO_PKG_VERSION"),
            );
            mtx_mcp::serve_stdio(tools).await?;
        }
        Toolset::Bot => {
            let tools = BotTools::new(
                BotConfig {
                    practice_dir,
                    details_dir,
                },
                env!("CARGO_PKG_VERSION"),
            );
            mtx_mcp::serve_stdio(tools).await?;
        }
    }
    Ok(())
}

#[cfg(feature = "generate")]
mod author {
    use std::path::PathBuf;

    use mtx_mcp::{
        ToolError,
        author::{Answer, Question, Scaffolded, StepView, TaskAuthoring, TaskSummary},
    };

    use crate::authoring::{self, Base, TaskSpec, TaskStep};

    /// Task authoring over a checkout.
    pub struct Authoring {
        pub root: PathBuf,
    }

    impl TaskAuthoring for Authoring {
        type Spec = TaskSpec;
        type Step = TaskStep;

        fn missing(&self, spec: &TaskSpec) -> Vec<Question> {
            spec.missing()
                .into_iter()
                .map(|field| Question {
                    field,
                    ask: authoring::QUESTIONS
                        .iter()
                        .find(|(f, _)| *f == field)
                        .map_or("", |(_, ask)| *ask),
                })
                .collect()
        }

        fn answer(&self, spec: &mut TaskSpec, answer: Answer) -> Result<(), ToolError> {
            match answer {
                Answer::Basics(basics) => {
                    let base: Base =
                        serde_json::from_value(serde_json::Value::String(basics.base.clone()))
                            .map_err(|_| {
                                ToolError::invalid(format!(
                                    "`{}` isn't a base: it is `shocks`, `making` or `arbitrage`.",
                                    basics.base
                                ))
                            })?;
                    spec.name = basics.name;
                    spec.title = basics.title;
                    spec.summary = basics.summary;
                    spec.base = Some(base);
                }
                Answer::Skill(skill) => {
                    spec.thesis = skill.thesis;
                    spec.wins = skill.wins;
                    spec.loses = skill.loses;
                    spec.regimes = skill.regimes;
                }
                Answer::Mandate(mandate) => {
                    spec.max_position = Some(mandate.max_position);
                    spec.max_drawdown_usd = Some(mandate.max_drawdown_usd);
                    spec.hidden_sessions = Some(mandate.hidden_sessions);
                }
            }
            Ok(())
        }

        fn problems(&self, spec: &TaskSpec) -> Vec<String> {
            spec.problems(&self.root)
        }

        fn scaffold(&self, spec: &TaskSpec) -> Result<Scaffolded, ToolError> {
            let out = authoring::scaffold(&self.root, spec)
                .map_err(|e| ToolError::invalid(format!("{e:#}")))?;
            let written = serde_json::from_value(out["written"].clone()).map_err(|e| {
                ToolError::unreadable(format!("what scaffolding wrote isn't a list of paths: {e}"))
            })?;
            Ok(Scaffolded {
                task: spec.name.trim().to_string(),
                written,
            })
        }

        fn status(&self, task: &str) -> Result<Vec<StepView<TaskStep>>, ToolError> {
            if !self
                .root
                .join("bench/tasks")
                .join(task)
                .join("task.toml")
                .is_file()
            {
                return Err(
                    ToolError::not_found(format!("No task `{task}` is in bench/tasks."))
                        .hint("Call `list_tasks` for the tasks, or `create_task` to create one."),
                );
            }
            let steps = authoring::status(&self.root, task)
                .map_err(|e| ToolError::unreadable(format!("{e:#}")))?;
            Ok(steps
                .into_iter()
                .map(|step| StepView {
                    id: step.id,
                    title: step.title.to_string(),
                    state: step.state,
                    detail: step.detail,
                    next: step.next,
                })
                .collect())
        }

        fn guide(&self, step: TaskStep) -> &'static str {
            authoring::guide_for(step)
        }

        fn tasks(&self) -> Vec<TaskSummary> {
            authoring::list(&self.root)
        }
    }

    #[cfg(test)]
    mod tests {
        use mtx_mcp::{
            ErrorKind,
            author::{Basics, MandateForm, TaskAuthoring},
        };

        use super::*;
        use crate::authoring::{ImplementationStep, TaskStep};

        fn authoring() -> Authoring {
            Authoring {
                root: crate::authoring::repo_root(),
            }
        }

        fn basics(base: &str) -> Basics {
            Basics {
                name: "funding-squeeze-spcx".into(),
                title: "Funding squeeze".into(),
                summary: "Trade SPCX perps through funding spikes.".into(),
                base: base.into(),
            }
        }

        #[test]
        fn a_form_base_becomes_the_specs_base() {
            let mut spec = TaskSpec::default();
            authoring()
                .answer(&mut spec, Answer::Basics(basics("making")))
                .unwrap();
            assert_eq!(spec.base, Some(Base::Making));
            assert_eq!(spec.name, "funding-squeeze-spcx");
            let error = authoring()
                .answer(&mut TaskSpec::default(), Answer::Basics(basics("momentum")))
                .unwrap_err();
            assert_eq!(error.kind, ErrorKind::InvalidArgument);
        }

        #[test]
        fn the_mandate_form_fills_every_mandate_field() {
            let mut spec = TaskSpec::default();
            let form = MandateForm {
                max_position: 70.0,
                max_drawdown_usd: 1000.0,
                hidden_sessions: 72,
            };
            authoring()
                .answer(&mut spec, Answer::Mandate(form))
                .unwrap();
            let missing: Vec<&str> = authoring().missing(&spec).iter().map(|q| q.field).collect();
            assert!(!missing.contains(&"max_position"));
            assert!(!missing.contains(&"max_drawdown_usd"));
            assert_eq!(spec.hidden_sessions, Some(72));
        }

        #[test]
        fn every_question_has_its_words() {
            let questions = authoring().missing(&TaskSpec::default());
            assert_eq!(questions.len(), authoring::QUESTIONS.len());
            assert!(questions.iter().all(|q| !q.ask.is_empty()));
        }

        #[test]
        fn status_of_an_unknown_task_is_not_found_and_of_a_real_one_has_steps() {
            let error = authoring().status("no-such-task").unwrap_err();
            assert_eq!(error.kind, ErrorKind::NotFound);
            let steps = authoring().status("flash-crash-nvda").unwrap();
            assert!(!steps.is_empty());
            let guide = authoring().guide(TaskStep::Implementation(
                ImplementationStep::ReferenceStrategy,
            ));
            assert!(!guide.is_empty());
        }

        #[test]
        fn a_step_reads_only_in_its_phase() {
            let step: TaskStep = serde_json::from_value(
                serde_json::json!({ "phase": "implementation", "step": "reference-strategy" }),
            )
            .unwrap();
            assert_eq!(
                step,
                TaskStep::Implementation(ImplementationStep::ReferenceStrategy)
            );
            assert!(
                serde_json::from_value::<TaskStep>(
                    serde_json::json!({ "phase": "publication", "step": "scenario-family" })
                )
                .is_err()
            );
        }
    }
}
