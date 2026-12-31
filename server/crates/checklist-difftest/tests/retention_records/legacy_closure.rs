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

async fn quarantined(f: &Fixture, id: &str, number: i32) {
    legacy(f, id, number, "done", 45).await;
    note(f, &format!("note-{id}"), id).await;
    sqlx::query(
        "UPDATE checklist.messages SET created_at=now()-interval '42 days' WHERE task_id=$1",
    )
    .bind(id)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.deliveries(project_id,id,revision,message_id,recipient_session_id,
             recipient_generation,state,push_state,created_at,external_outcome,details)
         SELECT project_id,'delivery-'||task_id,1,id,'old-session',3,'quarantined','transport_written',
             created_at,'unknown',jsonb_build_object('id','delivery-'||task_id,'project_id',project_id,
                 'message_id',id,'recipient_session_id','old-session','push_state','transport_written',
                 'recipient_authorization_generation',gen_random_uuid()::text,'state','queued')
         FROM checklist.messages WHERE task_id=$1",
    ).bind(id).execute(&f.pool).await.unwrap();
}

#[checklist_test_pg::pg_test]
async fn expiry_preserves_imported_quarantine_and_references_without_confirming_a_send() {
    let (_serial, f, _) = regression_fixture().await;
    quarantined(&f, "legacy", 1).await;
    let before: Value = sqlx::query_scalar(
        "SELECT to_jsonb(d) FROM checklist.deliveries d WHERE id='delivery-legacy'",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    f.store.retention_scan_turn().await.unwrap();
    assert!(
        scalar(
            &f,
            "SELECT purged AND status_id IS NULL AND title='Purged ticket'
        FROM checklist.tickets WHERE id='legacy'"
        )
        .await
    );
    let after: Value = sqlx::query_scalar(
        "SELECT to_jsonb(d) FROM checklist.deliveries d
         JOIN checklist.messages m ON (m.project_id,m.id)=(d.project_id,d.message_id)
         WHERE d.id='delivery-legacy' AND d.state='quarantined' AND d.external_outcome='unknown'
           AND d.acknowledged_at IS NULL AND m.task_id='legacy'
           AND NOT EXISTS(SELECT FROM checklist.delivery_effect_attempts WHERE delivery_id=d.id)
           AND NOT EXISTS(SELECT FROM checklist.worker_jobs WHERE dedupe_key=d.id OR target_id=d.id)",
    ).fetch_one(&f.pool).await.unwrap();
    assert_eq!(before, after);
}

#[checklist_test_pg::pg_test]
async fn a_second_delivery_leased_after_prescan_protects_the_entire_ticket() {
    let (_serial, f, _) = regression_fixture().await;
    quarantined(&f, "mixed", 1).await;
    note(&f, "pending-note", "mixed").await;
    sqlx::raw_sql(
        "UPDATE checklist.messages SET created_at=now()-interval '40 days' WHERE id='pending-note';
         INSERT INTO checklist.deliveries(project_id,id,revision,message_id,recipient_session_id,
             recipient_generation,state,created_at,external_outcome)
         SELECT project_id,'pending-send',1,id,'new-session',1,'queued',created_at,'never_dispatched'
         FROM checklist.messages WHERE id='pending-note'",
    ).execute(&f.pool).await.unwrap();

    // The desktop lease commits under the project work lock before admission
    // writes any effect. Wait until the sweep has already read its snapshot.
    let lease = async {
        let mut tx = f.pool.begin().await.unwrap();
        checklist_store_core::lock_project_work(&mut tx, PROJECT)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO checklist.worker_jobs(id,kind,dedupe_key,project_id,target_id,state,
                 available_at,lease_until,lease_epoch,lease_owner)
             VALUES(gen_random_uuid(),'desktop_delivery','pending-send',$1,'pending-send','leased',
                 now(),now()+interval '30 seconds',1,gen_random_uuid())",
        )
        .bind(PROJECT)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    };
    let (result, ()) = writer_order::closed_turn_after_writer(&f, "mixed", lease).await;
    assert_eq!(result["reason"], "CLAIM_CONFLICT", "{result}");
    assert!(
        scalar(
            &f,
            "SELECT NOT purged AND (SELECT count(*) FROM checklist.deliveries
        WHERE id IN ('delivery-mixed','pending-send'))=2 FROM checklist.tickets WHERE id='mixed'"
        )
        .await
    );

    assert_ready_worker_blocks(&f).await;
    sqlx::query("UPDATE checklist.worker_jobs SET state='complete' WHERE kind='delivery' AND dedupe_key='other-key'")
        .execute(&f.pool).await.unwrap();
    let result = store::closed_turn(&f.store, PROJECT, "mixed")
        .await
        .unwrap();
    assert_eq!(result["task"]["purged"], true, "{result}");
}

async fn assert_ready_worker_blocks(f: &Fixture) {
    for (kind, key, target) in [
        ("desktop_delivery", "pending-send", "new-session"),
        ("delivery", "other-key", "pending-send"),
    ] {
        let result = sqlx::query(
            "UPDATE checklist.worker_jobs SET kind=$1,dedupe_key=$2,target_id=$3,state='ready',
                lease_until=NULL,lease_owner=NULL
            WHERE kind='desktop_delivery' AND dedupe_key='pending-send'",
        )
        .bind(kind)
        .bind(key)
        .bind(target)
        .execute(&f.pool)
        .await
        .unwrap();
        assert_eq!(result.rows_affected(), 1);
        let result = store::closed_turn(&f.store, PROJECT, "mixed")
            .await
            .unwrap();
        assert_eq!(result["reason"], "CLAIM_CONFLICT", "{kind}: {result}");
    }
}

#[checklist_test_pg::pg_test]
async fn uncertain_deliveries_still_block_commands_and_unproved_auto_expiry() {
    let (_serial, f, service) = regression_fixture().await;
    quarantined(&f, "regression-purge", 1).await;
    sqlx::query(
        "UPDATE checklist.tickets SET trashed=true,archived=true WHERE id='regression-purge'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    assert_eq!(failure(purge_preview(&f, &service).await), "CLAIM_CONFLICT");
    let ids = [
        "normal", "current", "partial", "recent", "queued", "attempt", "mismatch", "desktop",
    ];
    for (i, id) in ids.iter().enumerate() {
        quarantined(&f, id, i as i32 + 2).await;
    }
    sqlx::raw_sql(
        "UPDATE checklist.tickets SET closed_at=updated_at, close_activity_at=updated_at WHERE id='normal';
         UPDATE checklist.deliveries SET state='queued' WHERE id='delivery-current';
         UPDATE checklist.deliveries SET details=details-'recipient_session_id' WHERE id='delivery-partial';
         UPDATE checklist.deliveries SET updated_at=now() WHERE id='delivery-recent';
         UPDATE checklist.deliveries SET details=details||jsonb_build_object('id','other') WHERE id='delivery-mismatch';
         INSERT INTO checklist.worker_jobs(id,kind,dedupe_key,project_id,target_id,state,available_at)
         SELECT gen_random_uuid(),'delivery','other-key',project_id,id,'ready',now()
         FROM checklist.deliveries WHERE id='delivery-queued';
         INSERT INTO checklist.worker_jobs(id,kind,dedupe_key,project_id,target_id,state,available_at)
         SELECT gen_random_uuid(),'desktop_delivery',id,project_id,'old-session','leased',now()
         FROM checklist.deliveries WHERE id='delivery-desktop';
         WITH job AS (
             INSERT INTO checklist.worker_jobs(id,kind,dedupe_key,project_id,target_id,state,available_at)
             SELECT gen_random_uuid(),'delivery','attempt-key',project_id,id,'complete',now()
             FROM checklist.deliveries WHERE id='delivery-attempt' RETURNING *
         )
         INSERT INTO checklist.delivery_effect_attempts(project_id,delivery_id,ordinal,intent_id,
             job_id,lease_epoch,recipient_generation,admitted_at,outcome)
         SELECT project_id,target_id,0,gen_random_uuid(),id,1,3,now(),'unknown' FROM job"
    ).execute(&f.pool).await.unwrap();
    for id in ids {
        let result = store::closed_turn(&f.store, PROJECT, id).await.unwrap();
        assert_eq!(result["reason"], "CLAIM_CONFLICT", "{id}: {result}");
    }
    assert!(
        scalar(
            &f,
            "SELECT NOT EXISTS(SELECT FROM checklist.tickets WHERE purged)"
        )
        .await
    );
}
