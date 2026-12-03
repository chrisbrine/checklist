mod item_info;
mod macro_attributes;
mod modules;
mod symbols;
mod visit;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::ops::RangeInclusive;

use proc_macro2::{LineColumn, Span};
use syn::visit::Visit;

use crate::{Finding, Result, tree::Tree};

pub(crate) use symbols::findings;

pub(crate) struct ModuleLink {
    pub(crate) name: String,
    pub(crate) directory: Vec<String>,
    pub(crate) explicit: Option<String>,
    pub(crate) include: bool,
    pub(crate) test_only: bool,
}

#[derive(Default)]
pub(crate) struct RustFile {
    pub(crate) test_lines: Vec<RangeInclusive<usize>>,
    pub(crate) modules: Vec<ModuleLink>,
    path: String,
    blocks: Vec<(Location, usize)>,
    declarations: Vec<Declaration>,
    references: BTreeMap<String, Vec<Reference>>,
    suppressions: Vec<Finding>,
    expectations: Vec<Expectation>,
    api_types: Vec<(Location, String)>,
}

impl RustFile {
    fn validate_expectations(&self) -> Result<()> {
        for (index, entry) in self.expectations.iter().enumerate() {
            let conflict = self.expectations[..index].iter().find(|other| {
                entry.lint == other.lint
                    && (entry.range.encloses(other.range) || other.range.encloses(entry.range))
            });
            if let Some(other) = conflict {
                return Err(format!(
                    "nested expectations for {}: {} (line {}) and {} (line {})",
                    entry.lint,
                    other.subject,
                    other.range.start.0,
                    entry.subject,
                    entry.range.start.0
                )
                .into());
            }
        }
        Ok(())
    }

    pub(crate) fn nesting_at(&self, line: usize, column: usize) -> usize {
        let point = (line, column.saturating_sub(1));
        let Some((container, _)) = self
            .blocks
            .iter()
            .rev()
            .find(|(range, _)| range.contains(point))
        else {
            return 0;
        };
        self.blocks
            .iter()
            .filter(|(range, _)| container.start <= range.start && range.end <= container.end)
            .map(|(_, depth)| *depth)
            .max()
            .unwrap_or(0)
    }
}

pub(crate) fn analyze(path: &str, text: &str) -> Result<RustFile> {
    let syntax = syn::parse_file(text).map_err(|error| format!("{path}: {error}"))?;
    let mut visitor = visit::Analyzer::new(path);
    visitor.visit_file(&syntax);
    visitor.result.validate_expectations()?;
    Ok(visitor.result)
}

type Position = (usize, usize);

#[derive(Clone, Copy)]
struct Location {
    start: Position,
    end: Position,
}

impl Location {
    fn of(span: Span) -> Self {
        let LineColumn { line, column } = span.start();
        let start = (line, column);
        let LineColumn { line, column } = span.end();
        Self {
            start,
            end: (line, column),
        }
    }

    fn contains(self, point: Position) -> bool {
        self.start <= point && point < self.end
    }

    fn encloses(self, range: Self) -> bool {
        self.contains(range.start) && range.end <= self.end
    }
}

struct Expectation {
    range: Location,
    lint: String,
    subject: String,
}

struct Declaration {
    name: String,
    subject: String,
    range: Location,
    public: bool,
    test_only: bool,
    derived_use: bool,
}

struct Reference {
    point: Position,
    test_only: bool,
}
