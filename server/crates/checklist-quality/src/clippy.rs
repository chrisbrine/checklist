use std::collections::{BTreeMap, BTreeSet};
use std::io::BufRead;
use std::path::Path;

use serde::Deserialize;

use crate::compiler_coverage::UNLABELLED;
use crate::rust::RustFile;
use crate::tree::{Tree, join};
use crate::{Finding, Result};

#[derive(Deserialize)]
#[serde(tag = "reason", rename_all = "kebab-case")]
enum CargoEvent {
    CompilerMessage {
        message: Box<Diagnostic>,
        package_id: Option<String>,
        target: Option<Target>,
    },
    BuildFinished {
        success: bool,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize, Eq, Ord, PartialEq, PartialOrd)]
struct Target {
    kind: Vec<String>,
    name: String,
}

#[derive(Eq, Ord, PartialEq, PartialOrd)]
enum Invocation {
    Tagged(String),
    Untagged(Option<String>, Option<Target>),
}

#[derive(Deserialize)]
struct Diagnostic {
    code: Option<Code>,
    lint: Option<String>,
    level: Option<String>,
    checklist_invocation: Option<String>,
    message: String,
    spans: Vec<Span>,
    #[serde(default)]
    children: Vec<ChildDiagnostic>,
}

#[derive(Deserialize)]
struct ChildDiagnostic {
    level: String,
    message: String,
}

#[derive(Deserialize)]
struct Code {
    code: String,
}

#[derive(Deserialize)]
struct Span {
    #[serde(flatten)]
    site: Site,
    is_primary: bool,
    expansion: Option<Box<Expansion>>,
}

#[derive(Deserialize)]
struct Expansion {
    span: Span,
    macro_decl_name: Option<String>,
    def_site_span: Option<Site>,
}

#[derive(Eq, Ord, PartialEq, PartialOrd)]
struct ExpansionSite {
    site: Site,
    macro_decl_name: Option<String>,
    definition: Option<Site>,
}

#[derive(Clone, Deserialize, Eq, Ord, PartialEq, PartialOrd)]
struct Site {
    file_name: String,
    line_start: usize,
    column_start: usize,
    #[serde(default)]
    line_end: usize,
    #[serde(default)]
    column_end: usize,
}

impl Span {
    fn expansion_sites(&self) -> Vec<ExpansionSite> {
        std::iter::successors(self.expansion.as_deref(), |expansion| {
            expansion.span.expansion.as_deref()
        })
        .map(|expansion| ExpansionSite {
            site: expansion.span.site.clone(),
            macro_decl_name: expansion.macro_decl_name.clone(),
            definition: expansion.def_site_span.clone(),
        })
        .collect()
    }
}

impl Site {
    fn path(&self, root: &Path) -> Option<String> {
        let path = Path::new(&self.file_name);
        if path.is_absolute() {
            return Some(path.strip_prefix(root).ok()?.to_str()?.to_owned());
        }
        Some(join("server", &self.file_name))
    }
}

#[derive(Eq, Ord, PartialEq, PartialOrd)]
struct DiagnosticKey {
    lint: String,
    message: String,
    spans: Vec<DiagnosticSpan>,
}

#[derive(Eq, Ord, PartialEq, PartialOrd)]
struct DiagnosticSpan {
    primary: Site,
    expansion: Vec<ExpansionSite>,
}

#[derive(Clone, Copy)]
pub(crate) enum Input<'a> {
    Collected(&'a BTreeSet<String>),
    Recorded,
}

impl Input<'_> {
    fn audits_package(self, package: Option<&str>) -> Result<bool> {
        match self {
            Self::Collected(members) => {
                let package = package.ok_or("collected diagnostic has no package ID")?;
                Ok(members.contains(package))
            }
            Self::Recorded => Ok(true),
        }
    }
}

#[derive(Default)]
pub(crate) struct Diagnostics(BTreeMap<DiagnosticKey, Measurement>);

#[derive(Default)]
struct Measurement {
    multiplicity: usize,
    configurations: BTreeSet<String>,
}

impl Diagnostics {
    pub(crate) fn record(&mut self, stream: impl BufRead, input: Input<'_>, config: &str) -> Result<()> {
        record_diagnostics(&mut self.0, stream, input, config)
    }

    pub(crate) fn findings(self, tree: &Tree, root: &Path) -> Result<Vec<Finding>> {
        diagnostics_findings(self.0, tree, root)
    }
}

fn record_diagnostics(entries: &mut BTreeMap<DiagnosticKey, Measurement>, stream: impl BufRead, input: Input<'_>, config: &str) -> Result<()> {
    for (key, multiplicity) in count_diagnostics(stream, input)? {
        let measured = entries.entry(key).or_default();
        measured.multiplicity = measured.multiplicity.max(multiplicity);
        if config != UNLABELLED { measured.configurations.insert(config.to_owned()); }
    }
    Ok(())
}

fn diagnostics_findings(entries: BTreeMap<DiagnosticKey, Measurement>, tree: &Tree, root: &Path) -> Result<Vec<Finding>> {
    let mut findings = Vec::new();
    for (key, measured) in entries {
        for mut finding in key.measure_files(tree, root)? {
            finding.value *= measured.multiplicity;
            finding.compiler_configurations = measured.configurations.clone();
            findings.push(finding);
        }
    }
    Ok(findings)
}

fn count_diagnostics(stream: impl BufRead, input: Input<'_>) -> Result<BTreeMap<DiagnosticKey, usize>> {
    let mut successful = false;
    let mut counts = BTreeMap::<DiagnosticKey, BTreeMap<Invocation, usize>>::new();
    for line in stream.lines() {
        record_cargo_event(serde_json::from_str(&line?)?, input, &mut counts, &mut successful)?;
    }
    if !successful { return Err("Clippy input has no successful Cargo build-finished event".into()); }
    Ok(counts.into_iter().map(|(k, inv)| (k, inv.into_values().max().unwrap_or_default())).collect())
}

#[cfg(test)]
fn findings(
    stream: impl BufRead,
    tree: &Tree,
    root: &Path,
    input: Input<'_>,
) -> Result<Vec<Finding>> {
    let mut diagnostics = Diagnostics::default();
    diagnostics.record(stream, input, UNLABELLED)?;
    diagnostics.findings(tree, root)
}

impl Diagnostic {
    fn invocation(&self, input: Input<'_>) -> Result<Option<String>> {
        // Raw recordings lack the profile on compiler-message events. Count
        // occurrences within the same Cargo target together when no tag is available.
        if matches!(input, Input::Collected(_))
            && (self.code.is_some() || self.lint.is_some())
            && self.checklist_invocation.is_none()
        {
            return Err("collected Clippy diagnostic has no compiler invocation identity".into());
        }
        Ok(self.checklist_invocation.clone())
    }

    fn key(self) -> Result<Option<DiagnosticKey>> {
        let Some(lint) = self.lint_name()? else {
            return Ok(None);
        };
        let mut spans: Vec<_> = self
            .spans
            .into_iter()
            .filter(|span| span.is_primary)
            .map(|span| DiagnosticSpan {
                expansion: span.expansion_sites(),
                primary: span.site,
            })
            .collect();
        if spans.is_empty() {
            return Err(format!("cannot locate a primary span for lint {lint}").into());
        }
        spans.sort();
        spans.dedup();
        Ok(Some(DiagnosticKey {
            lint,
            message: self.message,
            spans,
        }))
    }

    fn lint_name(&self) -> Result<Option<String>> {
        if let Some(lint) = &self.lint {
            return Ok(Some(lint.replace('-', "_")));
        }
        let code = self
            .code
            .as_ref()
            .map(|diagnostic| diagnostic.code.as_str());
        if let Some(code) = code.filter(|code| !is_error_code(code)) {
            return Ok(Some(code.to_owned()));
        }
        if code == Some("E0133") && self.children.iter().any(is_unsafe_op_note) {
            return Ok(Some("unsafe_op_in_unsafe_fn".into()));
        }
        if let Some(lint) = self.children.iter().find_map(forced_lint_note) {
            return Ok(Some(lint.replace('-', "_")));
        }
        if code.is_some()
            || (self.level.as_deref() == Some("warning") && !self.is_warning_summary())
        {
            return Err(format!(
                "cannot identify the lint for compiler diagnostic: {}",
                self.message
            )
            .into());
        }
        Ok(None)
    }

    fn is_warning_summary(&self) -> bool {
        self.spans.is_empty()
            && self.children.is_empty()
            && self.message.split_once(' ').is_some_and(|(count, rest)| {
                count.parse::<usize>().is_ok()
                    && matches!(rest, "warning emitted" | "warnings emitted")
            })
    }
}

fn is_error_code(code: &str) -> bool {
    code.len() == 5 && code.strip_prefix('E').is_some_and(|d| d.bytes().all(|b| b.is_ascii_digit()))
}

fn is_unsafe_op_note(child: &ChildDiagnostic) -> bool {
    // rustc repeats the guide reference even when it omits the force-warn note.
    child.level == "note" && child.message.ends_with("/rust-2024/unsafe-op-in-unsafe-fn.html>")
}

fn forced_lint_note(child: &ChildDiagnostic) -> Option<&str> {
    if child.level != "note" { return None; }
    child.message.strip_prefix("requested on the command line with `--force-warn ")?.strip_suffix('`')
}

fn record_cargo_event(
    event: CargoEvent, input: Input<'_>,
    counts: &mut BTreeMap<DiagnosticKey, BTreeMap<Invocation, usize>>, successful: &mut bool,
) -> Result<()> {
    match event {
        CargoEvent::CompilerMessage { message, package_id, target } => {
            if !input.audits_package(package_id.as_deref())? { return Ok(()); }
            let inv = match message.invocation(input)? {
                Some(id) => Invocation::Tagged(id),
                None => Invocation::Untagged(package_id, target),
            };
            if let Some(key) = message.key()? { *counts.entry(key).or_default().entry(inv).or_default() += 1; }
        }
        CargoEvent::BuildFinished { success } => *successful = success,
        CargoEvent::Other => (),
    }
    Ok(())
}

fn measure_key_files(key: &DiagnosticKey, tree: &Tree, root: &Path) -> Result<Vec<Finding>> {
    let mut measured = BTreeMap::<_, Finding>::new();
    for span in &key.spans {
        let (path, rust, site) = span.source(tree, root, &key.lint)?;
        let finding = key.measure_at(rust, path, site)?;
        if measured.get(path).is_none_or(|prior| prior.value < finding.value) { measured.insert(path, finding); }
    }
    Ok(measured.into_values().collect())
}

impl DiagnosticKey {
    fn measure_files(&self, tree: &Tree, root: &Path) -> Result<Vec<Finding>> {
        measure_key_files(self, tree, root)
    }

    fn measure_at(&self, rust: &RustFile, path: &str, site: &Site) -> Result<Finding> {
        let line = site.line_start;
        let column = site.column_start;
        let (value, limit) = measure(&self.lint, &self.message, rust.nesting_at(line, column))
            .map_err(|error| format!("{path}:{line}:{column}: {error}"))?;
        let mut finding =
            Finding::new(&format!("rust-expect:{}", self.lint), path, value, limit).at(path, line);
        finding.clippy = true;
        Ok(finding)
    }
}

impl DiagnosticSpan {
    fn source<'a>(
        &'a self,
        tree: &'a Tree,
        root: &Path,
        lint: &str,
    ) -> Result<(&'a str, &'a RustFile, &'a Site)> {
        let outer_call = self.expansion.last().map(|expansion| &expansion.site);
        std::iter::once(&self.primary)
            .chain(outer_call)
            .find_map(|site| {
                let path = site.path(root)?;
                let (path, source) = tree.files.get_key_value(&path)?;
                source.rust.as_ref().map(|rust| (path.as_str(), rust, site))
            })
            .ok_or_else(|| {
                let site = outer_call.unwrap_or(&self.primary);
                format!(
                    "cannot map source for {lint} at {}:{}:{}",
                    site.file_name, site.line_start, site.column_start
                )
                .into()
            })
    }
}

fn measure(code: &str, message: &str, depth: usize) -> Result<(usize, usize)> {
    match code {
        "clippy::too_many_lines"
        | "clippy::cognitive_complexity"
        | "clippy::too_many_arguments" => {
            let (actual, limit) = message
                .strip_suffix(')')
                .and_then(|message| message.rsplit_once('('))
                .and_then(|(_, count)| count.split_once('/'))
                .ok_or_else(|| format!("unrecognized measured Clippy diagnostic: {message}"))?;
            Ok((actual.parse()?, limit.parse()?))
        }
        "clippy::excessive_nesting" => Ok((depth.max(4), 3)),
        _ => Ok((1, 0)),
    }
}

#[cfg(test)]
mod compiler_tests;
#[cfg(test)]
mod tests;
