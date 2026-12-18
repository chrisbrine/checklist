//! Council state transitions on one implementation attempt. Never refresh a pinned roster.
mod roster;
pub use roster::profile;
use serde_json::{Value, json};

pub fn requirement(ticket: &Value) -> Option<&str> {
    ticket["acceptance"]
        .as_array()?
        .iter()
        .find_map(|item| item["required_council"].as_str())
}

pub fn pin(
    ticket: &Value,
    prior: &Value,
    input: &Value,
    supersedes: Option<&Value>,
    id: String,
) -> Result<Value, &'static str> {
    let resolved = roster::validate(input)?;
    if requirement(ticket).is_some_and(|p| input["profile"] != p) {
        return Err("the ticket's required_council profile");
    }
    let revision = ticket["acceptance_revision"].as_i64().unwrap_or(1);
    let mut round = json!({"acceptance_revision":revision});
    if let Some(id) = supersedes {
        if !id.is_string() || prior.get("round_id").or_else(|| prior.get("request_id")) != Some(id)
        {
            return Err("the current council round ID to supersede");
        }
        round["supersedes"] = id.clone();
    } else if !prior.is_null() {
        if prior["acceptance_revision"] != revision || !matches_request(prior, input, resolved) {
            return Err("frozen council round, use supersedes_council to start another");
        }
        if !resolved || prior.get("snapshot").is_some() {
            return Ok(prior.clone());
        }
        round = prior.clone();
    }
    // Never let someone publish a report while the target or the roster is still open.
    if resolved {
        round["round_id"] = json!(id);
        round["snapshot"] = input.clone();
    } else {
        round["request_id"] = json!(id);
        round["request"] = input.clone();
    }
    Ok(round)
}

fn matches_request(round: &Value, input: &Value, resolved: bool) -> bool {
    if !round["snapshot"].is_null() {
        return round["snapshot"] == *input;
    }
    let request = &round["request"];
    if !resolved {
        return request == input;
    }
    request["profile"] == input["profile"]
        && request
            .get("effort")
            .is_none_or(|v| input["members"][0]["effort"] == *v)
        && request
            .get("targetRevision")
            .is_none_or(|v| input["targetRevision"] == *v)
}

pub struct Report<'a> {
    pub row: &'a Value,
    pub artifact_id: &'a str,
    pub provider: &'a str,
    pub description: String,
}

pub fn results<'a>(
    ticket: &Value,
    round: &'a Value,
    evidence: &'a Value,
) -> Result<Vec<Report<'a>>, &'static str> {
    let snapshot = &round["snapshot"];
    if snapshot.is_null() || requirement(ticket).is_some_and(|p| snapshot["profile"] != p) {
        return Err("resolve the required profile with work_checkpoint before submitting");
    }
    let rev = ticket["acceptance_revision"].as_i64().unwrap_or(1);
    if evidence["council"]["round_id"] != round["round_id"] || round["acceptance_revision"] != rev {
        return Err("current round_id and unchanged acceptance");
    }
    let reports = roster::results(round, evidence)?;
    let target = &snapshot["targetRevision"];
    if evidence.get("source_capture").is_some() {
        if *target != evidence["source_capture"]["sha256"] {
            return Err("same source capture SHA-256");
        }
    } else if !evidence["artifact_refs"].as_array().is_some_and(|a| {
        a.iter().any(|r| {
            r["sha256"] == *target
                && !reports
                    .iter()
                    .any(|report| r["artifact_id"] == report.artifact_id)
        })
    }) {
        return Err("reviewed artifact SHA-256 in artifact_refs");
    }
    Ok(reports)
}

#[cfg(test)]
mod tests;
