//! CL-761: a clear schedule computes the reasons for its whole candidate set in
//! one plan. Each item must keep the reason `clear_object_reason_v2` gives it.
use super::*;

const MIX: &str = "reason-mix";

/// Each fixture object and its reason while the reference index is proved.
const PROVED: [(&str, Option<&str>); 22] = [
    ("attachment_hold", Some("active_hold")),
    ("backed", None),
    ("due", Some("backup_required")),
    ("flag", Some("active_hold")),
    ("future", Some("not_due")),
    ("hold_expired", Some("backup_required")),
    ("hold_row", Some("active_hold")),
    ("hold_source_ref", Some("backup_required")),
    ("human", Some("ticket_work_pending")),
    ("reader", Some("active_reader")),
    ("reader_admission", Some("active_reader")),
    ("reference", Some("active_reference")),
    ("reopened", Some("ticket_open")),
    ("retained", Some("retained_reference")),
    ("retained_by_key", Some("retained_reference")),
    ("sealed", None),
    ("sealed_removed", Some("backup_required")),
    ("series_head", Some("backup_required")),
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
    assert_reasons(&g, PROVED).await;
    sqlx::query(
        "INSERT INTO checklist.epic_unproven_sources(source_kind,source_id,source_project_id,reason)
         VALUES ('record','source:rm-unproven',$1,'invalid_payload')",
    )
    .bind(MIX)
    .execute(&g.f.pool)
    .await
    .unwrap();
    assert_reasons(&g, PROVED.map(|(name, reason)| (name, unproved(reason)))).await;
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

async fn assert_reasons(g: &Gear, expected: [(&str, Option<&str>); 22]) {
    let page = g
        .routes
        .create(&g.f.owner.access_token, MIX, &Filter::default(), Some(200))
        .await
        .unwrap();
    assert_eq!(page.summary.item_count, 22);
    let rows = scheduled_and_function_reasons(g, page.summary.id).await;
    for (name, scheduled, function) in &rows {
        assert_eq!(scheduled, function, "{name}: schedule and function differ");
    }
    let actual: Vec<_> = rows
        .iter()
        .map(|(name, reason, _)| (name.as_str(), reason.as_deref()))
        .collect();
    assert_eq!(actual, expected);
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
