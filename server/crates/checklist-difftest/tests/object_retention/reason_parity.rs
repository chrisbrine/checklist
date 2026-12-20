//! CL-761 and CL-772: a clear schedule and the automatic clear candidate compute
//! the reasons for their whole candidate set in one plan. Each item must keep the
//! reason `clear_object_reason_v2` gives it.
use super::*;

#[path = "auto_candidate.rs"]
mod auto_candidate;
pub(crate) use auto_candidate::held_candidates;

const MIX: &str = "reason-mix";
const OBJECTS: usize = 25;

type Reasons = [(&'static str, Option<&'static str>); OBJECTS];

/// Each fixture object and its reason while the reference index is proved.
const PROVED: Reasons = [
    ("attachment_hold", Some("active_hold")),
    ("attempt", Some("ticket_work_pending")),
    ("backed", None),
    ("due", Some("backup_required")),
    ("flag", Some("active_hold")),
    ("future", Some("not_due")),
    ("hold_expired", None),
    ("hold_row", Some("active_hold")),
    ("hold_source_ref", None),
    ("human", Some("ticket_work_pending")),
    ("purged", None),
    ("reader", Some("active_reader")),
    ("reader_admission", Some("active_reader")),
    ("reference", Some("active_reference")),
    ("reopened", Some("ticket_open")),
    ("retained", Some("retained_reference")),
    ("retained_by_key", Some("retained_reference")),
    ("review", Some("ticket_work_pending")),
    ("sealed", None),
    ("sealed_removed", Some("backup_required")),
    ("series_head", None),
    ("trash_pending", Some("removal_in_flight")),
    ("trashed", Some("protected_trash")),
    ("verify", Some("ticket_work_pending")),
    ("wf", Some("ticket_work_pending")),
];

type Row = (String, Option<String>, Option<String>);

pub(crate) async fn reason_parity() {
    let g = Gear::new().await;
    let mut tx = g.f.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('checklist.fixture_owner',$1,true)")
        .bind(OWNER_ID)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("reason_parity.sql"))
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    // Every phase runs before the verdict, so one broken branch shows all it changes.
    let mut problems = both(&g, "proved", PROVED).await;
    let unproved_reasons = PROVED.map(|(name, reason)| (name, unproved(reason)));
    sqlx::query(
        "INSERT INTO checklist.epic_unproven_sources(source_kind,source_id,source_project_id,reason)
         VALUES ('record','source:rm-unproven',$1,'invalid_payload')",
    )
    .bind(MIX)
    .execute(&g.f.pool)
    .await
    .unwrap();
    problems.extend(both(&g, "unproven source", unproved_reasons).await);
    // CL-774: the fence alone, with no unproven source left.
    sqlx::raw_sql(
        "DELETE FROM checklist.epic_unproven_sources;
         UPDATE checklist.epic_reference_fence SET index_ready=false WHERE singleton",
    )
    .execute(&g.f.pool)
    .await
    .unwrap();
    let state: (i64, bool) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM checklist.epic_unproven_sources),
                (SELECT index_ready FROM checklist.epic_reference_fence WHERE singleton)",
    )
    .fetch_one(&g.f.pool)
    .await
    .unwrap();
    assert_eq!(state, (0, false));
    problems.extend(both(&g, "unready fence", unproved_reasons).await);
    assert!(problems.is_empty(), "{problems:#?}");
}

async fn both(g: &Gear, phase: &str, expected: Reasons) -> Vec<String> {
    let mut problems = reasons(g, phase, expected).await;
    problems.extend(auto_candidate::candidates(g, phase, expected).await);
    problems
}

/// Branches after `reference_unproved` in `clear_object_reason` give way to it.
fn unproved(reason: Option<&str>) -> Option<&str> {
    match reason {
        None | Some("retained_reference" | "not_due" | "backup_required") => {
            Some("reference_unproved")
        }
        other => other,
    }
}

/// Each item whose frozen reason differs from the function or from its label.
async fn reasons(g: &Gear, phase: &str, expected: Reasons) -> Vec<String> {
    let page = g
        .routes
        .create(&g.f.owner.access_token, MIX, &Filter::default(), Some(200))
        .await
        .unwrap();
    assert_eq!(page.summary.item_count as usize, OBJECTS);
    let rows = scheduled_and_function_reasons(g, page.summary.id).await;
    assert_eq!(rows.len(), OBJECTS);
    rows.iter()
        .zip(expected)
        .filter(|((name, scheduled, function), (label_name, label))| {
            scheduled != function || name != label_name || scheduled.as_deref() != *label
        })
        .map(|((name, scheduled, function), (_, label))| {
            format!(
                "{phase}: schedule {name}={scheduled:?}, function {function:?}, label {label:?}"
            )
        })
        .collect()
}

/// The schedule's frozen reason next to `clear_object_reason_v2` at the
/// schedule's own instant, after the schedule's trash and open-ticket checks.
async fn scheduled_and_function_reasons(g: &Gear, schedule: Uuid) -> Vec<Row> {
    sqlx::query_as(
        "SELECT i.item->>'display_name',i.item->>'reason',CASE
                WHEN o.state='trash_pending' THEN 'removal_in_flight'
                WHEN o.state='trashed' THEN 'protected_trash'
                WHEN NOT coalesce(t.closed_at IS NOT NULL
                     AND (t.purged OR st.category IN ('done','completed','canceled','cancelled')),false)
                  THEN 'ticket_open'
                ELSE checklist.clear_object_reason_v2(o,s.created_at) END
         FROM checklist.clear_schedules s CROSS JOIN LATERAL jsonb_array_elements(s.manifest) i(item)
         JOIN checklist.objects o ON o.id=(i.item->>'id')::uuid
         JOIN checklist.tickets t ON (t.project_id,t.id)=(o.project_id,o.ticket_id)
         LEFT JOIN checklist.statuses st ON (st.project_id,st.id)=(t.project_id,t.status_id)
         WHERE s.id=$1 ORDER BY i.item->>'display_name' COLLATE \"C\"",
    )
    .bind(schedule)
    .fetch_all(&g.f.pool)
    .await
    .unwrap()
}
