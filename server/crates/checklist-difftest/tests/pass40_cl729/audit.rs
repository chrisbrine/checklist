//! Markdown table, link, anchor, budget, and privacy drift auditor for CL-729.

use super::catalog::CompiledTool;
use checklist_domain::catalog_rules::ToolSet;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

const REFERENCE_MAX_BYTES: usize = 4_096;
pub(crate) const INDEX_FILE: &str = "tool-index.md";
pub(crate) const LOOKUP_FILE: &str = "tool-index-lookup.md";
pub(crate) const SECTION_FILES: &[(&str, ToolSet)] = &[
    ("tool-index-work.md", ToolSet::Work),
    ("tool-index-work-comms.md", ToolSet::Work),
    ("tool-index-work-integrations.md", ToolSet::Work),
    ("tool-index-coordination.md", ToolSet::Coordination),
    ("tool-index-coordination-batches.md", ToolSet::Coordination),
    ("tool-index-coordination-flow.md", ToolSet::Coordination),
    ("tool-index-review.md", ToolSet::Review),
    ("tool-index-admin.md", ToolSet::Admin),
    ("tool-index-admin-storage.md", ToolSet::Admin),
    ("tool-index-admin-media.md", ToolSet::Admin),
    ("tool-index-admin-media-ops.md", ToolSet::Admin),
    ("tool-index-admin-integrations.md", ToolSet::Admin),
];

pub(crate) fn load_index_files(refs_dir: &Path) -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(refs_dir)
        .expect("read references dir")
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("tool-index") && name.ends_with(".md") {
            let text = fs::read_to_string(entry.path()).expect("read index md");
            files.insert(name, text);
        }
    }
    files
}

pub(crate) fn extract_md_links(body: &str) -> Vec<String> {
    body.split("](")
        .skip(1)
        .filter_map(|segment| segment.split_once(')').map(|(target, _)| target.trim()))
        .filter(|target| !target.is_empty() && !target.contains("://"))
        .map(str::to_owned)
        .collect()
}

pub(crate) fn audit_index_map(
    files: &BTreeMap<String, String>,
    catalog: &BTreeMap<String, CompiledTool>,
    refs_dir: &Path,
) -> Vec<String> {
    let mut errors = Vec::new();
    audit_section_tables(files, catalog, &mut errors);
    audit_links_budgets_and_privacy(files, refs_dir, &mut errors);
    errors
}

fn parse_backtick_tokens(text: &str) -> Vec<String> {
    text.split('`')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

fn parse_section_rows(body: &str) -> Vec<(String, Vec<String>)> {
    let mut rows = Vec::new();
    for line in body.lines() {
        if !line.starts_with("| `") {
            continue;
        }
        let cols: Vec<&str> = line.split('|').collect();
        if cols.len() < 4 {
            continue;
        }
        let Some(name) = parse_backtick_tokens(cols[1]).into_iter().next() else {
            continue;
        };
        let sel_col = cols[2].trim();
        let selectors = if sel_col == "—" {
            Vec::new()
        } else {
            parse_backtick_tokens(sel_col)
        };
        rows.push((name, selectors));
    }
    rows
}

fn audit_section_tables(
    files: &BTreeMap<String, String>,
    catalog: &BTreeMap<String, CompiledTool>,
    errors: &mut Vec<String>,
) {
    let mut seen: BTreeMap<String, String> = BTreeMap::new();
    for &(file, expected_set) in SECTION_FILES {
        let Some(body) = files.get(file) else {
            errors.push(format!("missing section file {file}"));
            continue;
        };
        audit_section_body(file, expected_set, body, &mut seen, catalog, errors);
    }
    for name in catalog.keys() {
        if !seen.contains_key(name) {
            errors.push(format!("missing method `{name}` in generated index"));
        }
    }
}

fn audit_section_body(
    file: &str,
    expected_set: ToolSet,
    body: &str,
    seen: &mut BTreeMap<String, String>,
    catalog: &BTreeMap<String, CompiledTool>,
    errors: &mut Vec<String>,
) {
    for (name, selectors) in parse_section_rows(body) {
        if let Some(prev) = seen.insert(name.clone(), file.to_owned()) {
            errors.push(format!(
                "{file}: duplicate method `{name}` (also in {prev})"
            ));
        }
        check_table_row(file, expected_set, &name, &selectors, catalog, errors);
    }
}

fn check_table_row(
    file: &str,
    expected_set: ToolSet,
    name: &str,
    selectors: &[String],
    catalog: &BTreeMap<String, CompiledTool>,
    errors: &mut Vec<String>,
) {
    match catalog.get(name) {
        None => errors.push(format!("{file}: renamed or unknown method `{name}`")),
        Some(spec) if spec.tool_set != expected_set => {
            errors.push(format!("{file}: unclassified/misplaced method `{name}`"));
        }
        Some(spec) if selectors != spec.required.as_slice() => {
            errors.push(format!("{file}: changed required selectors for `{name}`"));
        }
        Some(_) => {}
    }
}

fn audit_links_budgets_and_privacy(
    files: &BTreeMap<String, String>,
    refs_dir: &Path,
    errors: &mut Vec<String>,
) {
    let skill_root = refs_dir
        .parent()
        .expect("skill root")
        .canonicalize()
        .expect("canon skill root");
    let hub_links: BTreeSet<String> = files
        .get(INDEX_FILE)
        .map(|body| extract_md_links(body).into_iter().collect())
        .unwrap_or_default();
    for (name, body) in files {
        if body.len() > REFERENCE_MAX_BYTES {
            errors.push(format!("{name}: exceeds {REFERENCE_MAX_BYTES} B"));
        }
        if name != INDEX_FILE && !hub_links.contains(name) {
            errors.push(format!("{INDEX_FILE}: does not link split section {name}"));
        }
        check_privacy_markers(name, body, errors);
        for target in extract_md_links(body) {
            check_single_link(name, &target, files, refs_dir, &skill_root, errors);
        }
    }
}

fn check_privacy_markers(name: &str, body: &str, errors: &mut Vec<String>) {
    let forbidden_markers = [
        concat!("/", "Users/"),
        concat!("/", "home/"),
        concat!("PRIVATE ", "KEY-----"),
        concat!("/", "evidence/"),
        concat!("a3854aea-", "b62c-4fbc-", "b86b-40ce4a4f0cd6"),
    ];
    for forbidden in forbidden_markers {
        if body.contains(forbidden) {
            errors.push(format!(
                "{name}: forbidden private identifier `{forbidden}`"
            ));
        }
    }
}

fn slugify_char(ch: char) -> Option<char> {
    if matches!(ch, '`' | '*' | '_' | '~') {
        return None;
    }
    if ch.is_alphanumeric() || ch == '-' {
        return Some(ch.to_ascii_lowercase());
    }
    ch.is_whitespace().then_some('-')
}

fn heading_anchors(body: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for line in body.lines() {
        let trimmed = line.trim_start();
        if !trimmed.starts_with('#') {
            continue;
        }
        let title = trimmed.trim_start_matches('#').trim();
        let slug: String = title.chars().filter_map(slugify_char).collect();
        out.insert(slug);
    }
    out
}

fn check_single_link(
    source: &str,
    target: &str,
    files: &BTreeMap<String, String>,
    refs_dir: &Path,
    skill_root: &Path,
    errors: &mut Vec<String>,
) {
    let (file_part, anchor) = target
        .split_once('#')
        .map_or((target, None), |(f, a)| (f, Some(a)));
    let dest = if file_part.is_empty() {
        refs_dir.join(source)
    } else {
        refs_dir.join(file_part)
    };
    let Ok(canon) = dest.canonicalize() else {
        errors.push(format!("{source}: broken reference `{target}`"));
        return;
    };
    if !canon.starts_with(skill_root) {
        errors.push(format!("{source}: link escapes skill package `{target}`"));
        return;
    }
    if let Some(frag) = anchor {
        let content = files
            .get(file_part)
            .cloned()
            .or_else(|| fs::read_to_string(&canon).ok())
            .unwrap_or_default();
        if !heading_anchors(&content).contains(frag) {
            errors.push(format!("{source}: broken reference anchor `{target}`"));
        }
    }
}
