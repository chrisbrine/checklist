use super::{requirements, sources, step, summary::summary};
use crate::{ReaderRights, facets::detail_envelope};
use checklist_domain::protocol::{dto::TicketDetail, id_valid};
use checklist_store_core::Error;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;

#[derive(Deserialize)]
struct DetailRow {
    brief: String,
    acceptance: Value,
    evidence: Option<Value>,
    acceptance_revision: String,
    status_reason: Option<Value>,
    earlier_keys: Vec<String>,
    pending_rules: Option<String>,
    project_policy: Value,
    policy_revision: i64,
    ticket_kind: String,
    trashed: bool,
}

pub async fn detail(
    db: &mut PgConnection,
    p: &str,
    t: &str,
    rights: ReaderRights<'_>,
) -> Result<Value, Error> {
    let summary = summary(db, p, t, rights).await?;
    let raw: Value = sqlx::query_scalar(include_str!("detail.sql"))
        .bind(p)
        .bind(t)
        .bind(rights.can_read_agents)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::NotFound)?;
    let row: DetailRow = serde_json::from_value(raw).map_err(|_| Error::Conflict)?;
    let step_value = step::load(db, p, t, rights).await?;
    let closed = summary["archived"] == true
        || matches!(
            summary["status_category"].as_str(),
            Some("done" | "canceled")
        );
    let mut payload = build_detail_payload(summary, &row, step_value);
    if !row.trashed {
        sources::attach_detail_integrations(db, p, t, closed, &mut payload).await?;
    }
    detail_envelope::<TicketDetail>(payload)
}

fn build_detail_payload(
    summary: Value,
    row: &DetailRow,
    step_value: impl serde::Serialize,
) -> Value {
    let mut payload = json!({
        "summary": summary,
        "brief": row.brief,
        "acceptance": row.acceptance,
        "evidence": row.evidence,
        "step": step_value,
        "acceptance_revision": row.acceptance_revision,
    });
    if let Some(reason) = &row.status_reason {
        payload["status_reason"] = reason.clone();
    }
    if !row.trashed {
        let mut seen = BTreeSet::new();
        let keys: Vec<&str> = row
            .earlier_keys
            .iter()
            .map(String::as_str)
            .filter(|k| id_valid(k) && seen.insert(*k))
            .take(100)
            .collect();
        if !keys.is_empty() {
            payload["earlier_keys"] = json!(keys);
        }
        if let Some(pending) = &row.pending_rules {
            payload["pending_rules"] = json!(pending);
        }
        let reqs = requirements::resolve_review_requirements(
            &row.project_policy,
            &row.ticket_kind,
            row.policy_revision,
        );
        payload["requirements"] = json!(reqs);
    }
    payload
}
