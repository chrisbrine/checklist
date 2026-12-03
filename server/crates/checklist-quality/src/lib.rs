mod clippy;
mod compiler;
mod compiler_coverage;
mod copies;
mod legacy_swift;
mod lexical;
mod manifests;
mod registry;
mod rust;
mod swift;
mod tree;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::BufReader;
use std::path::Path;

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
    let args = Arguments::parse(args)?;
    let root = &Path::new(&args.root).canonicalize()?;
    if args.legacy_digest {
        writeln!(output, "{}", legacy_swift::fingerprint(root)?)?;
        return Ok(true);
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

fn collect(
    tree: &mut Tree,
    root: &Path,
    args: &Arguments,
    coverage: &mut Coverage,
) -> Result<Vec<Finding>> {
    let mut findings = manifests::findings(root, tree)?;
    findings.extend(tree.findings());
    findings.extend(rust::findings(tree));
    findings.extend(copies::findings(tree));
    for input in &args.clippy {
        let (config, path) = input.split_once('=').unwrap_or((UNLABELLED, input));
        if config != UNLABELLED && !valid_label(config) {
            return Err(format!("invalid Clippy configuration: {config}").into());
        }
        let stream = BufReader::new(fs::File::open(path)?);
        collect_stream(&mut findings, tree, stream, config, coverage)?;
    }
    for (target, assembled) in compiler_jobs(args) {
        let stream = compiler::collect(root, target, assembled, args.strict_clippy)?;
        let config = configuration(target, assembled);
        collect_stream(&mut findings, tree, stream.as_slice(), &config, coverage)?;
    }
    Ok(unique(findings, false))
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

fn collect_stream(
    findings: &mut Vec<Finding>,
    tree: &Tree,
    stream: impl std::io::BufRead,
    config: &str,
    coverage: &mut Coverage,
) -> Result<()> {
    let stream_findings = clippy::findings(stream, tree, &mut clippy::Seen::default())?;
    let mut unique = unique(stream_findings, true);
    if config != UNLABELLED {
        for finding in &mut unique {
            finding.compiler_configurations.insert(config.to_owned());
        }
    }
    findings.extend(unique);
    coverage.add(config);
    Ok(())
}

fn unique(findings: Vec<Finding>, one_stream: bool) -> Vec<Finding> {
    let mut unique = BTreeMap::new();
    for finding in findings {
        let key = (finding.rule.clone(), finding.subject.clone());
        match unique.entry(key) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(finding);
            }
            std::collections::btree_map::Entry::Occupied(mut entry) => {
                merge(entry.get_mut(), finding, one_stream)
            }
        }
    }
    unique.into_values().collect()
}

fn merge(previous: &mut Finding, mut finding: Finding, one_stream: bool) {
    let mut configs = std::mem::take(&mut previous.compiler_configurations);
    configs.append(&mut finding.compiler_configurations);
    let expected = previous.expect || finding.expect;
    let repeated_source_suppression =
        !previous.clippy && !finding.clippy && (expected || previous.rule == "rust-allow");
    if repeated_source_suppression
        || (one_stream && previous.clippy && finding.clippy && previous.limit == 0)
    {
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
}

impl Arguments {
    fn parse(args: impl IntoIterator<Item = String>) -> Result<Self> {
        let mut parsed = Self {
            root: ".".into(),
            ..Self::default()
        };
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--root" => parsed.root = args.next().ok_or("--root needs a path")?,
                "--clippy-json" => parsed
                    .clippy
                    .push(args.next().ok_or("--clippy-json needs a path")?),
                "--collect-clippy" => parsed.collect_clippy = true,
                "--clippy-assembled" => parsed.clippy_assembled = true,
                "--strict-clippy" => parsed.strict_clippy = true,
                "--clippy-target" => parsed
                    .clippy_targets
                    .push(args.next().ok_or("--clippy-target needs a triple")?),
                "--previous-baseline" => {
                    parsed.previous = Some(args.next().ok_or("--previous-baseline needs a path")?)
                }
                "--previous-exceptions" => {
                    parsed.previous_exceptions =
                        Some(args.next().ok_or("--previous-exceptions needs a path")?)
                }
                "--emit-baseline" => parsed.emit = true,
                "--legacy-swift-digest" => parsed.legacy_digest = true,
                _ => return Err(format!("unknown argument {arg}").into()),
            }
        }
        Ok(parsed)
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
