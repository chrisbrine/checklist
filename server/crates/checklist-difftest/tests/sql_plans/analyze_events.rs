use serde_json::Value;

use super::analyze::PlanFlag;

pub(super) fn max_events_append_partitions(node: &Value) -> usize {
    let mut best = 0;
    let nt = node["Node Type"].as_str().unwrap_or("");
    if matches!(nt, "Append" | "Merge Append") {
        best = best.max(collect_events_branch_scans(node).len());
    }
    for child in node["Plans"].as_array().into_iter().flatten() {
        best = best.max(max_events_append_partitions(child));
    }
    best
}

pub(super) fn check_unpruned_events(
    node: &Value,
    nt: &str,
    custom_max_events: Option<usize>,
    flags: &mut Vec<PlanFlag>,
) {
    if !matches!(nt, "Append" | "Merge Append") {
        return;
    }
    let scans = collect_events_branch_scans(node);
    let ev_count = scans.len();
    if ev_count < 4 || node["Subplans Removed"].as_u64().is_some_and(|n| n > 0) {
        return;
    }
    if is_pruned_events_append(&scans, ev_count, custom_max_events) {
        return;
    }
    flags.push(PlanFlag {
        rule: "unpruned_partitions",
        detail: format!("{nt} over {ev_count} events partitions without occurred_at pruning"),
    });
}

fn is_pruned_events_append(
    scans: &[&Value],
    ev_count: usize,
    custom_max_events: Option<usize>,
) -> bool {
    let custom_pruned = custom_max_events.is_some_and(|custom| custom < ev_count);
    let mut has_param_bound = false;
    for scan in scans {
        let Some(uses_param) = scan_occurred_at_bound(scan) else {
            return false;
        };
        has_param_bound |= uses_param;
    }
    if has_param_bound && custom_max_events.is_some() {
        return custom_pruned;
    }
    true
}

fn collect_events_branch_scans(append: &Value) -> Vec<&Value> {
    append["Plans"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(first_events_scan)
        .collect()
}

fn first_events_scan(node: &Value) -> Option<&Value> {
    if node["Relation Name"]
        .as_str()
        .is_some_and(|r| r.starts_with("events_"))
    {
        return Some(node);
    }
    let nt = node["Node Type"].as_str().unwrap_or("");
    if matches!(nt, "Append" | "Merge Append") {
        return None;
    }
    node["Plans"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(first_events_scan)
}

fn scan_occurred_at_bound(scan: &Value) -> Option<bool> {
    for key in ["Index Cond", "Recheck Cond", "Filter"] {
        if let Some(text) = scan[key].as_str()
            && let Some(uses_param) = conjunctive_occurred_at_bound(text)
        {
            return Some(uses_param);
        }
    }
    for child in scan["Plans"].as_array().into_iter().flatten() {
        if child["Node Type"].as_str() == Some("Bitmap Index Scan")
            && let Some(text) = child["Index Cond"].as_str()
            && let Some(uses_param) = conjunctive_occurred_at_bound(text)
        {
            return Some(uses_param);
        }
    }
    None
}

fn conjunctive_occurred_at_bound(text: &str) -> Option<bool> {
    let inner = strip_outer_parens(text.trim());
    for clause in split_top_level_and(inner) {
        let trimmed = strip_outer_parens(clause.trim());
        if contains_top_level_or(trimmed) {
            continue;
        }
        if let Some(uses_param) = parse_occurred_at_cmp(trimmed) {
            return Some(uses_param);
        }
    }
    None
}

fn parse_occurred_at_cmp(clause: &str) -> Option<bool> {
    if let Some(rhs) = strip_occurred_at_lhs(clause) {
        return Some(rhs.contains('$'));
    }
    strip_occurred_at_rhs(clause).map(|lhs| lhs.contains('$'))
}

fn strip_occurred_at_lhs(clause: &str) -> Option<&str> {
    let rest = strip_col_prefix(clause, "occurred_at")?;
    strip_cmp_op(rest.trim_start())
}

fn strip_occurred_at_rhs(clause: &str) -> Option<&str> {
    let mut depth = 0usize;
    for (idx, &b) in clause.as_bytes().iter().enumerate() {
        match b {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            _ if depth == 0 && rhs_is_occurred_at(&clause[idx..]) => {
                return Some(clause[..idx].trim());
            }
            _ => (),
        }
    }
    None
}

fn rhs_is_occurred_at(tail: &str) -> bool {
    strip_cmp_op(tail).is_some_and(|rhs| {
        strip_col_prefix(rhs.trim_start(), "occurred_at").is_some_and(|rem| rem.trim().is_empty())
    })
}

fn strip_col_prefix<'a>(text: &'a str, col: &str) -> Option<&'a str> {
    let cleaned = strip_outer_parens(text.trim());
    if let Some(rest) = cleaned.strip_prefix(col)
        && !rest
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':')
    {
        return Some(rest);
    }
    let dot = cleaned.find('.')?;
    let qual = &cleaned[..dot];
    if qual.is_empty() || !qual.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    let rest = cleaned[dot + 1..].strip_prefix(col)?;
    (!rest
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':'))
    .then_some(rest)
}

fn strip_cmp_op(text: &str) -> Option<&str> {
    if text.starts_with("<>") {
        return None;
    }
    ["<=", ">=", "=", "<", ">"]
        .into_iter()
        .find_map(|op| text.strip_prefix(op).map(str::trim_start))
}

fn strip_outer_parens(mut text: &str) -> &str {
    while text.starts_with('(') && text.ends_with(')') && parens_wrap_all(text) {
        text = text[1..text.len() - 1].trim();
    }
    text
}

fn parens_wrap_all(text: &str) -> bool {
    let mut depth = 0usize;
    for (idx, ch) in text.char_indices() {
        depth = match ch {
            '(' => depth + 1,
            ')' => depth.saturating_sub(1),
            _ => depth,
        };
        if ch == ')' && depth == 0 && idx + 1 < text.len() {
            return false;
        }
    }
    depth == 0
}

fn split_top_level_and(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    let bytes = text.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        match bytes[idx] {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            _ if depth == 0 && text[idx..].starts_with(" AND ") => {
                out.push(&text[start..idx]);
                idx += 5;
                start = idx;
                continue;
            }
            _ => (),
        }
        idx += 1;
    }
    out.push(&text[start..]);
    out
}

fn contains_top_level_or(text: &str) -> bool {
    let mut depth = 0usize;
    for (idx, ch) in text.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 && text[idx..].starts_with(" OR ") => return true,
            _ => (),
        }
    }
    false
}
