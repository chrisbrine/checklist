use super::{Fault, PgConnection, Record, Value, get_record, json};
use crate::manifest::manifest_member_page;
use std::collections::BTreeMap;

const MAX_BLOCKERS: usize = 20;

pub(super) async fn extend(
    db: &mut PgConnection,
    round: &Record,
    manifest: &Record,
    header: &mut Value,
) -> Result<(), Fault> {
    let mut counts = BTreeMap::from([("pending", 0), ("stale", 0), ("missing_follow_up", 0)]);
    let mut blockers = Vec::new();
    let mut page = 0;
    while let Some(members) = manifest_member_page(db, manifest, page).await? {
        let rows: Vec<Value> = sqlx::query_scalar(include_str!("closure.sql"))
            .bind(round.project())
            .bind(round.id())
            .bind(json!(members))
            .fetch_all(&mut *db)
            .await?;
        for row in rows {
            count_blocker(db, round.project(), &row, &mut counts, &mut blockers).await?;
        }
        page += 1;
    }
    header["closure_readiness"] = json!(counts);
    header["closure_readiness_blockers"] = json!(blockers);
    Ok(())
}

async fn count_blocker(
    db: &mut PgConnection,
    project: &str,
    row: &Value,
    counts: &mut BTreeMap<&'static str, u64>,
    blockers: &mut Vec<Value>,
) -> Result<(), Fault> {
    let Some(kind) = blocker(db, project, row).await? else {
        return Ok(());
    };
    *counts.entry(kind).or_default() += 1;
    if blockers.len() < MAX_BLOCKERS {
        blockers.push(
            json!({"kind":kind,"item_id":row["item_id"],"decision_id":row["decision_id"],
            "target_id":row["target_id"],"review_basis_signature":row["review_basis_signature"]}),
        );
    }
    Ok(())
}

async fn blocker(
    db: &mut PgConnection,
    project: &str,
    row: &Value,
) -> Result<Option<&'static str>, Fault> {
    Ok(match row["state"].as_str() {
        Some("pending") => Some("pending"),
        Some("stale") => Some("stale"),
        Some("check_follow_up") if row["has_payload"] == true => {
            let id = super::id(&row["decision_id"])?;
            let decision = get_record(db, project, "media_owner_decision", id).await?;
            missing_reason(&decision.body["no_follow_up_reason"])
        }
        Some("check_follow_up") => missing_reason(&row["reason"]),
        _ => return Err(Fault::rule("CANONICAL_RECORD_INVALID")),
    })
}

fn missing_reason(reason: &Value) -> Option<&'static str> {
    reason
        .as_str()
        .is_none_or(|value| value.trim().is_empty())
        .then_some("missing_follow_up")
}
