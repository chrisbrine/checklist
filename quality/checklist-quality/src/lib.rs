mod clippy;
mod copies;
mod lexical;
mod manifests;
mod registry;
mod rust;
mod swift;
mod tree;

use std::collections::BTreeMap;
use std::path::Path;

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
    let root = Path::new(&args.root);
    let mut tree = Tree::read(root)?;
    let findings = collect(&mut tree, root, &args)?;
    if args.emit {
        let entries = findings.iter().map(Entry::from).collect();
        write!(output, "{}", Registry { entries }.serialize()?)?;
        return Ok(true);
    }
    let assessment = registry::assess(
        root,
        &findings,
        args.clippy.is_some(),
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

fn collect(tree: &mut Tree, root: &Path, args: &Arguments) -> Result<Vec<Finding>> {
    let mut findings = manifests::findings(root, tree)?;
    findings.extend(tree.findings());
    findings.extend(rust::findings(tree));
    findings.extend(copies::findings(tree));
    if let Some(path) = &args.clippy {
        findings.extend(clippy::findings(Path::new(path), tree)?);
    }
    let mut unique = BTreeMap::new();
    for finding in findings {
        let key = (finding.rule.clone(), finding.subject.clone());
        match unique.entry(key) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(finding);
            }
            std::collections::btree_map::Entry::Occupied(mut entry) => {
                merge(entry.get_mut(), finding)
            }
        }
    }
    Ok(unique.into_values().collect())
}

fn merge(previous: &mut Finding, finding: Finding) {
    let expected = previous.expect || finding.expect;
    if previous.clippy && finding.clippy && previous.limit == 0 {
        previous.value += finding.value;
    } else if finding.value > previous.value || (finding.clippy && finding.value == previous.value)
    {
        *previous = finding;
    }
    previous.expect = expected;
}

#[derive(Default)]
struct Arguments {
    root: String,
    clippy: Option<String>,
    previous: Option<String>,
    previous_exceptions: Option<String>,
    emit: bool,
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
                "--clippy-json" => {
                    parsed.clippy = Some(args.next().ok_or("--clippy-json needs a path")?)
                }
                "--previous-baseline" => {
                    parsed.previous = Some(args.next().ok_or("--previous-baseline needs a path")?)
                }
                "--previous-exceptions" => {
                    parsed.previous_exceptions =
                        Some(args.next().ok_or("--previous-exceptions needs a path")?)
                }
                "--emit-baseline" => parsed.emit = true,
                _ => return Err(format!("unknown argument {arg}").into()),
            }
        }
        Ok(parsed)
    }
}
