use super::*;
use crate::fixture::SWEEP_ID;

#[checklist_test_pg::pg_test]
async fn lookahead_reuses_scan_after_more_than_a_page_of_earlier_due_tickets() {
    let f = init_purge_fixture().await;
    let pool = &f.pool;
    seed_bulk_commands(pool, 1_200).await;
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,
             readiness,created_at,updated_at,closed_at,close_activity_at)
         SELECT $1,'backlog-'||lpad(n::text,3,'0'),'CL-'||n,1,'epic-cl888','st-done',
             'Fixture','ready',at,at,at,at
         FROM generate_series(1,265) n CROSS JOIN (SELECT now()-interval '10 days' AS at) s",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    seed_sweep_at_project(pool, PROJECT).await;
    sqlx::query(
        "UPDATE checklist.internal_receipts SET details=details||jsonb_build_object(
        'ticket','backlog-260') WHERE id=$1",
    )
    .bind(SWEEP_ID)
    .execute(pool)
    .await
    .unwrap();
    f.store.retention_scan_turn().await.unwrap();
    assert!(ticket_purged(pool, "backlog-264").await);
    assert!(!ticket_purged(pool, "backlog-265").await);
    let (turn, waits) =
        table_waits(pool, "checklist.commands", f.store.retention_scan_turn()).await;
    turn.unwrap();
    assert!(ticket_purged(pool, "backlog-265").await);
    assert!(!ticket_purged(pool, "backlog-260").await);
    assert!(waits.iter().any(|w| w.query.contains(CATCHUP_MARK)));
    assert!(!waits.iter().any(|w| w.query.contains(PAGE_SCAN_MARK)));
}
