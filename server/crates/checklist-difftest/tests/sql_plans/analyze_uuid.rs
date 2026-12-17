use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::analyze::PlanFlag;

type AliasMap = BTreeMap<String, BTreeSet<String>>;

pub(super) fn check_uuid_casts(
    node: &Value,
    parent: Option<&Value>,
    uuid_cols: &BTreeSet<(String, String)>,
    flags: &mut Vec<PlanFlag>,
) {
    let nt = node["Node Type"].as_str().unwrap_or("");
    let keys: &[&str] = match nt {
        "Seq Scan" | "Index Scan" | "Index Only Scan" | "Bitmap Heap Scan"
        | "Bitmap Index Scan" | "Tid Scan" => &["Filter", "Index Cond", "Recheck Cond"],
        "Nested Loop" | "Hash Join" | "Merge Join" => {
            &["Join Filter", "Hash Cond", "Merge Cond", "Filter"]
        }
        _ => return,
    };
    let mut local_aliases = AliasMap::new();
    collect_aliases(node, &mut local_aliases);
    if local_aliases.is_empty()
        && nt == "Bitmap Index Scan"
        && let Some(p) = parent
    {
        record_node_alias(p, &mut local_aliases);
    }
    let node_rels = collect_node_relations(node, parent, &local_aliases);
    for &key in keys {
        let Some(text) = node[key].as_str() else {
            continue;
        };
        if let Some((rel, col)) = find_uuid_text_cast(text, &node_rels, &local_aliases, uuid_cols) {
            flags.push(PlanFlag {
                rule: "uuid_text_cast",
                detail: format!("{nt} {rel}: uuid column {col} compared as text ({key}: {text})"),
            });
            return;
        }
    }
}

fn collect_aliases(node: &Value, out: &mut AliasMap) {
    record_node_alias(node, out);
    for child in node["Plans"].as_array().into_iter().flatten() {
        collect_aliases(child, out);
    }
}

fn record_node_alias(node: &Value, out: &mut AliasMap) {
    if let Some(rel) = node["Relation Name"].as_str() {
        out.entry(rel.to_owned())
            .or_default()
            .insert(rel.to_owned());
        if let Some(alias) = node["Alias"].as_str() {
            out.entry(alias.to_owned())
                .or_default()
                .insert(rel.to_owned());
        }
    }
}

fn collect_node_relations(
    node: &Value,
    parent: Option<&Value>,
    local_aliases: &AliasMap,
) -> BTreeSet<String> {
    if let Some(rel) = node["Relation Name"].as_str() {
        return BTreeSet::from([rel.to_owned()]);
    }
    if !local_aliases.is_empty() {
        return local_aliases.values().flatten().cloned().collect();
    }
    parent
        .and_then(|p| p["Relation Name"].as_str())
        .map(|rel| BTreeSet::from([rel.to_owned()]))
        .unwrap_or_default()
}

fn find_uuid_text_cast(
    text: &str,
    node_rels: &BTreeSet<String>,
    local_aliases: &AliasMap,
    uuid_cols: &BTreeSet<(String, String)>,
) -> Option<(String, String)> {
    let mut offset = 0usize;
    while let Some(rel_pos) = text[offset..].find("::text") {
        let pos = offset + rel_pos;
        if let Some(found) = check_cast_at(text, pos, node_rels, local_aliases, uuid_cols) {
            return Some(found);
        }
        offset = pos + 6;
    }
    None
}

fn check_cast_at(
    text: &str,
    pos: usize,
    node_rels: &BTreeSet<String>,
    local_aliases: &AliasMap,
    uuid_cols: &BTreeSet<(String, String)>,
) -> Option<(String, String)> {
    let (qual, col, lhs_start) = extract_cast_target(&text[..pos])?;
    if !is_comparison_context(text, lhs_start, pos + 6) {
        return None;
    }
    let rel = resolve_uuid_relation(qual, col, node_rels, local_aliases, uuid_cols)?;
    Some((rel, col.to_owned()))
}

fn extract_cast_target(before: &str) -> Option<(Option<&str>, &str, usize)> {
    let trimmed = before.trim_end_matches(|c: char| c == ')' || c.is_ascii_whitespace());
    let col_start = trimmed
        .rfind(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .map_or(0, |i| i + 1);
    let col = &trimmed[col_start..];
    if col.is_empty() {
        return None;
    }
    let prefix = &trimmed[..col_start];
    if let Some(before_dot) = prefix.strip_suffix('.') {
        let qual_start = before_dot
            .rfind(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .map_or(0, |i| i + 1);
        let qual = &before_dot[qual_start..];
        let valid = !qual.is_empty() && valid_target_boundary(&before_dot[..qual_start]);
        return valid.then_some((Some(qual), col, qual_start));
    }
    valid_target_boundary(prefix).then_some((None, col, col_start))
}

fn valid_target_boundary(prefix: &str) -> bool {
    let trimmed = prefix.trim_end();
    if trimmed.ends_with("->") || trimmed.ends_with("::") {
        return false;
    }
    trimmed
        .chars()
        .last()
        .is_none_or(|c| !matches!(c, '\'' | '"'))
}

fn is_comparison_context(text: &str, lhs_start: usize, after_cast: usize) -> bool {
    let after =
        text[after_cast..].trim_start_matches(|c: char| c == ')' || c.is_ascii_whitespace());
    let before = text[..lhs_start].trim_end_matches(|c: char| c == '(' || c.is_ascii_whitespace());
    if before.ends_with("||") || after.starts_with("||") {
        return false;
    }
    let after_cmp = ["::text =", "=", "<>", "!=", "<", ">", "~~", "!~~"]
        .into_iter()
        .any(|op| after.starts_with(op));
    if after_cmp {
        return true;
    }
    ["=", "<>", "!=", "<", ">", "~~", "!~~"]
        .into_iter()
        .any(|op| before.ends_with(op))
}

fn resolve_uuid_relation(
    qual: Option<&str>,
    col: &str,
    node_rels: &BTreeSet<String>,
    local_aliases: &AliasMap,
    uuid_cols: &BTreeSet<(String, String)>,
) -> Option<String> {
    let Some(q) = qual else {
        return find_uuid_in_rels(node_rels, col, uuid_cols);
    };
    local_aliases
        .get(q)
        .and_then(|rels| find_uuid_in_rels(rels, col, uuid_cols))
}

fn find_uuid_in_rels(
    rels: &BTreeSet<String>,
    col: &str,
    uuid_cols: &BTreeSet<(String, String)>,
) -> Option<String> {
    rels.iter()
        .find(|rel| uuid_cols.contains(&((*rel).clone(), col.to_owned())))
        .cloned()
}
