use super::*;
use checklist_store_retention::retention_records as retention;

pub(super) async fn closed(f: &Fixture) -> Value {
    for (id, n, status, trashed, age) in [
        ("aged", 4, "done", false, 5),
        ("recent", 5, "canceled", false, 2),
        ("old-open", 6, "open", true, 20),
        ("old-note", 7, "done", false, 7),
        ("pending-check", 8, "done", false, 8),
    ] {
        ticket(f, id, n, status, trashed, age).await;
    }
    note(f, "activity", "old-note").await;
    sqlx::query(
        "INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,state,details)
         VALUES ('pending-exec',$1,'pending-check','source_execution',1,'running','{}')",
    ).bind(PROJECT).execute(&f.pool).await.unwrap();
    let mut tx = f.pool.begin().await.unwrap();
    retention::save_closed_policy(
        &mut tx,
        PROJECT,
        ClosedPolicy {
            closed_days: 3,
            closed_purge_enabled: true,
            done_evidence_enabled: false,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    process_due_tickets(f).await;
    json!({"aged_purged":scalar(f,"SELECT purged FROM checklist.tickets WHERE id='aged'").await,
        "recent_kept":scalar(f,"SELECT NOT purged FROM checklist.tickets WHERE id='recent'").await,
        "open_kept":scalar(f,"SELECT NOT purged FROM checklist.tickets WHERE id='old-open'").await,
        "note_resets_age":scalar(f,"SELECT NOT purged FROM checklist.tickets WHERE id='old-note'").await,
        "pending_check_kept":scalar(f,"SELECT NOT purged FROM checklist.tickets WHERE id='pending-check'").await})
}

pub(super) async fn done_and_routine_retention(f: &Fixture, service: &Retention) {
    ticket(f, "done-evidence", 9, "done", false, 0).await;
    let mut tx = f.pool.begin().await.unwrap();
    retention::save_closed_policy(&mut tx, PROJECT, ClosedPolicy::default())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let object = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,
         object_key,display_name,size,sha256,state,created_at,updated_at)
         VALUES ($1,$1,$2,'done-evidence','source_capture',1,1,'fixture','fixture/capture','fixture',8,
                 sha256('fixture'::bytea),'available',clock_timestamp(),clock_timestamp())",
    ).bind(object).bind(PROJECT).execute(&f.pool).await.unwrap();

    let id = assert_done_evidence_receipt(f, service, object).await;
    wake_backup_waiters(f, object).await;
    assert_done_evidence_invalidated_by_reopen(f, &id, object).await;
}

async fn process_due_tickets(f: &Fixture) {
    let due = store::due_tickets(&f.store, PROJECT, None).await.unwrap();
    assert_eq!(
        due.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        ["aged", "pending-check"]
    );
    for row in due {
        let outcome = store::closed_turn(&f.store, PROJECT, &row.id)
            .await
            .unwrap();
        if row.id == "aged" {
            assert_eq!(outcome["task"]["purged"], true, "{outcome}");
        }
    }
}

async fn assert_done_evidence_receipt(f: &Fixture, service: &Retention, object: Uuid) -> String {
    let list_args = json!({"limit":1});
    let list = api::read(
        service,
        &f.owner.access_token,
        PROJECT,
        Method::CleanupReceipts,
        &list_args,
    )
    .await
    .unwrap();
    let old_cursor = list["next_cursor"].as_str().unwrap();
    assert!(list["first_pass_receipt_id"].is_string());
    let held = store::closed_turn(&f.store, PROJECT, "done-evidence")
        .await
        .unwrap();
    assert_eq!(held["state"], "completed", "Done evidence outcome: {held}");
    let same_route = |args| {
        api::read(
            service,
            &f.owner.access_token,
            PROJECT,
            Method::CleanupReceipts,
            args,
        )
    };
    let stale_args = json!({"limit":1,"cursor":old_cursor});
    assert_eq!(
        same_route(&stale_args).await.unwrap_err().code(),
        "CURSOR_RESET"
    );
    let page = same_route(&list_args).await.unwrap();
    let receipt = page["receipts"][0]["id"].as_str().unwrap();
    let object_args = json!({"receipt_id":receipt,"section":"objects"});
    let page = same_route(&object_args).await.unwrap();
    assert_eq!(
        page["objects"][0]["object"]["object_id"],
        object.to_string()
    );
    let id = held["id"].as_str().unwrap();
    assert_eq!(
        held["summary"]["retained_reasons"]["backup_required"]["count"],
        1
    );
    assert!(
        scalar(
            f,
            "SELECT NOT purged FROM checklist.tickets WHERE id='done-evidence'"
        )
        .await
    );
    assert_eq!(
        store::closed_turn(&f.store, PROJECT, "done-evidence")
            .await
            .unwrap()["state"],
        "skipped"
    );
    id.to_owned()
}

async fn wake_backup_waiters(f: &Fixture, object: Uuid) {
    sqlx::query("INSERT INTO checklist.backup_generations(id,revision,state,created_at,completed_at,verified_at,cleanup_proof_order)
        VALUES ('newer-backup',1,'complete',clock_timestamp(),clock_timestamp(),clock_timestamp(),2)")
        .execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.backup_objects(backup_id,object_id,sha256,size,locator,verified_at)
        SELECT 'newer-backup',id,sha256,size,'fixture/done-copy',clock_timestamp() FROM checklist.objects WHERE id=$1")
        .bind(object).execute(&f.pool).await.unwrap();
    assert_eq!(
        store::requeue_backup_waiters(&f.store, 2, 16)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        store::requeue_backup_waiters(&f.store, 2, 16)
            .await
            .unwrap(),
        0
    );
}

async fn assert_done_evidence_invalidated_by_reopen(f: &Fixture, id: &str, object: Uuid) {
    let mut tx = f.pool.begin().await.unwrap();
    assert_eq!(
        retention::recheck_ticket_item(&mut tx, PROJECT, id, object, None)
            .await
            .unwrap()
            .object_id,
        object
    );
    tx.rollback().await.unwrap();
    sqlx::query("UPDATE checklist.tickets SET status_id='open',closed_at=NULL,revision=revision+1 WHERE id='done-evidence'")
        .execute(&f.pool).await.unwrap();
    let mut tx = f.pool.begin().await.unwrap();
    assert!(matches!(
        retention::recheck_ticket_item(&mut tx, PROJECT, id, object, None).await,
        Err(Error::RetentionUnproved)
    ));
    tx.rollback().await.unwrap();
    assert!(
        scalar(
            f,
            "SELECT state='available' FROM checklist.objects WHERE ticket_id='done-evidence'"
        )
        .await
    );
}
