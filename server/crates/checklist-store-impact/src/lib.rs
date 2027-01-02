//! Conditional pickup preview on the same authorized read as parallel dispatch.
mod db;
mod graph;
mod report;

use checklist_store_projects::{
    ReadError, checkpoint::invalid, triage_deltas::TriageReadCaller, waits::load_tasks_waits_map,
};
use checklist_store_tickets::{
    coordination::reservations_preview::preview_reservations, prerequisites_many,
};
use graph::Ids;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;

/// Named inputs are restricted to the non-stale Triage snapshot supplied by the caller.
pub struct Snapshot<'a> {
    pub caller: TriageReadCaller<'a>,
    pub project: &'a str,
    pub policy: &'a Value,
    pub members: Vec<&'a str>,
    pub capacity: bool,
}

fn inputs(raw: &Value, members: &[&str]) -> Result<Ids, ReadError> {
    let err = || {
        invalid(
            "impact_task_ids",
            "one to ten distinct current Triage member IDs",
        )
    };
    let array = raw
        .as_array()
        .filter(|v| (1..=10).contains(&v.len()))
        .ok_or_else(err)?;
    let ids: Ids = array
        .iter()
        .filter_map(Value::as_str)
        .filter(|id| members.contains(id))
        .map(str::to_owned)
        .collect();
    if ids.len() != array.len() {
        return Err(err().into());
    }
    Ok(ids)
}

async fn scopes(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    ids: &[String],
) -> Result<BTreeMap<String, String>, ReadError> {
    let mut proposals = BTreeMap::new();
    for item in args["proposed_scopes"].as_array().into_iter().flatten() {
        let Some(id) = item["task_id"].as_str() else {
            continue;
        };
        if !ids.iter().any(|candidate| candidate == id) {
            continue;
        }
        let mut input = item.clone();
        // The forecast never exempts reservations on the strength of a supplied attempt ID.
        input["attempt_id"] = Value::Null;
        let files = item["file_scopes"]
            .as_array()
            .is_some_and(|v| !v.is_empty());
        input["scope_known"] = json!(files && item["scope_known"] != false);
        if proposals.insert(id, input).is_some() {
            return Err(invalid("proposed_scopes", "one proposal per ticket").into());
        }
    }
    if proposals.is_empty() {
        return Ok(BTreeMap::new());
    }
    let payload = json!({"proposals":proposals.into_values().collect::<Vec<_>>()});
    let result = preview_reservations(db, project, &payload).await?;
    Ok(result["task_statuses"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| {
            Some((
                v["task_id"].as_str()?.to_owned(),
                v["status"].as_str()?.to_owned(),
            ))
        })
        .collect())
}

fn incomplete(reason: &str) -> Value {
    json!({"complete": false,"reason":reason,"grants_authority":false,"direct":[]})
}

pub async fn preview(
    db: &mut PgConnection,
    input: Snapshot<'_>,
    args: &Value,
) -> Result<Value, ReadError> {
    let selected = inputs(&args["impact_task_ids"], &input.members)?;
    let Some(rows) = db::load(db, input.project, &selected).await? else {
        return Ok(incomplete("dependent_limit"));
    };
    let usable: Ids = rows
        .iter()
        .filter(|t| selected.contains(&t.id))
        .filter(|t| !matches!(t.status.as_str(), "done" | "canceled" | "parked"))
        .map(|t| t.id.clone())
        .collect();
    if usable != selected {
        return Ok(incomplete("selected_ticket_unavailable"));
    }
    let ids: Vec<_> = rows.iter().map(|t| t.id.clone()).collect();
    let refs: Vec<_> = ids.iter().map(String::as_str).collect();
    let requirements = prerequisites_many(db, input.project, &refs).await?;
    if requirements.values().map(Vec::len).sum::<usize>() > 2000 {
        return Ok(incomplete("edge_limit"));
    }
    let (outgoing, _) = load_tasks_waits_map(db, input.project, &ids).await?;
    let state = report::Scenario {
        possible: graph::possible(&selected, &requirements),
        selected,
        requirements,
        policy: input.policy,
        capacity: input.capacity,
        provider: db::worker(db, input.project, input.caller).await?,
        reservations: scopes(db, input.project, args, &ids).await?,
        waiting: outgoing.into_keys().collect(),
    };
    Ok(state.render(&rows))
}

#[cfg(test)]
mod tests;
