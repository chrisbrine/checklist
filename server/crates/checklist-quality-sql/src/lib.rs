mod eval;
mod eval_appends;
mod eval_bindings;
mod eval_mutate;
mod eval_pat;
mod format;
mod functions;
mod index;
mod index_helpers;
mod index_types;
mod macro_scan;
mod macros;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use eval::Evaluator;
use format::{Val, is_utility_ddl, normalize_sql, statement_id};
use functions::{check_catalog_file, check_function_manifest};
use index::Program;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(crate) const CATALOG_REL: &str = "server/sql/catalog.json";
pub(crate) const FUNCTIONS_REL: &str = "server/sql/function_statements.sql";

pub struct SourceFile<'a> {
    pub path: &'a str,
    pub text: &'a str,
    pub test_only: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    pub rule: &'static str,
    pub subject: String,
    pub location: Option<(String, usize)>,
}

impl Issue {
    pub(crate) fn new(rule: &'static str, subject: impl Into<String>) -> Self {
        Self {
            rule,
            subject: subject.into(),
            location: None,
        }
    }

    fn at(mut self, path: impl Into<String>, line: usize) -> Self {
        self.location = Some((path.into(), line));
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Catalog {
    pub(crate) version: u32,
    pub(crate) statements: Vec<CatalogStatement>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CatalogStatement {
    pub(crate) id: String,
    pub(crate) sql: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub(crate) utility: bool,
    pub(crate) sites: Vec<CatalogSite>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct CatalogSite {
    #[serde(rename = "crate")]
    pub(crate) crate_name: String,
    pub(crate) file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) function: Option<String>,
    pub(crate) kind: String,
}

fn is_false(value: &bool) -> bool {
    !*value
}

pub(crate) struct Extraction {
    pub(crate) catalog: Catalog,
    pub(crate) unresolved: Vec<(String, usize, String)>,
}

pub fn audit(root: &Path, files: &[SourceFile<'_>]) -> Result<Vec<Issue>> {
    if !root.join("server/sql").is_dir() {
        return Ok(Vec::new());
    }
    let extracted = extract(files);
    let mut issues: Vec<Issue> = extracted
        .unresolved
        .into_iter()
        .map(|(path, line, detail)| {
            Issue::new("sql-unresolved", format!("{path}:{line} ({detail})")).at(path, line)
        })
        .collect();
    issues.extend(check_catalog_file(root, &extracted.catalog));
    issues.extend(check_function_manifest(root, files)?);
    Ok(issues)
}

pub fn write_catalog(root: &Path, files: &[SourceFile<'_>]) -> Result<(usize, usize)> {
    let extracted = extract(files);
    let path = root.join(CATALOG_REL);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut json = serde_json::to_string_pretty(&extracted.catalog)?;
    json.push('\n');
    fs::write(&path, json)?;
    Ok((
        extracted.catalog.statements.len(),
        extracted.unresolved.len(),
    ))
}

struct ExtractState {
    by_id: BTreeMap<String, (String, bool, BTreeSet<CatalogSite>)>,
    unresolved: Vec<(String, usize, String)>,
    variants_used: BTreeMap<usize, (usize, usize)>,
}

pub(crate) fn extract(files: &[SourceFile<'_>]) -> Extraction {
    let program = Program::build(files);
    let mut eval = Evaluator::new(&program);
    let mut state = ExtractState {
        by_id: BTreeMap::new(),
        unresolved: program.parse_errors.clone(),
        variants_used: BTreeMap::new(),
    };
    for site in &program.sites {
        process_site(&mut eval, &program, site, &mut state);
    }
    for (&file_idx, &(site_count, variant_count)) in &state.variants_used {
        if variant_count > 0 && variant_count < site_count {
            state.unresolved.push((
                program.files[file_idx].path.clone(),
                1,
                format!("sql_variants-too-few:{variant_count}<{site_count}"),
            ));
        }
    }
    let statements = state
        .by_id
        .into_iter()
        .map(|(id, (sql, utility, sites))| CatalogStatement {
            id,
            sql,
            utility,
            sites: sites.into_iter().collect(),
        })
        .collect();
    Extraction {
        catalog: Catalog {
            version: 1,
            statements,
        },
        unresolved: state.unresolved,
    }
}

fn process_site(
    eval: &mut Evaluator<'_>,
    program: &Program,
    site: &index::SqlSite,
    state: &mut ExtractState,
) {
    let file = &program.files[site.file];
    let vals = if site.is_builder {
        vec![Val::Unresolved("QueryBuilder".into())]
    } else {
        eval.eval_site(site)
    };
    if let Some(reason) = needs_variants(&vals) {
        resolve_or_fail_variants(eval, program, site, reason, state);
        return;
    }
    let loc = CatalogSite {
        crate_name: file.crate_name.clone(),
        file: file.path.clone(),
        function: site.fn_name.clone(),
        kind: site.kind.clone(),
    };
    for sql in vals.iter().filter_map(Val::as_str) {
        insert_sql(&mut state.by_id, sql, loc.clone());
    }
}

fn resolve_or_fail_variants(
    eval: &mut Evaluator<'_>,
    program: &Program,
    site: &index::SqlSite,
    reason: String,
    state: &mut ExtractState,
) {
    let file = &program.files[site.file];
    let Some(block) = &file.sql_variants else {
        state
            .unresolved
            .push((file.path.clone(), site.line, reason));
        return;
    };
    if let Some((sites, _)) = state.variants_used.get_mut(&site.file) {
        *sites += 1;
        return;
    }
    let count = record_variants(eval, program, site.file, block, state);
    state.variants_used.insert(site.file, (1, count));
}

fn needs_variants(vals: &[Val]) -> Option<String> {
    if vals.is_empty() {
        return Some("empty".into());
    }
    vals.iter().find_map(val_issue)
}

fn val_issue(val: &Val) -> Option<String> {
    match val {
        Val::Unresolved(reason) => Some(reason.clone()),
        Val::Str(text, _) => {
            let norm = normalize_sql(text);
            (!is_utility_ddl(&norm) && norm.contains('⟨')).then(|| "dynamic-format".into())
        }
        _ => Some("non-string".into()),
    }
}

fn record_variants(
    eval: &mut Evaluator<'_>,
    program: &Program,
    file_idx: usize,
    block: &syn::Block,
    state: &mut ExtractState,
) -> usize {
    let file = &program.files[file_idx];
    let variants = eval.eval_variants(file_idx, block);
    if variants.is_empty() || variants.iter().any(|s| s.contains('⟨')) {
        state
            .unresolved
            .push((file.path.clone(), 1, "sql_variants-empty-or-dynamic".into()));
        return 0;
    }
    let loc = CatalogSite {
        crate_name: file.crate_name.clone(),
        file: file.path.clone(),
        function: Some("sql_variants".into()),
        kind: "sql_variants".into(),
    };
    let count = variants.len();
    for sql in variants {
        insert_sql(&mut state.by_id, &sql, loc.clone());
    }
    count
}

fn insert_sql(
    by_id: &mut BTreeMap<String, (String, bool, BTreeSet<CatalogSite>)>,
    raw: &str,
    site: CatalogSite,
) {
    let norm = normalize_sql(raw);
    if norm.is_empty() {
        return;
    }
    let id = statement_id(&norm);
    let utility = is_utility_ddl(&norm);
    let entry = by_id
        .entry(id)
        .or_insert_with(|| (norm, utility, BTreeSet::new()));
    entry.2.insert(site);
}
