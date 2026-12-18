//! JSON code-block, inline call, CLI call, role-capability, and retry-rule checks for CL-662.

use super::{
    catalog::{CatalogSnapshot, Finding, FindingKind},
    skill_tokens::{
        extract_backtick_identifiers, extract_backtick_spans, is_ident, looks_like_command,
    },
};
use checklist_domain::identity::Digest;
use serde_json::{Map, Value};

const ROLE_GUIDES: &[(&str, &str)] = &[
    ("references/worker-guide.md", "worker"),
    ("references/coordinator-guide.md", "coordinator"),
    ("references/reviewer-guide.md", "reviewer"),
];

pub(crate) fn audit_json_examples(
    rel: &str,
    body: &str,
    catalog: &CatalogSnapshot,
    findings: &mut Vec<Finding>,
) {
    let lines: Vec<&str> = body.lines().collect();
    let mut i = 0;
    let mut last_tool: Option<String> = None;
    let mut prev_block_tool: Option<String> = None;
    while i < lines.len() {
        if lines[i].trim() != "```json" {
            record_line_tool(lines[i], catalog, &mut last_tool);
            i += 1;
            continue;
        }
        let start = i;
        let (end, block) = collect_fenced_block(&lines, start + 1);
        let after = find_next_nonempty(&lines, end + 1);
        let before = find_prev_nonempty(&lines, start);
        let fallback = prev_block_tool.as_deref().or(last_tool.as_deref());
        let resolved = validate_json_block(
            rel,
            start + 1,
            &block,
            (before, after, fallback),
            catalog,
            findings,
        );
        if resolved.is_some() {
            prev_block_tool = resolved;
        }
        i = end + 1;
    }
}

fn record_line_tool(line: &str, catalog: &CatalogSnapshot, last_tool: &mut Option<String>) {
    for tok in extract_backtick_identifiers(line) {
        if catalog.tools.contains_key(&tok) {
            *last_tool = Some(tok);
        }
    }
}

fn collect_fenced_block(lines: &[&str], start: usize) -> (usize, String) {
    let mut i = start;
    let mut block = String::new();
    while i < lines.len() && lines[i].trim() != "```" {
        block.push_str(lines[i]);
        block.push('\n');
        i += 1;
    }
    (i, block)
}

fn find_prev_nonempty<'a>(lines: &'a [&'a str], start: usize) -> Option<&'a str> {
    (0..start).rev().find_map(|idx| {
        let t = lines[idx].trim();
        (!t.is_empty()).then_some(t)
    })
}

fn find_next_nonempty<'a>(lines: &'a [&'a str], start: usize) -> Option<&'a str> {
    (start..lines.len()).find_map(|idx| {
        let t = lines[idx].trim();
        (!t.is_empty()).then_some(t)
    })
}

fn validate_json_block(
    rel: &str,
    line: usize,
    raw: &str,
    ctx: (Option<&str>, Option<&str>, Option<&str>),
    catalog: &CatalogSnapshot,
    findings: &mut Vec<Finding>,
) -> Option<String> {
    let Ok(value) = serde_json::from_str::<Value>(raw) else {
        findings.push(Finding::new(
            FindingKind::StaleArgument,
            rel,
            format!("json@{line}"),
            "invalid JSON example block",
        ));
        return None;
    };
    let obj = value.as_object()?;
    let tool_name = resolve_block_tool(ctx, obj, catalog, rel, line, findings)?;
    check_tool_args_and_role(rel, line, &tool_name, obj, catalog, findings);
    check_report_text_digest(rel, line, &tool_name, obj, findings);
    Some(tool_name)
}

fn resolve_block_tool(
    (before, after, last_tool): (Option<&str>, Option<&str>, Option<&str>),
    obj: &Map<String, Value>,
    catalog: &CatalogSnapshot,
    rel: &str,
    line: usize,
    findings: &mut Vec<Finding>,
) -> Option<String> {
    let mut candidates = collect_prev_candidates(before, catalog, rel, line, findings)?;
    if candidates.is_empty()
        && let Some(next) = after
    {
        candidates.extend(
            extract_backtick_identifiers(next)
                .into_iter()
                .filter(|t| catalog.tools.contains_key(t.as_str())),
        );
    }
    select_best_candidate(candidates, last_tool, obj, catalog)
}

fn collect_prev_candidates(
    before: Option<&str>,
    catalog: &CatalogSnapshot,
    rel: &str,
    line: usize,
    findings: &mut Vec<Finding>,
) -> Option<Vec<String>> {
    let Some(prev) = before else {
        return Some(Vec::new());
    };
    let prev_tokens = extract_backtick_identifiers(prev);
    if let Some(bad) = prev_tokens
        .iter()
        .find(|t| looks_like_command(t) && !catalog.tools.contains_key(t.as_str()))
    {
        findings.push(Finding::new(
            FindingKind::UnsupportedMethod,
            rel,
            bad,
            format!("line {line}: JSON example cites unsupported command `{bad}`"),
        ));
        return None;
    }
    Some(
        prev_tokens
            .into_iter()
            .filter(|t| catalog.tools.contains_key(t.as_str()))
            .collect(),
    )
}

fn select_best_candidate(
    candidates: Vec<String>,
    last_tool: Option<&str>,
    obj: &Map<String, Value>,
    catalog: &CatalogSnapshot,
) -> Option<String> {
    if candidates.is_empty() {
        return last_tool.map(str::to_owned);
    }
    let full_match = |name: &str| {
        catalog
            .tools
            .get(name)
            .is_some_and(|spec| obj.keys().all(|k| spec.properties.contains(k)))
    };
    if !candidates.iter().any(|name| full_match(name))
        && let Some(prev) = last_tool
        && full_match(prev)
    {
        return Some(prev.to_owned());
    }
    candidates
        .into_iter()
        .enumerate()
        .max_by_key(|(idx, name)| {
            let score = catalog
                .tools
                .get(name)
                .map(|spec| obj.keys().filter(|k| spec.properties.contains(*k)).count())
                .unwrap_or(0);
            (score, *idx)
        })
        .map(|(_, name)| name)
}

fn check_tool_args_and_role(
    rel: &str,
    line: usize,
    tool_name: &str,
    obj: &Map<String, Value>,
    catalog: &CatalogSnapshot,
    findings: &mut Vec<Finding>,
) {
    let Some(spec) = catalog.tools.get(tool_name) else {
        findings.push(Finding::new(
            FindingKind::UnsupportedMethod,
            rel,
            tool_name,
            format!("line {line}: tool `{tool_name}` is absent from live catalog"),
        ));
        return;
    };
    check_tool_metadata(rel, line, tool_name, spec, findings);
    for key in obj.keys() {
        if !spec.properties.contains(key) {
            findings.push(Finding::new(
                FindingKind::StaleArgument,
                rel,
                tool_name,
                format!("line {line}: argument `{key}` is not in live `{tool_name}` inputSchema"),
            ));
        }
        if key == "command_id" && !spec.read_only {
            findings.push(Finding::new(
                FindingKind::MismatchedRetryRule,
                rel,
                tool_name,
                format!(
                    "line {line}: fresh write example for `{tool_name}` must omit `command_id`"
                ),
            ));
        }
    }
    if let Some(schema) = spec.input_schema.as_ref() {
        super::schema_walk::check_nested_top_properties(
            (rel, line, tool_name),
            obj,
            schema,
            findings,
        );
    }
    if let Some((_, role)) = ROLE_GUIDES.iter().find(|(guide, _)| *guide == rel)
        && !catalog.role_allows(role, tool_name)
    {
        findings.push(Finding::new(
            FindingKind::HiddenCapability,
            rel,
            tool_name,
            format!("line {line}: `{tool_name}` is not advertised to the `{role}` role catalog"),
        ));
    }
}

fn check_tool_metadata(
    rel: &str,
    line: usize,
    tool_name: &str,
    spec: &super::catalog::ToolSpec,
    findings: &mut Vec<Finding>,
) {
    if !["Work: ", "Coordination: ", "Review: ", "Admin: "]
        .iter()
        .any(|prefix| spec.description.starts_with(prefix))
    {
        findings.push(Finding::new(
            FindingKind::HiddenCapability,
            rel,
            tool_name,
            format!("line {line}: catalog tool `{tool_name}` lacks a set-label prefix"),
        ));
    }
    if !spec.read_only && spec.required.contains("command_id") {
        findings.push(Finding::new(
            FindingKind::MismatchedRetryRule,
            rel,
            tool_name,
            format!("line {line}: catalog tool `{tool_name}` marks command_id required"),
        ));
    }
}

fn check_report_text_digest(
    rel: &str,
    line: usize,
    tool_name: &str,
    obj: &Map<String, Value>,
    findings: &mut Vec<Finding>,
) {
    if tool_name != "attachment_add" {
        return;
    }
    let Some(source) = obj.get("source").and_then(Value::as_object) else {
        return;
    };
    if source.get("kind").and_then(Value::as_str) != Some("report_text") {
        return;
    }
    let Some(text) = source.get("text").and_then(Value::as_str) else {
        return;
    };
    let expected = Digest::hash(text.as_bytes()).to_string();
    if obj.get("expected_sha256").and_then(Value::as_str) != Some(expected.as_str()) {
        findings.push(Finding::new(
            FindingKind::StaleArgument,
            rel,
            tool_name,
            format!("line {line}: report_text expected_sha256 does not match UTF-8 text digest"),
        ));
    }
}

pub(crate) fn audit_inline_and_cli_calls(
    rel: &str,
    body: &str,
    catalog: &CatalogSnapshot,
    findings: &mut Vec<Finding>,
) {
    for (idx, line) in body.lines().enumerate() {
        check_inline_calls_in_line(rel, idx + 1, line, catalog, findings);
        check_cli_calls_in_line(rel, idx + 1, line, catalog, findings);
    }
}

fn check_inline_calls_in_line(
    rel: &str,
    line_no: usize,
    line: &str,
    catalog: &CatalogSnapshot,
    findings: &mut Vec<Finding>,
) {
    for span in extract_backtick_spans(line) {
        let Some((name, rest)) = span.split_once('(') else {
            continue;
        };
        if !is_ident(name) || !rest.ends_with(')') {
            continue;
        }
        let inner = &rest[..rest.len() - 1];
        if !inner.starts_with('{') || !inner.ends_with('}') {
            continue;
        }
        if !catalog.tools.contains_key(name) {
            findings.push(Finding::new(
                FindingKind::UnsupportedMethod,
                rel,
                name,
                format!("line {line_no}: inline call targets unsupported method `{name}`"),
            ));
            continue;
        }
        if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(inner) {
            check_tool_args_and_role(rel, line_no, name, &map, catalog, findings);
        }
    }
}

fn check_cli_calls_in_line(
    rel: &str,
    line_no: usize,
    line: &str,
    catalog: &CatalogSnapshot,
    findings: &mut Vec<Finding>,
) {
    let mut rest = line;
    while let Some(pos) = rest.find("checklist call ") {
        rest = &rest[pos + "checklist call ".len()..];
        check_cli_command_token(rel, line_no, rest, catalog, findings);
    }
}

fn check_cli_command_token(
    rel: &str,
    line_no: usize,
    rest: &str,
    catalog: &CatalogSnapshot,
    findings: &mut Vec<Finding>,
) {
    for tok in rest.split_whitespace() {
        if tok.starts_with('<') || tok.starts_with("`<") {
            return;
        }
        let clean = tok.trim_matches(|c: char| !c.is_alphanumeric() && c != '_' && c != '-');
        if clean.is_empty() || clean.starts_with('-') {
            continue;
        }
        if is_ident(clean) && !catalog.tools.contains_key(clean) {
            findings.push(Finding::new(
                FindingKind::UnsupportedMethod,
                rel,
                clean,
                format!("line {line_no}: `checklist call {clean}` targets unsupported method"),
            ));
        }
        return;
    }
}
