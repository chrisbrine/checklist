use super::*;
use std::collections::BTreeMap;

#[derive(sqlx::FromRow)]
struct FactRow {
    attempt: Option<Value>,
    manifest: Option<Value>,
    requests: Value,
    current_target: bool,
    accepted_verdicts: Value,
    blocks: bool,
    waived: bool,
}

type SlotRef<'a> = (usize, &'a str, &'a str, &'a Value);

pub(super) async fn many(
    db: &mut PgConnection,
    project: &str,
    batches: &[Value],
) -> Result<Vec<Vec<Value>>> {
    let (slots, query_rows) = collect_slots(batches)?;
    if slots.is_empty() {
        return Ok(vec![Vec::new(); batches.len()]);
    }
    let unique: Vec<&str> = slots
        .iter()
        .map(|s| s.1)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let tasks = tickets::raw_many(db, project, &unique).await?;
    let facts: Vec<FactRow> = sqlx::query_as(include_str!("outcomes.sql"))
        .bind(project)
        .bind(Value::Array(query_rows))
        .fetch_all(&mut *db)
        .await?;
    let mut grouped = vec![Vec::new(); batches.len()];
    for ((batch_idx, task_id, phase, member), fact) in slots.into_iter().zip(facts) {
        let task = tasks.get(task_id).ok_or(Error::NotFound)?;
        grouped[batch_idx].push(project_slot(task_id, phase, member, task, fact)?);
    }
    Ok(grouped)
}

fn collect_slots(batches: &[Value]) -> Result<(Vec<SlotRef<'_>>, Vec<Value>)> {
    let (mut slots, mut rows) = (Vec::new(), Vec::new());
    for (idx, batch) in batches.iter().enumerate() {
        let (bid, dig, phase) = (
            id(&batch["id"])?,
            string(&batch["digest"], 64, false)?,
            string(&batch["phase"], 20, false)?,
        );
        for member in batch["members"].as_array().ok_or(Error::Conflict)? {
            let task_id = id(&member["task_id"])?;
            slots.push((idx, task_id, phase, member));
            rows.push(
                json!({"ord":rows.len(),"batch_id":bid,"digest":dig,"phase":phase,"task_id":task_id,
                "target_manifest_id":member["target_manifest_id"].as_str()}),
            );
        }
    }
    Ok((slots, rows))
}

fn project_slot(
    task_id: &str,
    phase: &str,
    member: &Value,
    task: &Value,
    fact: FactRow,
) -> Result<Value> {
    let mut output = json!({"task_id":task_id,"task_revision":task["revision"],"key":task["key"],
        "title":task["title"],"state":"unclaimed","accepted":false,"completed":task["status_category"]=="done"});
    let Some(ref attempt) = fact.attempt else {
        return Ok(output);
    };
    output["attempt_id"] = attempt["id"].clone();
    if attempt["state"] == "active" {
        output["state"] = json!("active");
        return Ok(output);
    }
    if phase == "review" {
        id(&member["target_manifest_id"])?;
    }
    let Some(ref manifest) = fact.manifest else {
        output["state"] = json!("remaining");
        return Ok(output);
    };
    output["target_manifest_id"] = manifest["id"].clone();
    let Some(gates) = check_gates(manifest, &fact.requests, &mut output)? else {
        return Ok(output);
    };
    finish_review(task, manifest, &fact, gates, &mut output)?;
    Ok(output)
}

fn check_gates(manifest: &Value, requests: &Value, output: &mut Value) -> Result<Option<usize>> {
    let Some(raw_gates) = manifest["required_gates"].as_array() else {
        output["state"] = json!("stale");
        return Ok(None);
    };
    let gates: Vec<&str> = raw_gates
        .iter()
        .map(|gate| string(gate, 200, false))
        .collect::<Result<_>>()?;
    let mut latest = BTreeMap::new();
    for request in requests.as_array().ok_or(Error::Conflict)? {
        latest.insert(string(&request["gate"], 200, false)?.to_owned(), request);
    }
    let has =
        |pred: fn(&Value) -> bool| gates.iter().filter_map(|g| latest.get(*g)).any(|r| pred(r));
    if has(|r| matches!(r["state"].as_str(), Some("reject" | "rejected"))) {
        output["state"] = json!("failed");
        return Ok(None);
    }
    if has(|r| r["state"] == "evidence_requested") {
        output["state"] = json!("evidence_requested");
        return Ok(None);
    }
    Ok(Some(gates.len()))
}

fn finish_review(
    task: &Value,
    manifest: &Value,
    fact: &FactRow,
    gates: usize,
    output: &mut Value,
) -> Result<()> {
    let rev = task
        .get("acceptance_revision")
        .cloned()
        .unwrap_or_else(|| json!(1));
    if task["current_manifest_id"] != manifest["id"] || manifest["acceptance_revision"] != rev {
        output["state"] = json!("stale");
        return Ok(());
    }
    integer(&rev)?;
    let verdicts = fact.accepted_verdicts.as_array().ok_or(Error::Conflict)?;
    if let Some(stopped) = stopped_state(fact, verdicts.len(), gates) {
        output["state"] = json!(stopped);
        return Ok(());
    }
    output["accepted"] = json!(true);
    output["accepted_verdict_ids"] = fact.accepted_verdicts.clone();
    output["acceptance_label"] = json!(acceptance_label(fact.waived, gates));
    output["state"] = json!(if output["completed"] == true {
        "completed"
    } else {
        "accepted"
    });
    if let Some(hold) = task.get("release_hold") {
        output["release_hold"] = hold.clone();
    }
    Ok(())
}

fn stopped_state(fact: &FactRow, accepted: usize, gates: usize) -> Option<&'static str> {
    match (fact.current_target, accepted == gates, fact.blocks) {
        (false, _, _) => Some("stale"),
        (_, false, _) => Some("remaining"),
        (_, _, true) => Some("failed"),
        _ => None,
    }
}

fn acceptance_label(waived: bool, gates: usize) -> &'static str {
    match (waived, gates) {
        (true, _) => "Accepted with owner-waived findings",
        (false, 0) => "No review required",
        _ => "All required reviews accepted",
    }
}
