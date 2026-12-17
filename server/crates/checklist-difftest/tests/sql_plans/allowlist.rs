use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use super::analyze::PlanFlag;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct AllowEntry {
    pub(super) id: String,
    pub(super) rule: String,
    pub(super) reason: String,
    pub(super) ticket: String,
    pub(super) max_worst_cost: f64,
}

#[derive(Clone, Debug)]
pub(super) struct ObservedFinding {
    pub(super) id: String,
    pub(super) rule: String,
    pub(super) worst_cost: f64,
    pub(super) detail: String,
    pub(super) site: String,
}

pub(super) fn load_allowlist(path: &Path) -> Result<Vec<AllowEntry>, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    parse_allowlist(&text)
}

pub(super) fn parse_allowlist(text: &str) -> Result<Vec<AllowEntry>, String> {
    let mut entries = Vec::new();
    let mut current: Option<BTreeMap<String, String>> = None;
    for (idx, raw) in text.lines().enumerate() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if line == "[[allow]]" {
            flush_entry(&mut current, &mut entries, idx + 1)?;
            current = Some(BTreeMap::new());
            continue;
        }
        let Some(fields) = current.as_mut() else {
            return Err(format!(
                "line {}: unexpected key outside [[allow]]",
                idx + 1
            ));
        };
        let (k, v) = parse_kv(line, idx + 1)?;
        if fields.insert(k.clone(), v).is_some() {
            return Err(format!("line {}: duplicate field {k}", idx + 1));
        }
    }
    flush_entry(&mut current, &mut entries, text.lines().count())?;
    Ok(entries)
}

fn flush_entry(
    current: &mut Option<BTreeMap<String, String>>,
    entries: &mut Vec<AllowEntry>,
    line_no: usize,
) -> Result<(), String> {
    if let Some(fields) = current.take() {
        entries.push(build_entry(fields, line_no)?);
    }
    Ok(())
}

fn strip_comment(line: &str) -> &str {
    let mut in_str = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if !in_str && ch == '#' {
            return &line[..idx];
        }
        advance_quote(ch, &mut in_str, &mut escaped);
    }
    line
}

fn advance_quote(ch: char, in_str: &mut bool, escaped: &mut bool) {
    if !*in_str {
        *in_str = ch == '"';
        return;
    }
    let was_escaped = *escaped;
    *escaped = !was_escaped && ch == '\\';
    if !was_escaped && ch == '"' {
        *in_str = false;
    }
}

fn parse_kv(line: &str, line_no: usize) -> Result<(String, String), String> {
    let Some((raw_k, raw_v)) = line.split_once('=') else {
        return Err(format!("line {line_no}: expected key = value"));
    };
    let key = raw_k.trim().to_owned();
    let val = raw_v.trim();
    if let Some(inner) = val.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
        let unescaped = inner.replace("\\\"", "\"").replace("\\\\", "\\");
        return Ok((key, unescaped));
    }
    Ok((key, val.to_owned()))
}

fn build_entry(fields: BTreeMap<String, String>, line_no: usize) -> Result<AllowEntry, String> {
    let req = |k: &str| -> Result<String, String> {
        fields
            .get(k)
            .filter(|v| !v.trim().is_empty())
            .cloned()
            .ok_or_else(|| format!("allow entry before line {line_no} missing {k}"))
    };
    let max_raw = req("max_worst_cost")?;
    let max_worst_cost: f64 = max_raw
        .parse()
        .map_err(|_| format!("invalid max_worst_cost {max_raw} before line {line_no}"))?;
    let entry = AllowEntry {
        id: req("id")?,
        rule: req("rule")?,
        reason: req("reason")?,
        ticket: req("ticket")?,
        max_worst_cost,
    };
    let unknown: Vec<_> = fields
        .keys()
        .filter(|k| {
            !matches!(
                k.as_str(),
                "id" | "rule" | "reason" | "ticket" | "max_worst_cost"
            )
        })
        .collect();
    if !unknown.is_empty() {
        return Err(format!(
            "unknown allowlist keys before line {line_no}: {unknown:?}"
        ));
    }
    Ok(entry)
}

pub(super) fn evaluate(findings: &[ObservedFinding], entries: &[AllowEntry]) -> Vec<String> {
    let mut errors = Vec::new();
    let mut index: BTreeMap<(String, String), &AllowEntry> = BTreeMap::new();
    for entry in entries {
        let key = (entry.id.clone(), entry.rule.clone());
        if index.insert(key.clone(), entry).is_some() {
            errors.push(format!("duplicate allowlist entry {} {}", key.0, key.1));
        }
    }
    let mut used: BTreeSet<(String, String)> = BTreeSet::new();
    for finding in findings {
        check_finding(finding, &index, &mut used, &mut errors);
    }
    for key in index.keys() {
        if !used.contains(key) {
            errors.push(format!(
                "stale allowlist entry: id={} rule={} (no longer triggered; remove it)",
                key.0, key.1
            ));
        }
    }
    errors
}

fn check_finding(
    finding: &ObservedFinding,
    index: &BTreeMap<(String, String), &AllowEntry>,
    used: &mut BTreeSet<(String, String)>,
    errors: &mut Vec<String>,
) {
    let key = (finding.id.clone(), finding.rule.clone());
    let Some(entry) = index.get(&key) else {
        errors.push(format!(
            "unallowlisted SQL plan finding: id={} rule={} worst_cost={:.1} site={} :: {}",
            finding.id, finding.rule, finding.worst_cost, finding.site, finding.detail
        ));
        return;
    };
    used.insert(key);
    if finding.worst_cost > entry.max_worst_cost {
        errors.push(format!(
            "SQL plan cost regression: id={} rule={} worst_cost={:.1} > max_worst_cost={:.1} ({}) :: {}",
            finding.id, finding.rule, finding.worst_cost, entry.max_worst_cost, entry.ticket, finding.detail
        ));
    }
}

pub(super) fn to_observed(
    id: &str,
    site: &str,
    worst_cost: f64,
    flags: Vec<PlanFlag>,
) -> Vec<ObservedFinding> {
    let mut seen: BTreeMap<String, String> = BTreeMap::new();
    for flag in flags {
        seen.entry(flag.rule.to_owned()).or_insert(flag.detail);
    }
    seen.into_iter()
        .map(|(rule, detail)| ObservedFinding {
            id: id.to_owned(),
            rule,
            worst_cost,
            detail,
            site: site.to_owned(),
        })
        .collect()
}
