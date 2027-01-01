use super::*;
use crate::fixture::SWEEP_ID;

// Four one-key tickets in the current turn leave 7,996 keys for lookahead.
// The fifth ticket includes its own ID in addition to the message IDs.
#[checklist_test_pg::pg_test]
async fn optional_ticket_at_the_key_limit_reuses_the_scan() {
    check_fifth_ticket(7_995, true).await;
}

#[checklist_test_pg::pg_test]
async fn optional_ticket_one_key_over_the_limit_waits_then_makes_progress() {
    check_fifth_ticket(7_996, false).await;
}

async fn seed_five_tickets(pool: &PgPool, notes: i32) {
    for n in 1..=5 {
        seed_ticket_at(
            pool,
            PROJECT,
            &format!("ticket-{n}"),
            &format!("CL-{n}"),
            "st-done",
            AGED_HOURS,
        )
        .await;
    }
    sqlx::query(
        "INSERT INTO checklist.messages(project_id,id,revision,task_id,author,author_kind,origin,
             kind,effective_audience,body,created_at)
         SELECT $1,'message-'||n,1,'ticket-5','fixture','system','historical','note','all',
                'test note',now()-interval '8 days' FROM generate_series(1,$2::int) n",
    )
    .bind(PROJECT)
    .bind(notes)
    .execute(pool)
    .await
    .unwrap();
    seed_sweep_at_project(pool, PROJECT).await;
}

async fn check_fifth_ticket(notes: i32, reused: bool) {
    let f = init_purge_fixture().await;
    let pool = &f.pool;
    seed_five_tickets(pool, notes).await;
    f.store.retention_scan_turn().await.unwrap();
    assert!(ticket_purged(pool, "ticket-4").await);
    assert!(!ticket_purged(pool, "ticket-5").await);
    let (turn, waits) =
        table_waits(pool, "checklist.commands", f.store.retention_scan_turn()).await;
    turn.unwrap();
    assert!(ticket_purged(pool, "ticket-5").await);
    assert_eq!(
        waits.iter().any(|w| w.query.contains(PAGE_SCAN_MARK)),
        !reused
    );
    assert_eq!(waits.iter().any(|w| w.query.contains(CATCHUP_MARK)), reused);
}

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
