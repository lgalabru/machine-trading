//! `mtx live apply`: bring a running runtime to the strategy definitions
//! an operator commits ([`mtx_core::reconcile`]).
//!
//! Each definition's component is checked against its hash before anything
//! is sent. The plan is printed whatever happens; `--dry-run` stops there.
//! A replace (a strategy whose spec changed beyond its mandate or build)
//! ends the strategy and forgets its state, so it is sent only with
//! `--replace`. A strategy running without a definition is reported and
//! left alone.

use std::{
    collections::BTreeMap,
    io::Read as _,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use mtx_core::{
    control::{Command, Reply},
    reconcile::{DEFINITION_BYTES_MAX, DEFINITIONS_MAX, Definition, Running, Step},
};
use sha2::{Digest, Sha256};

/// A definition file's name ends so: a directory may hold its notes too.
pub const DEFINITION_SUFFIX: &str = ".strategy.json";
/// Entries read from one directory at most, definitions or not: a
/// directory of definitions holds a few dozen files.
const DIRECTORY_ENTRIES_MAX: usize = 1_024;

/// Read the definitions at `paths` (files, or directories of
/// `*.strategy.json`), check their builds, plan against the runtime at
/// `socket`, and carry the plan out unless `dry_run`.
pub fn apply(socket: &Path, paths: &[PathBuf], dry_run: bool, replace: bool) -> Result<()> {
    let definitions = read_definitions(paths)?;
    for definition in &definitions {
        check_component(definition)?;
    }
    let running = read_running(socket)?;
    let steps = mtx_core::reconcile::plan(&definitions, &running).map_err(anyhow::Error::msg)?;
    let by_name: BTreeMap<&str, &Definition> = definitions
        .iter()
        .map(|d| (d.strategy.name.as_str(), d))
        .collect();
    for step in &steps {
        println!("{}", describe(step));
    }
    report_budgets(socket, &definitions)?;
    if dry_run {
        return Ok(());
    }
    for step in &steps {
        if step.is_destructive() && !replace {
            println!("{}: not replaced without --replace", step.name());
            continue;
        }
        for command in step.commands(by_name.get(step.name()).copied()) {
            send(socket, &command)
                .with_context(|| format!("{}: {}", step.name(), describe(step)))?;
        }
    }
    Ok(())
}

fn describe(step: &Step) -> String {
    match step {
        Step::Add { name } => format!("{name}: add"),
        Step::Upgrade { name } => format!("{name}: upgrade its component"),
        Step::Mandate { name } => format!("{name}: replace its mandate"),
        Step::Replace { name, fields } => {
            let fields: Vec<&str> = fields.iter().map(|f| f.as_str()).collect();
            format!("{name}: replace (differs in {})", fields.join(", "))
        }
        Step::Unchanged { name } => format!("{name}: unchanged"),
        Step::Unmanaged { name } => format!("{name}: running without a definition, left alone"),
    }
}

/// Every definition at `paths`, in path order, at most
/// [`DEFINITIONS_MAX`].
fn read_definitions(paths: &[PathBuf]) -> Result<Vec<Definition>> {
    let mut files = Vec::new();
    for path in paths {
        if path.is_dir() {
            files.extend(definition_files(path)?);
        } else {
            files.push(path.clone());
        }
        if files.len() > DEFINITIONS_MAX {
            bail!("more than {DEFINITIONS_MAX} definitions");
        }
    }
    files
        .iter()
        .map(|file| {
            let bytes = read_bounded(file, DEFINITION_BYTES_MAX)?;
            Definition::parse(&bytes)
                .map_err(anyhow::Error::msg)
                .with_context(|| file.display().to_string())
        })
        .collect()
}

fn definition_files(directory: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let entries = std::fs::read_dir(directory).with_context(|| directory.display().to_string())?;
    for entry in entries.take(DIRECTORY_ENTRIES_MAX + 1) {
        let path = entry?.path();
        let is_definition = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(DEFINITION_SUFFIX));
        if is_definition {
            files.push(path);
        }
        if files.len() > DEFINITIONS_MAX {
            bail!(
                "{}: more than {DEFINITIONS_MAX} definitions",
                directory.display()
            );
        }
    }
    files.sort();
    Ok(files)
}

fn read_bounded(path: &Path, bytes_max: usize) -> Result<Vec<u8>> {
    let file = std::fs::File::open(path).with_context(|| path.display().to_string())?;
    let mut bytes = Vec::new();
    file.take(bytes_max as u64 + 1)
        .read_to_end(&mut bytes)
        .with_context(|| path.display().to_string())?;
    if bytes.len() > bytes_max {
        bail!("{}: past {bytes_max} bytes", path.display());
    }
    Ok(bytes)
}

/// Refuse a definition whose component file isn't the build it names.
/// The runtime reads the same path, so what is checked is what runs.
fn check_component(definition: &Definition) -> Result<()> {
    let path = &definition.strategy.component;
    let bytes = std::fs::read(path)
        .with_context(|| format!("{}: component {}", definition.strategy.name, path.display()))?;
    let found = hex(&Sha256::digest(&bytes));
    if found != definition.component_sha256 {
        bail!(
            "{}: {} hashes to {found}, not {}",
            definition.strategy.name,
            path.display(),
            definition.component_sha256
        );
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Each running strategy's spec, by name.
fn read_running(socket: &Path) -> Result<BTreeMap<String, Running>> {
    let Reply::Ok { strategies, .. } = request(socket, &Command::Status)? else {
        bail!("status answered something else");
    };
    let mut running = BTreeMap::new();
    for status in strategies {
        let command = Command::Spec {
            name: status.name.clone(),
        };
        let Reply::Spec {
            strategy,
            component_sha256,
        } = request(socket, &command)?
        else {
            bail!("{}: spec answered something else", status.name);
        };
        assert_eq!(strategy.name, status.name, "a spec is its own strategy's");
        running.insert(
            status.name,
            Running {
                strategy: *strategy,
                component_sha256,
            },
        );
    }
    Ok(running)
}

/// Say where a definition's approved fee budget and the runtime's differ.
/// Never written: a budget changes through `risk-configure`.
fn report_budgets(socket: &Path, definitions: &[Definition]) -> Result<()> {
    if definitions.iter().all(|d| d.fee_budget_lamports.is_none()) {
        return Ok(());
    }
    let Reply::Risk { risk } = request(socket, &Command::RiskStatus)? else {
        bail!("risk status answered something else");
    };
    for definition in definitions {
        let Some(approved) = definition.fee_budget_lamports else {
            continue;
        };
        let name = &definition.strategy.name;
        match risk.strategies.get(name) {
            Some(scope) if scope.limit_lamports == approved => {}
            Some(scope) => println!(
                "{name}: fee budget is {} lamports in the runtime, {approved} in its definition",
                scope.limit_lamports
            ),
            None => println!("{name}: no fee budget in the runtime, {approved} in its definition"),
        }
    }
    Ok(())
}

fn request(socket: &Path, command: &Command) -> Result<Reply> {
    mtx_core::control::request(socket, command)
        .with_context(|| format!("the runtime at {}", socket.display()))
}

fn send(socket: &Path, command: &Command) -> Result<()> {
    match request(socket, command)? {
        Reply::Error { error } => bail!("the runtime refused {}: {error}", command.kind().as_str()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_directory_yields_its_definitions_in_order_and_a_wrong_build_is_refused() {
        let dir = std::env::temp_dir().join(format!("mtx-apply-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let component = dir.join("bot.wasm");
        std::fs::write(&component, b"build").unwrap();
        let sha = hex(&Sha256::digest(b"build"));
        let definition = |name: &str, sha: &str| {
            serde_json::json!({
                "strategy": {
                    "name": name,
                    "component": component,
                    "mandate": {
                        "version": "v0.3.0",
                        "universe": [{"instrument": "phoenix:perp:SOL", "max_position": 1.0}],
                        "limits": {"max_drawdown_usd": 5.0}
                    },
                    "keypair": "/keys/a.json",
                    "symbol": "SOL",
                    "slots_per_step": 1
                },
                "component_sha256": sha
            })
        };
        std::fs::write(
            dir.join("b.strategy.json"),
            definition("b", &sha).to_string(),
        )
        .unwrap();
        std::fs::write(
            dir.join("a.strategy.json"),
            definition("a", &sha).to_string(),
        )
        .unwrap();
        std::fs::write(dir.join("NOTES.md"), "why").unwrap();
        let definitions = read_definitions(std::slice::from_ref(&dir)).unwrap();
        let names: Vec<_> = definitions
            .iter()
            .map(|d| d.strategy.name.as_str())
            .collect();
        assert_eq!(names, ["a", "b"]);
        assert!(check_component(&definitions[0]).is_ok());
        let wrong =
            Definition::parse(definition("c", &"0".repeat(64)).to_string().as_bytes()).unwrap();
        assert!(
            check_component(&wrong)
                .unwrap_err()
                .to_string()
                .contains("hashes to")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
