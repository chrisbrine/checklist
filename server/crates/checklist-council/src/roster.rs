//! Validate the Fleet v1 interchange. Model selection and availability belong to the host.
use super::Report;
use serde_json::Value;
use std::collections::BTreeSet;

type Checked<T> = Result<T, &'static str>;

// The v1 wire signatures let an offline server reject a truncated or reordered snapshot.
// They are never used to generate a roster or select a model.
fn signature(profile: &str) -> Checked<&'static [&'static str]> {
    match profile {
        "full" => Ok(&[
            "codex.primary",
            "codex.secondary",
            "claude.primary",
            "gemini.primary",
        ]),
        "mini" => Ok(&["codex.primary", "claude.primary"]),
        "small" => Ok(&["claude.primary", "gemini.primary"]),
        _ => Err("profile full, mini or small"),
    }
}

pub fn profile(value: &Value) -> Checked<&str> {
    let name = value.as_str().unwrap_or_default();
    signature(name).map(|_| name)
}

fn only(value: &Value, keys: &[&str]) -> Checked<()> {
    if value
        .as_object()
        .is_some_and(|o| o.keys().all(|k| keys.contains(&k.as_str())))
    {
        return Ok(());
    }
    Err("only documented v1 council fields")
}

fn label(value: &Value, max: usize) -> bool {
    value.as_str().is_some_and(|s| {
        !s.is_empty()
            && s.len() <= max
            && s.trim() == s
            && !s
                .chars()
                .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    })
}

fn effort(value: &Value) -> Checked<()> {
    match value.as_str() {
        Some("medium" | "high") => Ok(()),
        _ => Err("uniform medium or high effort"),
    }
}

fn target(value: &Value) -> Checked<()> {
    if value.as_str().is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }) {
        return Ok(());
    }
    Err("targetRevision equal to the lowercase SHA-256 of the capture or artifact")
}

fn member(row: &Value, role: &str) -> Checked<()> {
    only(
        row,
        &[
            "role",
            "driverKind",
            "providerInstanceId",
            "model",
            "effortOption",
            "effort",
        ],
    )?;
    let (driver, option) = match role {
        "codex.primary" | "codex.secondary" => ("codex", "reasoningEffort"),
        "claude.primary" => ("claudeAgent", "effort"),
        _ => ("antigravity", "thought_level"),
    };
    if row["role"] != role || row["driverKind"] != driver || row["effortOption"] != option {
        return Err("distinct roles in Fleet profile order with matching driver and effort option");
    }
    if !label(&row["providerInstanceId"], 256) || !label(&row["model"], 256) {
        return Err("available providerInstanceId and model for every role");
    }
    Ok(())
}

fn snapshot(input: &Value, roles: &[&str]) -> Checked<()> {
    only(
        input,
        &[
            "schemaVersion",
            "profile",
            "registryRevision",
            "targetRevision",
            "members",
            "warnings",
        ],
    )?;
    if input["schemaVersion"] != 1 || !label(&input["registryRevision"], 128) {
        return Err("schemaVersion 1 and a nonblank registryRevision");
    }
    target(&input["targetRevision"])?;
    if let Some(warnings) = input.get("warnings")
        && !warnings
            .as_array()
            .is_some_and(|a| a.len() <= 16 && a.iter().all(|v| label(v, 512)))
    {
        return Err("at most 16 warning strings of up to 512 bytes");
    }
    check_members(input, roles)
}

fn check_members(input: &Value, roles: &[&str]) -> Checked<()> {
    let members = input["members"]
        .as_array()
        .filter(|m| m.len() == roles.len())
        .ok_or("one available member for every role")?;
    let mut models = BTreeSet::new();
    effort(&members[0]["effort"])?;
    for (row, role) in members.iter().zip(roles) {
        member(row, role)?;
        if row["effort"] != members[0]["effort"] {
            return Err("same effort for every member");
        }
        if !models.insert(row["model"].as_str()) {
            return Err("distinct model IDs for council members");
        }
    }
    Ok(())
}

/// Return true for a resolved snapshot and false for an unresolved request.
pub(super) fn validate(input: &Value) -> Checked<bool> {
    let roles = signature(input["profile"].as_str().unwrap_or_default())?;
    if input.get("members").is_some() {
        snapshot(input, roles)?;
        return Ok(true);
    }
    only(input, &["profile", "effort", "targetRevision"])?;
    if let Some(v) = input.get("effort") {
        effort(v)?;
    }
    if let Some(v) = input.get("targetRevision") {
        target(v)?;
    }
    Ok(false)
}

/// Reports are pointers to original publications. No caller-supplied identity is accepted.
pub(super) fn results<'a>(round: &'a Value, evidence: &'a Value) -> Checked<Vec<Report<'a>>> {
    let snapshot = &round["snapshot"];
    let input = &evidence["council"];
    only(input, &["round_id", "results"])?;
    let members = snapshot["members"]
        .as_array()
        .ok_or("resolved council members")?;
    let rows = input["results"]
        .as_array()
        .filter(|a| a.len() == members.len())
        .ok_or("one result per member")?;
    let refs = evidence["artifact_refs"]
        .as_array()
        .ok_or("reports in artifact_refs")?;
    let mut seen = BTreeSet::new();
    let mut reports = Vec::new();
    for (member, result) in members.iter().zip(rows) {
        let id = report_id(result, member, refs)?;
        if !seen.insert(id) {
            return Err("distinct report artifact IDs");
        }
        let role = member["role"].as_str().ok_or("member role")?;
        let outcome = result["outcome"].as_str().ok_or("outcome")?;
        let round_id = round["round_id"].as_str().ok_or("round_id")?;
        reports.push(Report {
            row: result,
            artifact_id: id,
            provider: role.split_once('.').ok_or("role provider")?.0,
            description: format!("council {round_id} {role} {outcome}"),
        });
    }
    Ok(reports)
}

fn report_id<'a>(result: &'a Value, member: &Value, refs: &[Value]) -> Checked<&'a str> {
    only(result, &["role", "outcome", "artifact_id", "sha256"])?;
    if member["role"] != result["role"] || !label(&result["outcome"], 200) {
        return Err("roles in pinned order with single-line rubric outcomes");
    }
    let id = &result["artifact_id"];
    if !label(id, 512) {
        return Err("nonblank report artifact ID");
    }
    if !refs
        .iter()
        .any(|r| r["artifact_id"] == *id && r["sha256"] == result["sha256"])
    {
        return Err("each report in artifact_refs with the same digest");
    }
    id.as_str().ok_or("artifact_id")
}

#[cfg(test)]
mod tests;
