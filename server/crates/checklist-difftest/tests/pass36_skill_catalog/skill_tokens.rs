//! Token, text extraction, and inline/CLI/retry helpers shared by skill and prompt auditors.

use super::catalog::{CatalogSnapshot, Finding, FindingKind};
use serde_json::Value;

const COMMAND_PREFIXES: &str = "task_,work_,review_,batch_,triage_,epic_,project_,policy_,\
message_,session_,attachment_,backup_,cleanup_,human_request_,media_,storage_,operation_,\
command_,finding_,direction_,group_,history_,changes_,relation_,import_,release_set_,\
wait_notice_,codex_,agent_,service_,my_";

const NON_TOOL_IDENTIFIERS: &str = "task_id,project_id,triage_id,batch_id,session_id,command_id,\
operation_id,direction_cursor,policy_revision,review_request_id,review_assessment,\
project_instruction_refs,project_requirements,triage_membership,triage_revision,\
human_request_id,agent_rule_changes,project_setup_required,attachment_unavailable,\
finding_refs_missing,source_targets_limit,source_relevance,ticket_revision";

const RETRY_RULE_FILES: &[&str] = &[
    "SKILL.md",
    "references/quick-start.md",
    "references/mcp-usage.md",
    "references/setup.md",
    "references/worker-guide.md",
];

pub(crate) fn extract_backtick_spans(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut parts = line.split('`');
    let _ = parts.next();
    while let Some(code) = parts.next() {
        out.push(code);
        if parts.next().is_none() {
            break;
        }
    }
    out
}

pub(crate) fn extract_backtick_identifiers(line: &str) -> Vec<String> {
    extract_backtick_spans(line)
        .into_iter()
        .filter(|s| is_ident(s))
        .map(str::to_owned)
        .collect()
}

pub(crate) fn is_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

pub(crate) fn looks_like_command(ident: &str) -> bool {
    let matches_prefix = COMMAND_PREFIXES
        .split(',')
        .any(|prefix| ident.starts_with(prefix));
    matches_prefix && !NON_TOOL_IDENTIFIERS.split(',').any(|item| item == ident)
}

pub(crate) fn audit_skill_retry_rules(
    rel: &str,
    body: &str,
    catalog: &CatalogSnapshot,
    findings: &mut Vec<Finding>,
) {
    let lower = body.to_ascii_lowercase();
    if lower.contains("generate a fresh uuid") || lower.contains("fresh uuid command_id") {
        findings.push(Finding::new(
            FindingKind::MismatchedRetryRule,
            rel,
            "command_id",
            "skill instructs generating a fresh client UUID command_id on new writes",
        ));
    }
    if !RETRY_RULE_FILES.contains(&rel) {
        return;
    }
    if catalog
        .instructions
        .contains("Omit command_id on new writes")
        && !lower.contains("omit `command_id`")
        && !lower.contains("omit command_id")
    {
        findings.push(Finding::new(
            FindingKind::MismatchedRetryRule,
            rel,
            "command_id",
            "missing retry rule to omit command_id on new writes",
        ));
    }
}

pub(crate) fn extract_codex_prompt_lines(src: &str) -> String {
    extract_quoted_literals(src)
        .into_iter()
        .filter(|s| s.contains("Unsent") || s.contains("Press Send") || s.contains("Native Codex"))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn extract_quoted_literals(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in src.lines() {
        extract_quoted_from_line(line, &mut out);
    }
    out
}

fn extract_quoted_from_line(mut rest: &str, out: &mut Vec<String>) {
    while let Some(start) = rest.find('"') {
        rest = &rest[start + 1..];
        let Some(end) = rest.find('"') else {
            break;
        };
        out.push(rest[..end].to_owned());
        rest = &rest[end + 1..];
    }
}

pub(crate) fn extract_triple_quoted(src: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut rest = src;
    while let Some(start) = rest.find("\"\"\"") {
        rest = &rest[start + 3..];
        let Some(end) = rest.find("\"\"\"") else {
            break;
        };
        blocks.push(rest[..end].to_owned());
        rest = &rest[end + 3..];
    }
    blocks
}

pub(crate) fn extract_swift_dict_keys(src: &str, marker: &str) -> Vec<String> {
    let Some(pos) = src.find(marker) else {
        return Vec::new();
    };
    let slice = &src[pos..];
    let Some(open) = slice.find('[') else {
        return Vec::new();
    };
    let Some(close) = slice[open..].find(']') else {
        return Vec::new();
    };
    let body = &slice[open + 1..open + close];
    let mut keys = Vec::new();
    for entry in body.split(',') {
        let trimmed = entry.trim();
        if let Some(after_q) = trimmed.strip_prefix('"')
            && let Some((key, _)) = after_q.split_once("\":")
        {
            keys.push(key.to_owned());
        }
    }
    keys
}

pub(crate) fn extract_inline_json_keys(text: &str) -> Vec<String> {
    let Some(start) = text.find('{') else {
        return Vec::new();
    };
    let Some(end) = text[start..].find('}') else {
        return Vec::new();
    };
    let raw = &text[start..=start + end];
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    map.keys().cloned().collect()
}
