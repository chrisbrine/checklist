use super::items::{DECISION, current_rework, suggestions};
use crate::{
    Fault, Method, Record, array,
    lists::{self, PageAccess},
    pick,
    records::child,
    rounds::{draft_target, manifest, parts, preview, safe_send, task, token},
};
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(crate) async fn worker_round(
    db: &mut PgConnection,
    round: &Record,
    args: &Value,
    access: &mut PageAccess<'_>,
) -> Result<Value, Fault> {
    let auth = access.auth;
    let manifest = manifest(db, round).await?;
    let mut result = round_summary(round);
    result["task"] = task(db, round).await?;
    result["observed_context_token"] = json!(token(db, round, auth).await?);
    result["context_attention"] = json!(!array(&round.body["attention_ids"]).is_empty());
    result["manifest"] = manifest
        .as_ref()
        .map(|r| pick(&r.body, &["id", "digest"]))
        .unwrap_or_else(|| json!({}));
    let (definition, context) = parts(db, round).await?;
    let active = matches!(round.body["state"].as_str(), Some("draft" | "open"));
    let lists::ItemPage { mut summary, rows } = lists::page(
        db,
        lists::PageRequest {
            round,
            manifest: manifest.as_ref(),
            definition: &definition,
            args,
            method: Method::RoundGet,
        },
        access,
    )
    .await?;
    let mut items = Vec::new();
    for row in rows {
        items.push(worker_item(db, round, row, active, (&definition, &context)).await?);
    }
    result["items"] = json!(items);
    summary["rows"] = json!(items);
    for (key, value) in pick(
        &summary,
        &[
            "rows",
            "total",
            "counts",
            "snapshot",
            "has_more",
            "next_cursor",
            "requires_current_observation",
        ],
    )
    .as_object()
    .expect("projected page")
    {
        result[key] = value.clone();
    }
    Ok(result)
}

fn round_summary(round: &Record) -> Value {
    let mut result = pick(
        &round.body,
        &[
            "id",
            "project_id",
            "type_id",
            "title",
            "state",
            "revision",
            "origin",
            "created_at",
            "task_id",
        ],
    );
    if round.body["origin"] == "agent" {
        result["author"] = round.body["author"].clone();
        result["author_session_id"] = round.body["author_session_id"].clone();
    }
    if let Some(closure) = round.body.get("closure") {
        result["closure"] = pick(
            closure,
            &[
                "counts",
                "total",
                "closed_at",
                "follow_ups",
                "outcomes",
                "needs_look_item_ids",
            ],
        );
    }
    if let Some(sent) = round.body.get("last_result_sent") {
        result["last_result_sent"] = safe_send(sent);
    }
    result
}

async fn worker_item(
    db: &mut PgConnection,
    round: &Record,
    row: lists::ItemRow,
    active: bool,
    parts: (&Record, &Record),
) -> Result<Value, Fault> {
    let lists::ItemRow {
        reference: row,
        item,
        target,
        task,
    } = row;
    let (definition, context) = parts;
    let mut value = pick(
        &target.body,
        &[
            "title",
            "metadata",
            "review_basis_signature",
            "candidate_ids",
            "publication_ready",
        ],
    );
    value["id"] = json!(item.id());
    value["item_id"] = json!(item.id());
    value["revision"] = row["revision"].clone();
    value["expected_revision"] = row["revision"].clone();
    value["target_id"] = json!(target.id());
    value["task"] = task;
    value["disposition"] = row["disposition"].clone();
    if let Some(id) = item.body.get("task_id") {
        value["task_id"] = id.clone();
    }
    if active {
        let draft;
        let selected_draft = if item.body["draft_target_id"] == target.id() {
            &target
        } else {
            draft = draft_target(db, &item).await?;
            &draft
        };
        let projected = preview(db, &item, selected_draft, definition, context).await?;
        value["publication_preview"] =
            pick(&projected, &["review_basis_signature", "publication_ready"]);
        value["publication_preview"]["target_id"] = json!(selected_draft.id());
    }
    if let Some(id) = row["decision_id"].as_str().filter(|v| !v.is_empty()) {
        let decision = child(db, item.project(), DECISION, id, "item_id", item.id()).await?;
        if active && let Some(link) = current_rework(db, &item, &target, &decision).await? {
            value["rework_link"] = link;
        }
        include_decision(&mut value, &decision);
    }
    value["agent_suggestions"] = json!(suggestions(db, round, &item, &target).await?.1);
    Ok(value)
}

fn include_decision(value: &mut Value, decision: &Record) {
    let mut safe = pick(
        &decision.body,
        &[
            "id",
            "project_id",
            "round_id",
            "item_id",
            "target_id",
            "disposition",
            "winner_id",
            "none_fit",
            "note",
            "created_at",
            "supersedes_decision_id",
            "withdraws_decision_id",
        ],
    );
    safe["decision_id"] = json!(decision.id());
    safe["decided_at"] = decision.body["created_at"].clone();
    for (key, val) in pick(
        &safe,
        &["decision_id", "decided_at", "winner_id", "none_fit", "note"],
    )
    .as_object()
    .expect("closed decision")
    {
        value[key] = val.clone();
    }
    value["decision"] = safe;
}
