mod clippy;
mod compiler_coverage;
mod copies;
mod legacy_swift;
mod lexical;
mod manifests;
mod registry;
mod rust;
mod sql_catalog;
mod swift;
mod tree;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::BufReader;
use std::path::Path;

use checklist_quality_compiler as compiler;
use compiler_coverage::{Coverage, UNLABELLED, configuration, valid_label};
use registry::{Entry, Registry};
use tree::Tree;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct Finding {
    rule: String,
    subject: String,
    value: usize,
    limit: usize,
    location: Option<String>,
    clippy: bool,
    expect: bool,
    compiler_configurations: BTreeSet<String>,
}

impl Finding {
    pub(crate) fn new(rule: &str, subject: impl Into<String>, value: usize, limit: usize) -> Self {
        Self {
            rule: rule.into(),
            subject: subject.into(),
            value,
            limit,
            location: None,
            clippy: false,
            expect: false,
            compiler_configurations: BTreeSet::new(),
        }
    }

    pub(crate) fn at(mut self, path: &str, line: usize) -> Self {
        self.location = Some(format!("{path}:{line}"));
        self
    }
}

/// Run the source audit, or write its measured baseline to the provided output.
pub fn run(
    args: impl IntoIterator<Item = String>,
    output: &mut impl std::io::Write,
) -> Result<bool> {
    if compiler::wrapper::active() {
        return compiler::wrapper::run(std::env::args_os().skip(1));
    }
    let args = Arguments::parse(args)?;
    let root = &Path::new(&args.root).canonicalize()?;
    if args.legacy_digest || args.update_sql_catalog {
        return run_special_mode(root, &args, output);
    }
    legacy_swift::check(root)?;
    let mut tree = Tree::read(root)?;
    let mut coverage = Coverage::default();
    let findings = collect(&mut tree, root, &args, &mut coverage)?;
    if args.emit {
        let entries = findings.iter().map(Entry::from).collect();
        write!(output, "{}", Registry { entries }.serialize()?)?;
        return Ok(true);
    }
    let assessment = registry::assess(
        root,
        &findings,
        &coverage,
        args.previous.as_deref().map(Path::new),
        args.previous_exceptions.as_deref().map(Path::new),
    )?;
    for issue in &assessment.issues {
        writeln!(output, "{issue}")?;
    }
    writeln!(
        output,
        "{} files, {} covered, {} pending Clippy entries, {} failures",
        tree.files.len(),
        assessment.covered,
        assessment.clippy_pending,
        assessment.issues.len()
    )?;
    Ok(assessment.issues.is_empty())
}

fn run_special_mode(
    root: &Path,
    args: &Arguments,
    output: &mut impl std::io::Write,
) -> Result<bool> {
    if args.legacy_digest {
        writeln!(output, "{}", legacy_swift::fingerprint(root)?)?;
        return Ok(true);
    }
    legacy_swift::check(root)?;
    let mut tree = Tree::read(root)?;
    let metadata = manifests::metadata(&root.join("server"), None)?;
    let _ = manifests::findings(root, &mut tree, &metadata)?;
    let (count, unresolved) = sql_catalog::write_catalog(root, &tree)?;
    writeln!(
        output,
        "wrote {count} SQL statements ({unresolved} unresolved)"
    )?;
    Ok(unresolved == 0)
}

fn collect(
    tree: &mut Tree,
    root: &Path,
    args: &Arguments,
    coverage: &mut Coverage,
) -> Result<Vec<Finding>> {
    let workspace = root.join("server");
    let toolchain = compiler_jobs(args)
        .next()
        .map(|_| compiler::Toolchain::resolve(&workspace))
        .transpose()?;
    let metadata = manifests::metadata(&workspace, toolchain.as_ref())?;
    if toolchain.is_some() {
        metadata.require_workspace_path_packages()?;
    }
    let mut findings = manifests::findings(root, tree, &metadata)?;
    findings.extend(tree.findings());
    let rust_findings = rust::findings(tree);
    findings.extend(copies::findings(tree));
    let mut diagnostics = clippy::Diagnostics::default();
    record_clippy_inputs(&args.clippy, &mut diagnostics, coverage)?;
    if let Some(toolchain) = &toolchain {
        let audit = compiler::Audit::open(
            &workspace,
            &metadata.target_directory,
            &metadata.workspace_members,
            metadata.member_directories(),
            toolchain,
        )?;
        for (target, assembled) in compiler_jobs(args) {
            let stream = audit.collect(target, assembled, args.strict_clippy)?;
            let config = configuration(target, assembled);
            diagnostics.record(
                stream.as_slice(),
                clippy::Input::Collected(&metadata.workspace_members),
                &config,
            )?;
            coverage.add(&config);
        }
    }
    findings.extend(unique(diagnostics.findings(tree, root)?, true));
    findings.extend(rust_findings);
    findings.extend(sql_catalog::findings(root, tree)?);
    Ok(unique(findings, false))
}

fn record_clippy_inputs(
    inputs: &[String],
    diagnostics: &mut clippy::Diagnostics,
    coverage: &mut Coverage,
) -> Result<()> {
    for input in inputs {
        let (config, path) = input.split_once('=').unwrap_or((UNLABELLED, input));
        if config != UNLABELLED && !valid_label(config) {
            return Err(format!("invalid Clippy configuration: {config}").into());
        }
        let stream = BufReader::new(fs::File::open(path)?);
        diagnostics.record(stream, clippy::Input::Recorded, config)?;
        coverage.add(config);
    }
    Ok(())
}

fn compiler_jobs(args: &Arguments) -> impl Iterator<Item = (Option<&str>, bool)> {
    let targets = args.collect_clippy.then_some(None).into_iter().chain(
        args.clippy_targets
            .iter()
            .map(|target| Some(target.as_str())),
    );
    targets.flat_map(|target| {
        std::iter::once((target, false)).chain(args.clippy_assembled.then_some((target, true)))
    })
}

fn unique(findings: Vec<Finding>, combine_diagnostics: bool) -> Vec<Finding> {
    let mut unique = BTreeMap::new();
    for finding in findings {
        let key = (finding.rule.clone(), finding.subject.clone());
        match unique.entry(key) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(finding);
            }
            std::collections::btree_map::Entry::Occupied(mut entry) => {
                merge(entry.get_mut(), finding, combine_diagnostics)
            }
        }
    }
    unique.into_values().collect()
}

fn merge(previous: &mut Finding, mut finding: Finding, combine_diagnostics: bool) {
    let mut configs = std::mem::take(&mut previous.compiler_configurations);
    configs.append(&mut finding.compiler_configurations);
    let expected = previous.expect || finding.expect;
    let repeated_source_suppression =
        !previous.clippy && !finding.clippy && (expected || previous.rule == "rust-allow");
    if repeated_source_suppression || (combine_diagnostics && previous.clippy && finding.clippy) {
        previous.value += finding.value;
    } else if finding.value > previous.value || (finding.clippy && finding.value == previous.value)
    {
        *previous = finding;
    }
    previous.expect = expected;
    previous.compiler_configurations = configs;
}

#[derive(Default)]
struct Arguments {
    root: String,
    clippy: Vec<String>,
    collect_clippy: bool,
    clippy_assembled: bool,
    strict_clippy: bool,
    clippy_targets: Vec<String>,
    previous: Option<String>,
    previous_exceptions: Option<String>,
    emit: bool,
    legacy_digest: bool,
    update_sql_catalog: bool,
}

impl Arguments {
    fn parse(args: impl IntoIterator<Item = String>) -> Result<Self> {
        let mut parsed = Self {
            root: ".".into(),
            ..Self::default()
        };
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            parsed.apply_arg(&arg, &mut args)?;
        }
        Ok(parsed)
    }

    fn apply_arg(&mut self, arg: &str, rest: &mut impl Iterator<Item = String>) -> Result<()> {
        if self.set_flag(arg) {
            return Ok(());
        }
        match arg {
            "--root" => self.root = rest.next().ok_or("--root needs a path")?,
            "--clippy-json" => self
                .clippy
                .push(rest.next().ok_or("--clippy-json needs a path")?),
            "--clippy-target" => self
                .clippy_targets
                .push(rest.next().ok_or("--clippy-target needs a triple")?),
            "--previous-baseline" => {
                self.previous = Some(rest.next().ok_or("--previous-baseline needs a path")?)
            }
            "--previous-exceptions" => {
                self.previous_exceptions =
                    Some(rest.next().ok_or("--previous-exceptions needs a path")?)
            }
            _ => return Err(format!("unknown argument {arg}").into()),
        }
        Ok(())
    }

    fn set_flag(&mut self, arg: &str) -> bool {
        match arg {
            "--collect-clippy" => self.collect_clippy = true,
            "--clippy-assembled" => self.clippy_assembled = true,
            "--strict-clippy" => self.strict_clippy = true,
            "--emit-baseline" => self.emit = true,
            "--legacy-swift-digest" => self.legacy_digest = true,
            "--update-sql-catalog" => self.update_sql_catalog = true,
            _ => return false,
        }
        true
    }
}

fn toml_fragments<T: serde::de::DeserializeOwned>(directory: &Path) -> Result<Vec<T>> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut paths = entries
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    paths.sort();
    paths
        .into_iter()
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "toml")
        })
        .map(|path| {
            toml::from_str(&fs::read_to_string(&path)?)
                .map_err(|error| format!("{}: {error}", path.display()).into())
        })
        .collect()
}
