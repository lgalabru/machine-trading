//! Declarative strategies: definitions an operator commits, applied to a
//! running runtime.
//!
//! A [`Definition`] is a strategy as `add` takes it ([`AddStrategy`]), with
//! the SHA-256 of the component build it must run. An operator keeps one
//! file per strategy under version control, next to the reasons for its
//! mandate; an apply ([`plan`]) compares each with the spec the runtime
//! keeps ([`crate::control::Command::Spec`]) and says what to send:
//!
//! - **Add** a defined strategy the runtime doesn't run.
//! - **Upgrade** one whose spec matches but whose component differs: it
//!   keeps its state and restarts on the new build.
//! - **Mandate** one whose only difference is its mandate: it restarts
//!   under the new one, keeping its key, state and component.
//! - **Replace** one whose spec differs otherwise (its pools, its key, its
//!   market): removed, then added. This ends the strategy and forgets its
//!   state, so an applier sends it only when its operator allows it.
//! - **Unchanged**, and **Unmanaged**: a strategy running without a
//!   definition is left alone. Removing it is the operator's act.
//!
//! What a plan never touches: whether a strategy runs (`run` is applied at
//! add only, so a strategy the enforcer or its operator paused stays
//! paused), and fee budgets ([`Definition::fee_budget_lamports`] is checked
//! against the runtime's, never written: raising a budget is a capital
//! decision with its own command, `risk_configure`).

use serde::{Deserialize, Serialize};

use crate::control::{AddStrategy, Command};

/// Definitions one apply takes at most: the runtime runs 32 strategies at
/// most (`STRATEGIES_MAX` in the runtime), and an operator's file set
/// rarely holds more than it runs.
pub const DEFINITIONS_MAX: usize = 64;
/// A definition file's size at most: an `add` with an inline mandate and a
/// reactive pools spec is a few kilobytes; the control protocol's message
/// bound ([`crate::control::MESSAGE_BYTES_MAX`]) caps what can be sent.
pub const DEFINITION_BYTES_MAX: usize = crate::control::MESSAGE_BYTES_MAX;
/// A SHA-256 in hex.
const SHA256_HEX_CHARS: usize = 64;

/// A strategy as committed: what to add, and which build must run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    /// The strategy, as `add` takes it. Its `component` is where the host
    /// keeps the build; the build itself is named by `component_sha256`.
    pub strategy: AddStrategy,
    /// The SHA-256, in lowercase hex, of the component it must run: an
    /// applier refuses a file at `strategy.component` with other bytes.
    pub component_sha256: String,
    /// The fee budget, in lamports, its operator approved for it: compared
    /// with the runtime's, reported when they differ, never applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fee_budget_lamports: Option<u64>,
}

impl Definition {
    /// Read a definition from its file's bytes, bounded and validated.
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() > DEFINITION_BYTES_MAX {
            return Err(format!(
                "a definition is {} bytes, past {DEFINITION_BYTES_MAX}",
                bytes.len()
            ));
        }
        let definition: Self = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        definition.validate()?;
        Ok(definition)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.strategy.name.is_empty() {
            return Err("a definition names its strategy".into());
        }
        if !is_sha256_hex(&self.component_sha256) {
            return Err(format!(
                "{}: component_sha256 must be {SHA256_HEX_CHARS} lowercase hex digits",
                self.strategy.name
            ));
        }
        self.strategy
            .mandate
            .validate()
            .map_err(|e| format!("{}: {e}", self.strategy.name))
    }
}

fn is_sha256_hex(text: &str) -> bool {
    text.len() == SHA256_HEX_CHARS
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A strategy the runtime runs, as `spec` answers it.
#[derive(Debug, Clone, PartialEq)]
pub struct Running {
    pub strategy: AddStrategy,
    pub component_sha256: String,
}

/// A part of an [`AddStrategy`] two specs can differ in. `component` and
/// `run` are not among them: the build is compared by its hash, and
/// whether a strategy runs is its operator's and enforcer's to say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Field {
    Mandate,
    Keypair,
    Exchange,
    Symbol,
    SlotsPerStep,
    CloseOnBreach,
    Shadow,
    Pools,
    Family,
    Pending,
}

impl Field {
    pub fn as_str(self) -> &'static str {
        match self {
            Field::Mandate => "mandate",
            Field::Keypair => "keypair",
            Field::Exchange => "exchange",
            Field::Symbol => "symbol",
            Field::SlotsPerStep => "slots_per_step",
            Field::CloseOnBreach => "close_on_breach",
            Field::Shadow => "shadow",
            Field::Pools => "pools",
            Field::Family => "family",
            Field::Pending => "pending",
        }
    }
}

/// Where `defined` and `running` differ, for two specs of one name.
pub fn differences(defined: &AddStrategy, running: &AddStrategy) -> Vec<Field> {
    assert_eq!(defined.name, running.name, "one strategy's two specs");
    let checks = [
        (Field::Mandate, defined.mandate == running.mandate),
        (Field::Keypair, defined.keypair == running.keypair),
        (Field::Exchange, defined.exchange == running.exchange),
        (Field::Symbol, defined.symbol == running.symbol),
        (
            Field::SlotsPerStep,
            defined.slots_per_step == running.slots_per_step,
        ),
        (
            Field::CloseOnBreach,
            defined.close_on_breach == running.close_on_breach,
        ),
        (Field::Shadow, defined.shadow == running.shadow),
        (Field::Pools, defined.pools == running.pools),
        (Field::Family, defined.family == running.family),
        (Field::Pending, defined.pending == running.pending),
    ];
    checks
        .into_iter()
        .filter(|(_, same)| !same)
        .map(|(field, _)| field)
        .collect()
}

/// What an apply does to one strategy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Add { name: String },
    Upgrade { name: String },
    Mandate { name: String },
    Replace { name: String, fields: Vec<Field> },
    Unchanged { name: String },
    Unmanaged { name: String },
}

impl Step {
    pub fn name(&self) -> &str {
        match self {
            Step::Add { name }
            | Step::Upgrade { name }
            | Step::Mandate { name }
            | Step::Replace { name, .. }
            | Step::Unchanged { name }
            | Step::Unmanaged { name } => name,
        }
    }

    /// Whether it ends a strategy and forgets its state.
    pub fn is_destructive(&self) -> bool {
        matches!(self, Step::Replace { .. })
    }

    /// The commands that carry it out, in order, for `definition` (the
    /// step's own; `None` only for an unmanaged strategy).
    pub fn commands(&self, definition: Option<&Definition>) -> Vec<Command> {
        let definition = || definition.expect("a managed step has its definition");
        match self {
            Step::Unchanged { .. } | Step::Unmanaged { .. } => Vec::new(),
            Step::Add { .. } => vec![Command::Add(definition().strategy.clone())],
            Step::Upgrade { name } => vec![Command::Upgrade {
                name: name.clone(),
                component: definition().strategy.component.clone(),
            }],
            Step::Mandate { name } => vec![Command::Mandate {
                name: name.clone(),
                mandate: definition().strategy.mandate.clone(),
            }],
            Step::Replace { name, .. } => vec![
                Command::Remove { name: name.clone() },
                Command::Add(definition().strategy.clone()),
            ],
        }
    }
}

/// What to do to bring `running` to `definitions`: one step a defined
/// strategy, in the definitions' order, then one a strategy running
/// without a definition, by name. Refused for more than
/// [`DEFINITIONS_MAX`] definitions or two of one name.
pub fn plan(
    definitions: &[Definition],
    running: &std::collections::BTreeMap<String, Running>,
) -> Result<Vec<Step>, String> {
    if definitions.len() > DEFINITIONS_MAX {
        return Err(format!(
            "{} definitions, past {DEFINITIONS_MAX}",
            definitions.len()
        ));
    }
    let mut names = std::collections::BTreeSet::new();
    let mut steps = Vec::with_capacity(definitions.len() + running.len());
    for definition in definitions {
        let name = &definition.strategy.name;
        if !names.insert(name.as_str()) {
            return Err(format!("two definitions of {name}"));
        }
        steps.push(step(definition, running.get(name)));
    }
    for name in running.keys() {
        if !names.contains(name.as_str()) {
            steps.push(Step::Unmanaged { name: name.clone() });
        }
    }
    assert_eq!(
        steps.len(),
        names.len()
            + running
                .keys()
                .filter(|n| !names.contains(n.as_str()))
                .count(),
        "one step a strategy"
    );
    Ok(steps)
}

fn step(definition: &Definition, running: Option<&Running>) -> Step {
    let name = definition.strategy.name.clone();
    let Some(running) = running else {
        return Step::Add { name };
    };
    let fields = differences(&definition.strategy, &running.strategy);
    let same_build = definition.component_sha256 == running.component_sha256;
    match (fields.as_slice(), same_build) {
        ([], true) => Step::Unchanged { name },
        ([], false) => Step::Upgrade { name },
        ([Field::Mandate], true) => Step::Mandate { name },
        _ => Step::Replace { name, fields },
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn strategy(name: &str) -> AddStrategy {
        let mandate: crate::Mandate = serde_json::from_value(serde_json::json!({
            "version": "v0.3.0",
            "universe": [{"instrument": "phoenix:perp:SOL", "max_position": 1.0}],
            "limits": {"max_drawdown_usd": 5.0}
        }))
        .expect("a mandate");
        AddStrategy {
            name: name.into(),
            component: format!("/components/{SHA_A}.wasm").into(),
            mandate,
            keypair: "/keys/a.json".into(),
            exchange: Default::default(),
            symbol: "SOL".into(),
            slots_per_step: 1,
            run: true,
            close_on_breach: false,
            shadow: false,
            pools: None,
            family: None,
            pending: None,
        }
    }

    fn defined(name: &str, sha: &str) -> Definition {
        Definition {
            strategy: strategy(name),
            component_sha256: sha.into(),
            fee_budget_lamports: Some(20_000_000),
        }
    }

    fn running(strategy: AddStrategy, sha: &str) -> (String, Running) {
        (
            strategy.name.clone(),
            Running {
                strategy,
                component_sha256: sha.into(),
            },
        )
    }

    #[test]
    fn each_strategy_gets_the_least_disruptive_step() {
        let mut paused = strategy("same");
        paused.run = false;
        let mut new_mandate = strategy("mandate");
        new_mandate.mandate.limits.max_drawdown_usd = Some(9.0);
        let mut new_key = strategy("replace");
        new_key.keypair = "/keys/b.json".into();
        let runtime: BTreeMap<_, _> = [
            running(paused, SHA_A),
            running(strategy("upgrade"), SHA_B),
            running(new_mandate, SHA_A),
            running(new_key, SHA_A),
            running(strategy("by-hand"), SHA_A),
        ]
        .into_iter()
        .collect();
        let definitions: Vec<_> = ["new", "same", "upgrade", "mandate", "replace"]
            .into_iter()
            .map(|name| defined(name, SHA_A))
            .collect();
        let steps = plan(&definitions, &runtime).unwrap();
        assert_eq!(
            steps,
            vec![
                Step::Add { name: "new".into() },
                // Paused by its operator: `run` is never compared.
                Step::Unchanged {
                    name: "same".into()
                },
                Step::Upgrade {
                    name: "upgrade".into()
                },
                Step::Mandate {
                    name: "mandate".into()
                },
                Step::Replace {
                    name: "replace".into(),
                    fields: vec![Field::Keypair]
                },
                Step::Unmanaged {
                    name: "by-hand".into()
                },
            ]
        );
        assert_eq!(
            steps.iter().filter(|s| s.is_destructive()).count(),
            1,
            "only a replace ends a strategy"
        );
        let replace = &steps[4];
        let commands = replace.commands(Some(&definitions[4]));
        assert!(matches!(commands[0], Command::Remove { .. }));
        assert!(matches!(commands[1], Command::Add(_)));
        assert!(
            steps[5].commands(None).is_empty(),
            "unmanaged is left alone"
        );
    }

    #[test]
    fn a_mandate_and_a_build_changed_together_replace() {
        let mut changed = strategy("both");
        changed.mandate.limits.max_drawdown_usd = Some(9.0);
        let runtime: BTreeMap<_, _> = [running(changed, SHA_B)].into_iter().collect();
        assert_eq!(
            plan(&[defined("both", SHA_A)], &runtime).unwrap(),
            vec![Step::Replace {
                name: "both".into(),
                fields: vec![Field::Mandate]
            }]
        );
    }

    #[test]
    fn duplicate_names_too_many_and_bad_hashes_are_refused() {
        let runtime = BTreeMap::new();
        assert!(plan(&[defined("a", SHA_A), defined("a", SHA_A)], &runtime).is_err());
        let many: Vec<_> = (0..=DEFINITIONS_MAX)
            .map(|i| defined(&format!("s{i}"), SHA_A))
            .collect();
        assert!(plan(&many, &runtime).is_err());
        assert_eq!(
            plan(&many[..DEFINITIONS_MAX], &runtime).unwrap().len(),
            DEFINITIONS_MAX
        );
        for bad in ["", "AAAA", &SHA_A[1..], &format!("{}g", &SHA_A[1..])] {
            let mut definition = defined("a", SHA_A);
            definition.component_sha256 = bad.into();
            assert!(definition.validate().is_err(), "{bad}");
        }
        let text = serde_json::to_vec(&defined("a", SHA_A)).unwrap();
        assert_eq!(Definition::parse(&text).unwrap(), defined("a", SHA_A));
        assert!(Definition::parse(&vec![b' '; DEFINITION_BYTES_MAX + 1]).is_err());
        assert!(Definition::parse(br#"{"strategy": {}, "extra": 1}"#).is_err());
    }
}
