mod item_info;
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
    scopes: Vec<(Location, String)>,
    blocks: Vec<(Location, usize)>,
    declarations: Vec<Declaration>,
    references: BTreeMap<String, Vec<Reference>>,
    suppressions: Vec<Finding>,
    api_types: Vec<(Location, String)>,
}

impl RustFile {
    pub(crate) fn item_at(&self, line: usize, column: usize) -> Option<&str> {
        let point = (line, column.saturating_sub(1));
        self.scopes
            .iter()
            .rev()
            .find(|(range, _)| range.contains(point))
            .map(|(_, subject)| subject.as_str())
            .or(Some(&self.path))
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
