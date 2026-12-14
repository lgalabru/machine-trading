//! `mtx bot verify --init`: scaffold Kani proofs for a strategy crate, after
//! `bots/first-strategy`: a `kani::Arbitrary` for the exported strategy, three
//! `prove_step!` harnesses, the `proofs` module and the `cfg(kani)` lint.
//!
//! It reads the source as text, not as Rust: a strategy is one struct and
//! one `impl Strategy`, and what it can't read plainly it leaves to the
//! author with a comment, never a `todo!` that would fail a proof.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

/// The largest source file read, in bytes: a strategy is a few hundred
/// lines; a megabyte is far past any, and stops a runaway read.
const SOURCE_BYTES_MAX: u64 = 1 << 20;
/// The most fields drawn one by one. A strategy's state is a handful of
/// prices and flags; past this, a hand-written `any()` reads better.
const FIELDS_MAX: usize = 32;
/// The kit's units that implement `kani::Arbitrary` (crates/addons/kit/src/
/// decide/units.rs and market.rs), and Rust's primitives.
const DRAWABLE: &[&str] = &[
    "Price",
    "Size",
    "Money",
    "Position",
    "Pnl",
    "TokenAmount",
    "Fraction",
    "FinePrice",
    "Bps",
    "PerpId",
    "BookId",
    "PoolId",
    "ReserveId",
    "VenueId",
    "bool",
    "char",
    "u8",
    "u16",
    "u32",
    "u64",
    "u128",
    "usize",
    "i8",
    "i16",
    "i32",
    "i64",
    "i128",
    "isize",
];
/// What `cargo kani` needs Cargo to accept `cfg(kani)` without a warning.
const CHECK_CFG: &str = r#"unexpected_cfgs = { level = "warn", check-cfg = ["cfg(kani)"] }"#;

/// What `--init` wrote, for the message it prints.
#[derive(Debug)]
pub struct Scaffolded {
    pub strategy: String,
    pub proofs: PathBuf,
    /// Whether each field is drawn with `kani::any()`, or the author fills
    /// in a stub.
    pub is_field_by_field: bool,
}

/// Scaffold the proofs in the strategy crate at `dir`.
pub fn init(dir: &Path) -> Result<Scaffolded> {
    let src = dir.join("src");
    let proofs = src.join("proofs.rs");
    if proofs.exists() {
        bail!(
            "{} already exists: --init writes it only once, so it never overwrites proofs you wrote",
            proofs.display()
        );
    }
    let lib_path = src.join("lib.rs");
    let lib = read(&lib_path)?;
    let strategy = exported(&lib).with_context(|| {
        format!(
            "{} has no `mtx_kit::export!(Type)`: --init scaffolds proofs for a strategy component",
            lib_path.display()
        )
    })?;
    match watch(&lib, &strategy) {
        Some(watch) if watch == "Perp" || watch.ends_with("::Perp") => {}
        Some(watch) => bail!(
            "{strategy} watches `{watch}`, and the kit's proof harness (mtx_kit::prove) only supports a strategy that watches a `Perp` for now"
        ),
        None => bail!(
            "found no `impl Strategy for {strategy}` with `type Watch = …;` in {}",
            lib_path.display()
        ),
    }
    let fields = fields(&lib, &strategy);
    let lib = with_debug(&lib, &strategy)?;
    let lib = with_proofs_module(&lib);
    let manifest_path = dir.join("Cargo.toml");
    let manifest = with_check_cfg(&read(&manifest_path)?)?;
    let text = proofs_source(&strategy, fields.as_deref());
    std::fs::write(&proofs, text).with_context(|| proofs.display().to_string())?;
    std::fs::write(&lib_path, lib).with_context(|| lib_path.display().to_string())?;
    std::fs::write(&manifest_path, manifest)
        .with_context(|| manifest_path.display().to_string())?;
    Ok(Scaffolded {
        strategy,
        proofs,
        is_field_by_field: fields.is_some(),
    })
}

fn read(path: &Path) -> Result<String> {
    let size = std::fs::metadata(path)
        .with_context(|| path.display().to_string())?
        .len();
    if size > SOURCE_BYTES_MAX {
        bail!(
            "{} is {size} bytes, more than the {SOURCE_BYTES_MAX} --init reads",
            path.display()
        );
    }
    std::fs::read_to_string(path).with_context(|| path.display().to_string())
}

/// The type in `mtx_kit::export!(Type)`.
pub fn exported(source: &str) -> Option<String> {
    let after = source.split("export!(").nth(1)?;
    let name = after.split(')').next()?.trim();
    let is_ident = !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_');
    is_ident.then(|| name.to_string())
}

/// The `Watch` of `impl … Strategy for <strategy>`.
fn watch(source: &str, strategy: &str) -> Option<String> {
    let start = source
        .match_indices("impl ")
        .map(|(at, _)| at)
        .find(|&at| {
            let header = source[at..].split('{').next().unwrap_or_default();
            header.contains("Strategy for") && header.trim_end().ends_with(strategy)
        })?;
    let body = block(&source[start..])?;
    let after = body.split("type Watch").nth(1)?;
    let value = after.split(';').next()?.trim_start().strip_prefix('=')?;
    Some(value.trim().to_string())
}

/// The text from the first `{` in `text` to the brace that closes it.
fn block(text: &str) -> Option<&str> {
    let open = text.find('{')?;
    let mut depth: u32 = 0;
    for (at, c) in text[open..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                assert!(depth > 0, "a brace closes only what opened");
                depth -= 1;
                if depth == 0 {
                    return Some(&text[open..=open + at]);
                }
            }
            _ => {}
        }
    }
    None
}

/// Where `struct <strategy>` starts in `source`.
fn struct_at(source: &str, strategy: &str) -> Option<usize> {
    source
        .match_indices("struct ")
        .map(|(at, _)| at)
        .find(|&at| {
            let rest = &source[at + "struct ".len()..];
            rest.strip_prefix(strategy)
                .is_some_and(|after| after.starts_with([' ', '{', ';', '(', '<', '\n']))
        })
}

/// The strategy's named fields, if each is a type `kani::any()` draws
/// (a kit unit or a primitive, or an `Option` of one). `None` when the
/// struct is generic, a tuple, or has a field of any other type.
fn fields(source: &str, strategy: &str) -> Option<Vec<String>> {
    let at = struct_at(source, strategy)?;
    let header = &source[at..];
    let end = header.find(['{', ';', '(', '<'])?;
    match header.as_bytes()[end] {
        b';' => return Some(Vec::new()),
        b'{' => {}
        _ => return None,
    }
    let body = block(header)?;
    let inner = &body[1..body.len() - 1];
    let code: String = inner
        .lines()
        .map(|line| line.split("//").next().unwrap_or_default())
        .filter(|line| !line.trim_start().starts_with("#["))
        .collect::<Vec<_>>()
        .join("\n");
    let mut names = Vec::new();
    for field in code.split(',').map(str::trim).filter(|f| !f.is_empty()) {
        let (name, ty) = field.split_once(':')?;
        let name = name
            .trim()
            .trim_start_matches("pub(crate)")
            .trim_start_matches("pub");
        if !drawable(ty.trim()) || names.len() == FIELDS_MAX {
            return None;
        }
        names.push(name.trim().to_string());
    }
    Some(names)
}

fn drawable(ty: &str) -> bool {
    let ty = ty
        .strip_prefix("Option<")
        .and_then(|t| t.strip_suffix('>'))
        .unwrap_or(ty);
    DRAWABLE.contains(&ty)
}

/// `source` with `Debug` in the strategy's derive, which the harness needs
/// to print a counterexample's state.
fn with_debug(source: &str, strategy: &str) -> Result<String> {
    let at = struct_at(source, strategy).context("no struct for the exported strategy")?;
    let line_start = source[..at].rfind('\n').map_or(0, |n| n + 1);
    // The derive is among the attributes just above the struct.
    let attributes_start = source[..line_start]
        .lines()
        .rev()
        .take_while(|line| {
            let line = line.trim_start();
            line.starts_with("#[") || line.starts_with("///")
        })
        .map(|line| line.len() + 1)
        .sum::<usize>();
    let attributes = &source[line_start - attributes_start..line_start];
    if let Some(derive) = attributes.find("#[derive(") {
        let derive_at = line_start - attributes_start + derive;
        let list_end = source[derive_at..]
            .find(")]")
            .context("an unclosed derive")?;
        if source[derive_at..derive_at + list_end].contains("Debug") {
            return Ok(source.to_string());
        }
        let insert_at = derive_at + "#[derive(".len();
        return Ok(format!(
            "{}Debug, {}",
            &source[..insert_at],
            &source[insert_at..]
        ));
    }
    Ok(format!(
        "{}#[derive(Debug)]\n{}",
        &source[..line_start],
        &source[line_start..]
    ))
}

fn with_proofs_module(source: &str) -> String {
    let mut out = source.trim_end().to_string();
    out.push_str("\n\n#[cfg(kani)]\nmod proofs;\n");
    out
}

/// The manifest with `cfg(kani)` declared to the `unexpected_cfgs` lint.
fn with_check_cfg(manifest: &str) -> Result<String> {
    if manifest.contains("cfg(kani)") {
        return Ok(manifest.to_string());
    }
    if manifest.lines().any(|l| l.trim() == "[lints]") {
        bail!(
            "Cargo.toml has a [lints] table (perhaps `workspace = true`): add `[lints.rust] {CHECK_CFG}` where its lints are declared, then run --init again"
        );
    }
    if let Some(at) = manifest.find("[lints.rust]\n") {
        let after = at + "[lints.rust]\n".len();
        return Ok(format!(
            "{}{CHECK_CFG}\n{}",
            &manifest[..after],
            &manifest[after..]
        ));
    }
    Ok(format!(
        "{}\n\n# Kani (`cargo kani`, `mtx bot verify`) sets `cfg(kani)` for the strategy's proofs (src/proofs.rs).\n[lints.rust]\n{CHECK_CFG}\n",
        manifest.trim_end()
    ))
}

/// The proofs module: the strategy drawn from any state, and the three
/// harnesses.
fn proofs_source(strategy: &str, fields: Option<&[String]>) -> String {
    let any = match fields {
        Some(fields) => {
            let drawn: Vec<String> = fields
                .iter()
                .map(|f| format!("            {f}: kani::any(),\n"))
                .collect();
            if fields.is_empty() {
                format!("        {strategy}\n")
            } else {
                format!("        {strategy} {{\n{}        }}\n", drawn.concat())
            }
        }
        None => format!(
            "        // mtx bot verify --init could not draw this type field by field. Build\n\
             \x20       // it from `kani::any()` values, one for each field, so the proof\n\
             \x20       // starts from every state `holds()` admits; until then it proves\n\
             \x20       // only the default state.\n\
             \x20       <{strategy} as Default>::default()\n"
        ),
    };
    format!(
        "//! Kani proofs of the strategy's step (`mtx bot verify`, or `cargo kani`):\n\
         //! see `mtx_kit::prove`. Written by `mtx bot verify --init`; they are\n\
         //! yours to change.\n\
         \n\
         use mtx_kit::{{prelude::*, prove::Domain}};\n\
         \n\
         use super::{strategy};\n\
         \n\
         impl kani::Arbitrary for {strategy} {{\n\
         \x20   fn any() -> Self {{\n\
         {any}\
         \x20   }}\n\
         }}\n\
         \n\
         // Every step: no panic, `holds()` after it, and every price within 5%\n\
         // of the mark.\n\
         mtx_kit::prove_step! {{\n\
         \x20   fn never_panics_and_keeps_its_band for {strategy},\n\
         \x20   domain: Domain::default(),\n\
         \x20   rules: Rules {{ band: Some(pct(5)), ..Rules::default() }},\n\
         }}\n\
         \n\
         mtx_kit::prove_step! {{\n\
         \x20   fn adds_no_risk_on_the_last_step for {strategy},\n\
         \x20   domain: Domain::default(),\n\
         \x20   rules: Rules {{ no_new_risk_on_last_step: true, ..Rules::default() }},\n\
         }}\n\
         \n\
         mtx_kit::prove_step! {{\n\
         \x20   fn adds_no_risk_without_drawdown_room for {strategy},\n\
         \x20   domain: Domain::default(),\n\
         \x20   rules: Rules {{ no_new_risk_without_drawdown_room: true, ..Rules::default() }},\n\
         }}\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEEPER: &str = include_str!("../../../../bots/keeper-race/src/lib.rs");
    const KEEPER_MANIFEST: &str = include_str!("../../../../bots/keeper-race/Cargo.toml");

    fn crate_with(lib: &str, manifest: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mtx-verify-init-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/lib.rs"), lib).unwrap();
        std::fs::write(dir.join("Cargo.toml"), manifest).unwrap();
        dir
    }

    #[test]
    fn init_scaffolds_a_simple_strategy_field_by_field() {
        let dir = crate_with(KEEPER, KEEPER_MANIFEST);
        let done = init(&dir).unwrap();
        assert_eq!(done.strategy, "BuyAndCut");
        assert!(done.is_field_by_field);
        let proofs = std::fs::read_to_string(dir.join("src/proofs.rs")).unwrap();
        assert!(proofs.contains("start: kani::any(),"), "{proofs}");
        assert!(proofs.contains("cut: kani::any(),"), "{proofs}");
        for harness in [
            "never_panics_and_keeps_its_band",
            "adds_no_risk_on_the_last_step",
            "adds_no_risk_without_drawdown_room",
        ] {
            assert!(proofs.contains(&format!("fn {harness} for BuyAndCut")));
        }
        assert!(!proofs.contains("todo!"));
        let lib = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
        assert!(lib.contains("#[derive(Debug, Clone, Copy, Default)]\nstruct BuyAndCut"));
        assert!(lib.trim_end().ends_with("#[cfg(kani)]\nmod proofs;"));
        let manifest = std::fs::read_to_string(dir.join("Cargo.toml")).unwrap();
        assert!(manifest.contains("[lints.rust]\nunexpected_cfgs"));
        // A second run refuses rather than overwrite.
        let again = init(&dir).unwrap_err().to_string();
        assert!(again.contains("already exists"), "{again}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn init_refuses_a_strategy_that_watches_no_perp() {
        let lib = KEEPER.replace("type Watch = Perp;", "type Watch = Book;");
        let dir = crate_with(&lib, KEEPER_MANIFEST);
        let refused = init(&dir).unwrap_err().to_string();
        assert!(refused.contains("only supports"), "{refused}");
        assert!(!dir.join("src/proofs.rs").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_field_it_cannot_draw_gets_a_stub_and_a_note() {
        let lib = KEEPER.replace("    cut: bool,", "    seen: Vec<Price>,");
        let dir = crate_with(&lib, KEEPER_MANIFEST);
        let done = init(&dir).unwrap();
        assert!(!done.is_field_by_field);
        let proofs = std::fs::read_to_string(dir.join("src/proofs.rs")).unwrap();
        assert!(proofs.contains("<BuyAndCut as Default>::default()"));
        assert!(proofs.contains("could not draw this type field by field"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn debug_is_added_once_and_a_bare_struct_gets_a_derive() {
        let source = "/// Doc.\n#[derive(Clone)]\nstruct A { x: u64 }\n";
        let once = with_debug(source, "A").unwrap();
        assert_eq!(
            once,
            "/// Doc.\n#[derive(Debug, Clone)]\nstruct A { x: u64 }\n"
        );
        assert_eq!(with_debug(&once, "A").unwrap(), once);
        let bare = with_debug("struct A;\n", "A").unwrap();
        assert_eq!(bare, "#[derive(Debug)]\nstruct A;\n");
        assert_eq!(fields("struct A;\n", "A"), Some(Vec::new()));
        assert_eq!(fields("struct A(u64);\n", "A"), None);
        assert_eq!(
            fields("struct AB { x: u64 }\nstruct A { y: Option<Price> }", "A"),
            Some(vec!["y".to_string()])
        );
    }
}
