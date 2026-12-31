use super::*;

async fn legacy(f: &Fixture, id: &str, number: i32, status: &str, age: i32) {
    ticket(f, id, number, status, false, age).await;
    sqlx::query(
        "UPDATE checklist.tickets SET created_at=updated_at-interval '1 day',
             closed_at=NULL,close_activity_at=NULL,
             details=jsonb_build_object('completed_at',
                 to_char(updated_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'))
         WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(id)
    .execute(&f.pool)
    .await
    .unwrap();
}

#[checklist_test_pg::pg_test]
async fn only_overdue_legacy_done_tickets_enter_purge() {
    let (_serial, f, _) = regression_fixture().await;
    for (id, n, status, age) in [
        ("expired", 1, "done", 16),
        ("recent", 2, "done", 14),
        ("canceled", 3, "canceled", 20),
        ("open", 4, "open", 20),
        ("follow-up", 5, "done", 20),
        ("later-edit", 6, "done", 20),
        ("before-creation", 7, "done", 20),
        ("missing-update", 8, "done", 20),
        ("partial", 9, "done", 20),
        ("new-event", 10, "done", 20),
    ] {
        legacy(&f, id, n, status, age).await;
    }
    note(&f, "new-note", "follow-up").await;
    // This fixture event is ten days old, inside the project’s fifteen-day window.
    crate::purge_fixture::event(&f.pool, PROJECT, Some("new-event"), json!({})).await;
    sqlx::raw_sql(
        "UPDATE checklist.tickets SET updated_at=clock_timestamp() WHERE id='later-edit';
         UPDATE checklist.tickets SET created_at=updated_at+interval '1 day' WHERE id='before-creation';
         UPDATE checklist.tickets SET updated_at=NULL WHERE id='missing-update';
         UPDATE checklist.tickets SET close_activity_at=updated_at WHERE id='partial';
         UPDATE checklist.projects SET closed_days=15,closed_purge_enabled=false,done_evidence_enabled=true",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    assert!(
        store::due_tickets(&f.store, PROJECT, None)
            .await
            .unwrap()
            .is_empty()
    );
    sqlx::query("UPDATE checklist.projects SET closed_purge_enabled=true")
        .execute(&f.pool)
        .await
        .unwrap();
    let due = store::due_tickets(&f.store, PROJECT, None).await.unwrap();
    assert_eq!(
        due,
        [store::DueTicket {
            id: "expired".into(),
            done_evidence: false
        }]
    );
    f.store.retention_scan_turn().await.unwrap();
    assert!(scalar(&f, "SELECT purged AND key='RT-1' AND epic_id IS NULL AND NOT details ? 'completed_at' FROM checklist.tickets WHERE id='expired'").await);
}

#[checklist_test_pg::pg_test]
async fn legacy_completion_requires_a_trustworthy_utc_clock() {
    let (_serial, f, _) = regression_fixture().await;
    legacy(&f, "undated", 1, "done", 40).await;
    for value in [
        None,
        Some("2026-02-30T00:00:00Z"),
        Some("2026-02-28T24:00:00Z"),
        Some("2026-03-01"),
        Some("yesterday"),
        Some("-infinity"),
        Some("2099-01-01T00:00:00Z"),
        Some(""),
    ] {
        sqlx::query("UPDATE checklist.tickets SET details=jsonb_build_object('completed_at',$1::text) WHERE id='undated'")
            .bind(value).execute(&f.pool).await.unwrap();
        let rows = store::due_tickets(&f.store, PROJECT, None).await.unwrap();
        assert!(rows.is_empty(), "{value:?}: {rows:?}");
    }
}

#[checklist_test_pg::pg_test]
async fn legacy_purge_rechecks_activity_reopening_and_execution_under_lock() {
    let (_serial, f, _) = regression_fixture().await;
    for (n, id) in [(1, "edited"), (2, "reopened"), (3, "running")] {
        legacy(&f, id, n, "done", 45).await;
    }
    assert_eq!(
        store::due_tickets(&f.store, PROJECT, None)
            .await
            .unwrap()
            .len(),
        3
    );
    note(&f, "latest", "edited").await;
    sqlx::query("UPDATE checklist.tickets SET status_id='open' WHERE id='reopened'")
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,state,details)
         VALUES ('pending',$1,'running','source_execution',1,'running','{}')",
    ).bind(PROJECT).execute(&f.pool).await.unwrap();
    for id in ["edited", "reopened", "running"] {
        let result = store::closed_turn(&f.store, PROJECT, id).await.unwrap();
        assert_ne!(result["task"]["purged"], true, "{result}");
    }
    assert!(
        scalar(
            &f,
            "SELECT NOT EXISTS(SELECT FROM checklist.tickets WHERE purged)"
        )
        .await
    );
}
