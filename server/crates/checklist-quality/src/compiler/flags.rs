use std::collections::BTreeSet;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::Result;

const WORKSPACE_RUST_LINTS: &[&str] = &["unused", "unreachable-pub"];
const CLIPPY_LINTS: &[&str] = &[
    "clippy::allow_attributes",
    "clippy::allow_attributes_without_reason",
    "clippy::too_many_lines",
    "clippy::cognitive_complexity",
    "clippy::too_many_arguments",
    "clippy::excessive_nesting",
];

pub(super) fn forced_lints(
    workspace: &Path,
    editions: &BTreeSet<&str>,
) -> Result<BTreeSet<String>> {
    if editions.is_empty() {
        return Err("workspace has no package editions".into());
    }
    let mut lints = BTreeSet::new();
    for edition in editions {
        lints.extend(edition_lints(workspace, edition)?);
    }
    remove_unavailable_lints(workspace, &mut lints)?;
    lints.extend(
        WORKSPACE_RUST_LINTS
            .iter()
            .chain(CLIPPY_LINTS)
            .map(|&lint| lint.to_owned()),
    );
    Ok(lints)
}

fn edition_lints(workspace: &Path, edition: &str) -> Result<BTreeSet<String>> {
    let help = rustc(workspace)
        .args(["--edition", edition, "-W", "help"])
        .output()?;
    if !help.status.success() {
        return Err(format!(
            "rustc --edition {edition} -W help failed: {}",
            String::from_utf8_lossy(&help.stderr)
        )
        .into());
    }
    default_lints(&String::from_utf8(help.stdout)?)
}

pub(super) fn force(lints: &BTreeSet<String>) -> impl Iterator<Item = &str> {
    lints
        .iter()
        .flat_map(|lint| ["--force-warn", lint.as_str()])
}

fn rustc(workspace: &Path) -> Command {
    let mut compiler = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()));
    compiler.current_dir(workspace);
    compiler
}

fn default_lints(help: &str) -> Result<BTreeSet<String>> {
    let rows = help
        .split_once("Lint checks provided by rustc:")
        .and_then(|(_, rest)| rest.split_once("Lint groups provided by rustc:"))
        .ok_or("cannot locate the rustc lint table")?
        .0;
    let lints: BTreeSet<_> = rows
        .lines()
        .filter_map(|row| {
            let mut fields = row.split_whitespace();
            let lint = fields.next()?;
            // "warnings" changes other lints' levels and rustc rejects forcing it.
            (lint != "warnings" && matches!(fields.next()?, "warn" | "deny"))
                .then(|| lint.to_owned())
        })
        .collect();
    if lints.is_empty() {
        return Err("rustc lint table contains no warn or deny entries".into());
    }
    Ok(lints)
}

fn remove_unavailable_lints(workspace: &Path, lints: &mut BTreeSet<String>) -> Result<()> {
    // Stable rustc lists some feature-gated lints in help but rejects their flags.
    let probe = rustc(workspace)
        .args([
            "--crate-type",
            "lib",
            "--emit=metadata=-",
            "--error-format=json",
        ])
        .args(force(lints))
        .arg("-")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .output()?;
    let diagnostics = String::from_utf8(probe.stderr)?;
    if !probe.status.success() {
        return Err(format!("cannot probe rustc lint flags: {diagnostics}").into());
    }
    for line in diagnostics.lines() {
        let diagnostic: Value = serde_json::from_str(line)?;
        if diagnostic["code"].is_null() {
            continue;
        }
        let Some(lint) = unstable_lint(&diagnostic) else {
            return Err(
                format!("unexpected diagnostic while probing rustc lint flags: {line}").into(),
            );
        };
        if !lints.remove(&lint) {
            return Err(format!("rustc rejected an unrecognized lint flag: {lint}").into());
        }
    }
    Ok(())
}

fn unstable_lint(diagnostic: &Value) -> Option<String> {
    if diagnostic["code"]["code"] != "unknown_lints" {
        return None;
    }
    let lint = diagnostic["message"]
        .as_str()?
        .strip_prefix("unknown lint: `")?
        .strip_suffix('`')?;
    let note = format!("the `{lint}` lint is unstable");
    diagnostic["children"]
        .as_array()?
        .iter()
        .any(|child| child["level"] == "note" && child["message"] == note)
        .then(|| lint.replace('_', "-"))
}

#[cfg(test)]
pub(super) fn fixture_lints() -> BTreeSet<String> {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"));
    let metadata = crate::manifests::metadata(workspace).unwrap();
    forced_lints(workspace, &metadata.editions()).unwrap()
}
