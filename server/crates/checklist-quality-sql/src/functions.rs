use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::format::{normalize_sql, sha256_hex};
use crate::{CATALOG_REL, Catalog, CatalogStatement, FUNCTIONS_REL, Issue, Result, SourceFile};

/// Latest normalized definition hash per function name/arity across server migrations.
pub(crate) fn migration_function_hashes(files: &[SourceFile<'_>]) -> BTreeMap<String, String> {
    let mut defs = BTreeMap::new();
    for file in files {
        if file
            .path
            .starts_with("server/crates/checklist-store-core/migrations/")
            && file.path.ends_with(".sql")
        {
            collect_migration_functions(file.text, &mut defs);
        }
    }
    defs.into_iter()
        .map(|(name, body)| (name, sha256_hex(&body)[..16].to_owned()))
        .collect()
}

fn collect_migration_functions(sql: &str, out: &mut BTreeMap<String, String>) {
    let lines: Vec<&str> = sql.lines().collect();
    let mut idx = 0;
    while idx < lines.len() {
        if let Some(name) = parse_fn_header(&lines, idx) {
            let (block, next) = capture_fn_block(&lines, idx);
            out.insert(name, normalize_sql(&block));
            idx = next;
        } else {
            idx += 1;
        }
    }
}

fn parse_fn_header(lines: &[&str], start: usize) -> Option<String> {
    let line = lines[start].trim_start();
    let upper = line.to_ascii_uppercase();
    let rest = upper
        .strip_prefix("CREATE OR REPLACE FUNCTION ")
        .or_else(|| upper.strip_prefix("CREATE FUNCTION "))?;
    let mut header = line[line.len() - rest.len()..].trim_start().to_owned();
    let open = header.find('(')?;
    let raw = header[..open].trim().to_owned();
    let short = raw.strip_prefix("checklist.").unwrap_or(&raw).to_owned();
    let mut end = start + 1;
    while !header[open + 1..].contains(')') && end < lines.len() {
        header.push(' ');
        header.push_str(lines[end].trim());
        end += 1;
    }
    let close = header[open + 1..].find(')')?;
    let params = header[open + 1..open + 1 + close].trim();
    let arity = if params.is_empty() {
        0
    } else {
        params
            .split(',')
            .filter(|p| !p.trim_start().to_ascii_uppercase().starts_with("OUT "))
            .count()
    };
    Some(format!("{short}/{arity}"))
}

fn capture_fn_block(lines: &[&str], start: usize) -> (String, usize) {
    let mut out = String::new();
    let mut tag: Option<String> = None;
    let mut atomic = false;
    for (idx, line) in lines.iter().enumerate().skip(start) {
        out.push_str(line);
        out.push('\n');
        if step_fn_block(line, &mut tag, &mut atomic) {
            return (out, idx + 1);
        }
    }
    (out, lines.len())
}

fn step_fn_block(line: &str, tag: &mut Option<String>, atomic: &mut bool) -> bool {
    let upper = line.to_ascii_uppercase();
    *atomic |= tag.is_none() && upper.contains("BEGIN ATOMIC");
    if let Some(open) = tag.as_deref() {
        return line.contains(open);
    }
    if let Some(found) = find_dollar_tag(line) {
        let closed = line
            .split_once(&found)
            .is_some_and(|(_, r)| r.contains(&found));
        if !closed {
            *tag = Some(found);
        }
        return closed;
    }
    (*atomic && line.trim_end().eq_ignore_ascii_case("END;"))
        || (!*atomic && line.trim_end().ends_with(';') && upper.contains("RETURN "))
}

fn find_dollar_tag(line: &str) -> Option<String> {
    let bytes = line.as_bytes();
    (0..bytes.len())
        .filter(|&idx| bytes[idx] == b'$')
        .find_map(|idx| dollar_tag_end(bytes, idx + 1).map(|end| line[idx..=end].to_owned()))
}

fn dollar_tag_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut end = start;
    while end < bytes.len() && is_tag_byte(bytes[end], end == start) {
        end += 1;
    }
    (bytes.get(end) == Some(&b'$')).then_some(end)
}

fn is_tag_byte(byte: u8, first: bool) -> bool {
    (byte.is_ascii_alphanumeric() || byte == b'_') && !(first && byte.is_ascii_digit())
}

pub(crate) fn parse_function_manifest(text: &str) -> Result<BTreeMap<String, String>> {
    let mut hashes = BTreeMap::new();
    let mut current: Option<String> = None;
    for (line_no, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if let Some(name) = line.strip_prefix("-- @function:") {
            current = Some(name.trim().to_owned());
        } else if let Some(hash) = line.strip_prefix("-- @migration_hash:") {
            let name = current
                .clone()
                .ok_or_else(|| format!("function_statements.sql:{}: orphan hash", line_no + 1))?;
            hashes.insert(name, hash.trim().to_owned());
        }
    }
    Ok(hashes)
}

pub(crate) fn check_catalog_file(root: &Path, expected: &Catalog) -> Vec<Issue> {
    let path = root.join(CATALOG_REL);
    let Ok(text) = fs::read_to_string(&path) else {
        return vec![Issue::new("sql-catalog-missing", CATALOG_REL)];
    };
    let Ok(parsed) = serde_json::from_str::<Catalog>(&text) else {
        return vec![Issue::new("sql-catalog-stale", CATALOG_REL)];
    };
    if parsed == *expected {
        return Vec::new();
    }
    let issues = diff_catalog(&parsed, expected);
    if issues.is_empty() {
        vec![Issue::new("sql-catalog-stale", CATALOG_REL)]
    } else {
        issues
    }
}

fn diff_catalog(recorded: &Catalog, expected: &Catalog) -> Vec<Issue> {
    let rec: BTreeMap<&str, &CatalogStatement> = recorded
        .statements
        .iter()
        .map(|s| (s.id.as_str(), s))
        .collect();
    let exp: BTreeMap<&str, &CatalogStatement> = expected
        .statements
        .iter()
        .map(|s| (s.id.as_str(), s))
        .collect();
    let mut issues = Vec::new();
    for (id, stmt) in &exp {
        if rec.get(id) != Some(stmt) {
            let file = stmt.sites.first().map_or(CATALOG_REL, |s| s.file.as_str());
            issues.push(Issue::new("sql-catalog-stale", format!("{id}@{file}")));
        }
    }
    for id in rec.keys() {
        if !exp.contains_key(id) {
            issues.push(Issue::new("sql-catalog-stale", format!("removed:{id}")));
        }
    }
    issues
}

pub(crate) fn check_function_manifest(root: &Path, files: &[SourceFile<'_>]) -> Result<Vec<Issue>> {
    let expected = migration_function_hashes(files);
    if expected.is_empty() {
        return Ok(Vec::new());
    }
    let path = root.join(FUNCTIONS_REL);
    let Ok(text) = fs::read_to_string(&path) else {
        return Ok(vec![Issue::new("sql-function-stale", FUNCTIONS_REL)]);
    };
    let recorded = parse_function_manifest(&text)?;
    let mut issues = Vec::new();
    for (name, hash) in &expected {
        if recorded.get(name) != Some(hash) {
            issues.push(Issue::new("sql-function-stale", name.clone()));
        }
    }
    for name in recorded.keys() {
        if !expected.contains_key(name) {
            issues.push(Issue::new("sql-function-stale", format!("removed:{name}")));
        }
    }
    Ok(issues)
}
