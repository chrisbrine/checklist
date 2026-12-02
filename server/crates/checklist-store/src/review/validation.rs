//! Bounded JSON validation for the review command fragment.

use checklist_domain::review::Verdict;
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(super) fn verdict(args: &Value) -> Result<Verdict, &'static str> {
    let blocked_on = args
        .get("blocked_on")
        .map(|value| text(value, 40))
        .transpose()?;
    let verdict = Verdict::parse(text(&args["verdict"], 40)?, blocked_on)?;
    match verdict {
        Verdict::ImplementationBlocked | Verdict::EvidenceMissing | Verdict::NotRun => {
            text(&args["reason"], 8_000)?;
        }
        Verdict::ReviewerBlocked if args.get("reason").is_some() => {
            text(&args["reason"], 8_000)?;
        }
        Verdict::Pass | Verdict::Reject if args.get("reason").is_some() => {
            return Err("INVALID_INPUT");
        }
        _ => (),
    }
    if verdict == Verdict::NotRun {
        text(&args["check"], 200)?;
    } else if args.get("check").is_some() {
        return Err("INVALID_INPUT");
    }
    if matches!(verdict, Verdict::EvidenceMissing | Verdict::NotRun)
        && (!array(args, "findings", 100)?.is_empty()
            || !array(args, "finding_resolutions", 100)?.is_empty())
    {
        return Err("INVALID_INPUT");
    }
    Ok(verdict)
}

pub fn text(value: &Value, limit: usize) -> Result<&str, &'static str> {
    value
        .as_str()
        .filter(|s| s.len() <= limit && !s.trim().is_empty())
        .map(str::trim)
        .ok_or("INVALID_INPUT")
}

pub fn array<'a>(value: &'a Value, key: &str, limit: usize) -> Result<&'a [Value], &'static str> {
    match value.get(key) {
        None => Ok(&[]),
        Some(value) => value
            .as_array()
            .filter(|items| items.len() <= limit)
            .map(Vec::as_slice)
            .ok_or("INVALID_INPUT"),
    }
}

pub fn exact_sha(value: &Value) -> Result<&str, &'static str> {
    let value = text(value, 64)?;
    if value.len() != 64
        || !value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return Err("INVALID_INPUT");
    }
    Ok(value)
}

pub fn distinct<'a>(rows: &'a [Value], key: &str) -> Result<BTreeSet<&'a str>, &'static str> {
    let keys: BTreeSet<&str> = rows
        .iter()
        .map(|row| text(&row[key], 512))
        .collect::<Result<_, _>>()?;
    if keys.len() != rows.len() {
        return Err("INVALID_INPUT");
    }
    Ok(keys)
}

/// Normalize basic coverage before work or manifest writes. Scoped attachment
/// and reviewer provenance is checked by the store.
pub fn coverage(
    items: &[Value],
    input: &[Value],
    checks: &[Value],
) -> Result<(Vec<Value>, Vec<Value>), &'static str> {
    let mut ordered = vec![None; items.len()];
    for row in input {
        let index = row["item"]
            .as_u64()
            .and_then(|i| usize::try_from(i).ok())
            .filter(|i| *i < items.len())
            .ok_or("INVALID_INPUT")?;
        if ordered[index].replace(row).is_some() {
            return Err("INVALID_INPUT");
        }
    }
    let mut evidence = Vec::with_capacity(items.len());
    let mut uncovered = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let row = ordered[index].unwrap_or(&Value::Null);
        let refs = array(row, "evidence_refs", 100)?;
        let limitation = row.get("limitation").map(|v| text(v, 8_000)).transpose()?;
        let observation = row.get("observation").map(|v| text(v, 30)).transpose()?;
        if !matches!(observation, None | Some("owner" | "installed" | "native")) {
            return Err("INVALID_INPUT");
        }
        for entry in refs {
            match entry["kind"].as_str() {
                Some("check") => {
                    let name = text(&entry["name"], 200)?;
                    if !checks.iter().any(|check| {
                        (check["name"] == name || check["label"] == name)
                            && matches!(
                                check["result"].as_str(),
                                Some("passed" | "failed" | "not_run")
                            )
                    }) {
                        return Err("INVALID_INPUT");
                    }
                }
                Some("carried") => {
                    text(&entry["producer"], 1_000)?;
                    text(&entry["target"], 1_000)?;
                    exact_sha(&entry["sha256"])?;
                }
                Some("attachment" | "check_runner_report") => {
                    text(&entry["attachment_id"], 512)?;
                    exact_sha(&entry["sha256"])?;
                    if entry["kind"] == "check_runner_report" {
                        text(&entry["build_id"], 512)?;
                    }
                }
                _ => return Err("INVALID_INPUT"),
            }
        }
        let item = text(item, 16_000)?;
        let reason = if row.is_null()
            || (refs.is_empty() && limitation.is_none() && observation != Some("owner"))
        {
            Some("no evidence or limitation")
        } else if matches!(observation, Some("installed" | "native"))
            && !refs.iter().any(|r| r["kind"] == "check_runner_report")
        {
            Some("a check-runner report is required")
        } else {
            None
        };
        if let Some(reason) = reason {
            let excerpt: String = item.chars().take(80).collect();
            uncovered.push(json!({"item":index+1,"text":excerpt,"reason":reason}));
        } else {
            evidence.push(json!({"item":index,"text":item,"evidence_refs":refs,
                "limitation":limitation,"observation":observation,"coverage":"covered"}));
        }
    }
    Ok((evidence, uncovered))
}
