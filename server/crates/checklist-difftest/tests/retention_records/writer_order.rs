use super::*;
use checklist_store_retention::retention_records as retention;

pub(super) async fn cancel_archive_settles_held_and_suspended_items_and_preserves_outcomes() {
    let (_serial, f, service) = regression_fixture().await;
    let object = archive_original(&f, &service).await;
    let preview = archive_preview(&f, &service).await;
    let applied = success(confirm_archive(&f, &service, 1, &preview).await);
    let job = applied["cleanup_job"]["id"].as_str().unwrap();
    sqlx::query(
        "INSERT INTO checklist.object_removal_intents
             (id,object_id,live_revision,live_locator,trash_locator,state,admitted_at)
         VALUES (gen_random_uuid(),$1,1,'{}','{}','admitted',clock_timestamp())",
    )
    .bind(object)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.storage_job_items(job_id,section,ordinal,state,reason,descriptor)
         VALUES ($1,'originals',1,'held','fixture','{}'),($1,'originals',2,'suspended','fixture','{}'),
                ($1,'originals',3,'removed',NULL,'{}'),($1,'originals',4,'already_missing',NULL,'{}'),
                ($1,'originals',5,'retained','fixture','{}')"
    ).bind(job).execute(&f.pool).await.unwrap();

    let canceled = success(
        command(
            &f,
            &service,
            Method::CleanupCancel,
            json!({
                "cleanup_job_id":job,"expected_revision":1
            }),
        )
        .await,
    );
    assert_eq!(canceled["state"], "canceled");
    let items = canceled["items"].as_array().unwrap();
    assert_eq!(
        items
            .iter()
            .map(|item| item["state"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "pending",
            "canceled",
            "canceled",
            "removed",
            "already_missing",
            "retained"
        ]
    );
    assert!(items[1]["reason"].is_null() && items[2]["reason"].is_null());
}

pub(super) async fn wait_for_blocked_query(
    f: &Fixture,
    blockers: &[i32],
    query_patterns: &[&str],
    exclude: Option<i32>,
) -> i32 {
    use std::time::Duration;
    tokio::time::timeout(Duration::from_millis(375), poll_blocked_query(f, blockers, query_patterns, exclude))
        .await.expect("expected PostgreSQL blocker was not observed")
}

async fn poll_blocked_query(f: &Fixture, blockers: &[i32], query_patterns: &[&str], exclude: Option<i32>) -> i32 {
    loop {
        if let Some(pid) = sqlx::query_scalar(
            "SELECT pid FROM pg_stat_activity WHERE datname=current_database()
             AND pid IS DISTINCT FROM $3 AND query LIKE ANY($2)
             AND pg_blocking_pids(pid) && $1::integer[]",
        ).bind(blockers).bind(query_patterns).bind(exclude).fetch_optional(&f.pool).await.unwrap() {
            break pid;
        }
        tokio::time::sleep(std::time::Duration::from_millis(3)).await;
    }
}

pub(super) async fn while_unrelated_commits<T>(f: &Fixture, work: impl Future<Output = T>) -> T {
    use std::cell::Cell;

    let mut first = f.pool.begin().await.unwrap();
    let first_pid: i32 = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM checklist.epic_reference_fence WHERE singleton FOR SHARE",
    )
    .fetch_one(&mut *first)
    .await
    .unwrap();
    let mut second = f.pool.begin().await.unwrap();
    let first_interleave = Cell::new(false);
    let wait = async {
        let corpus_lock = ["%epic_reference_fence%FOR UPDATE%"];
        let worker = wait_for_blocked_query(f, &[first_pid], &corpus_lock, None).await;
        // Queue a second barrier behind the worker to catch the old retry as well.
        let (second_pid, ()) = tokio::join!(
            async {
                sqlx::query_scalar::<_, i32>(
                    "SELECT pg_backend_pid() FROM checklist.epic_reference_fence
                     WHERE singleton FOR UPDATE /* second retention test barrier */",
                )
                .fetch_one(&mut *second)
                .await
                .unwrap()
            },
            async {
                let barrier = ["%second retention test barrier%"];
                wait_for_blocked_query(f, &[worker], &barrier, None).await;
                commit_unrelated(f).await;
                first_interleave.set(true);
                first.commit().await.unwrap();
            }
        );
        wait_for_blocked_query(f, &[second_pid], &corpus_lock, Some(second_pid)).await;
        commit_unrelated(f).await;
        second.commit().await.unwrap();
    };
    tokio::pin!(work);
    tokio::select! {
        _result = &mut work => {
            assert!(first_interleave.get(), "work finished before the unrelated commit");
            _result
        }
        () = wait => work.await,
    }
}

async fn commit_unrelated(f: &Fixture) {
    // Commit an assigned transaction ID without changing any Checklist rows.
    sqlx::query("SELECT pg_current_xact_id()")
        .execute(&f.pool)
        .await
        .unwrap();
}

async fn project_command(f: &Fixture, method: &'static str, args: &Value) -> ReceiptOutcome {
    let signature = sign_command(f, method, Some(PROJECT), args).await;
    f.service
        .write_project_resource(
            &f.owner.access_token,
            method,
            Some(PROJECT),
            args,
            signature.mutation(),
        )
        .await
        .unwrap()
        .outcome
}

fn reopen_args(task: &str) -> Value {
    json!({"task_id":task,"expected_revision":1,"action":"reopen","reason":"Ordering test"})
}

async fn owner_note(f: &Fixture, task: &str) -> ReceiptOutcome {
    use checklist_api::communication::{decode_command_args, owner_write_composed};
    let wire = serde_json::to_vec(&json!({"task_id":task,"body":"Ordering note"})).unwrap();
    let args = decode_command_args("message_send", &wire).unwrap();
    let signature = sign_command(f, "message_send", Some(PROJECT), args.normalized()).await;
    owner_write_composed(
        &f.service,
        &f.owner.access_token,
        Some(PROJECT),
        &args,
        signature.mutation(),
        None,
    )
    .await
    .unwrap()
    .outcome
}

pub(super) async fn closed_turn_after_writer<T>(
    f: &Fixture,
    task: &str,
    writer: impl std::future::Future<Output = T>,
) -> (Value, T) {
    let mut barrier = f.pool.begin().await.unwrap();
    let pid: i32 =
        sqlx::query_scalar("SELECT pg_backend_pid() FROM checklist.store_removal_fence FOR SHARE")
            .fetch_one(&mut *barrier)
            .await
            .unwrap();
    let (result, written) = tokio::join!(store::closed_turn(&f.store, PROJECT, task), async {
        wait_for_blocked_query(f, &[pid], &["%store_removal_fence FOR UPDATE%"], None).await;
        let written = writer.await;
        barrier.commit().await.unwrap();
        written
    });
    (result.unwrap(), written)
}

async fn publish_attachment_rows(f: &Fixture, task: &str) {
    // Replay the successful upload publication's database effects, with the
    // project removal lock from its driver. Byte/receipt transport is outside
    // this fixture. Like the real path, there is no ticket-row update or event.
    let mut tx = f.pool.begin().await.unwrap();
    sqlx::query("SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$1 FOR SHARE")
        .bind(PROJECT)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "SELECT revision FROM checklist.tickets
                 WHERE project_id=$1 AND id=$2 AND NOT purged AND NOT trashed FOR SHARE",
    )
    .bind(PROJECT)
    .bind(task)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let attachment = Uuid::new_v4();
    let object = Uuid::new_v4();
    let hash = [23_u8; 32].to_vec();
    sqlx::query(
        "INSERT INTO checklist.objects
         (id,object_series_id,object_version,project_id,ticket_id,kind,bucket,object_key,bucket_role,state,display_name,size,sha256,revision,created_at,updated_at,retain_until)
         SELECT $3,$4,1,t.project_id,t.id,'attachment','fixture-managed','synthetic/ordered/original',
                'managed','available','Synthetic ordered attachment',8,$5,1,
                clock_timestamp(),clock_timestamp(),t.closed_at + make_interval(days=>p.closed_days)
         FROM checklist.tickets t JOIN checklist.projects p ON p.id=t.project_id
         WHERE (t.project_id,t.id)=($1,$2)",
    ).bind(PROJECT).bind(task).bind(object).bind(attachment).bind(&hash)
     .execute(&mut *tx).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.attachments (project_id,id,revision,task_id,artifact_id,name,mode,availability,sha256,size,created_at)
         VALUES ($1,$2,1,$3,$2,'Synthetic ordered attachment','managed','available',$4,8,clock_timestamp())",
    ).bind(PROJECT).bind(attachment.to_string()).bind(task).bind(hash)
     .execute(&mut *tx).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.object_references
         (object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
         VALUES ($1,'attachment',$2,'original',$3,$4,true),($1,'object_series',$2,'current',$3,$4,true)",
    ).bind(object).bind(attachment.to_string()).bind(PROJECT).bind(task)
     .execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
}

pub(super) async fn closed_purge_rechecks_writers_in_commit_order() {
    let (_serial, f, _) = regression_fixture().await;
    sqlx::query(
        "UPDATE checklist.projects
                 SET closed_days=3,closed_purge_enabled=true,done_evidence_enabled=false
                 WHERE id=$1",
    )
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
    for (i, task) in ["race-reopen", "race-note", "race-ref", "race-attachment"]
        .iter()
        .enumerate()
    {
        ticket(&f, task, i as i32 + 1, "canceled", false, 40).await;
    }
    ticket(&f, "race-source", 5, "open", false, 0).await;

    assert_reopen_and_note_win(&f).await;
    assert_incoming_reference_survives_purge(&f).await;
    let (attached, ()) = closed_turn_after_writer(
        &f,
        "race-attachment",
        publish_attachment_rows(&f, "race-attachment"),
    )
    .await;
    let actual: (bool, bool) = sqlx::query_as(
        "SELECT purged, EXISTS (SELECT FROM checklist.attachments WHERE task_id='race-attachment')
         FROM checklist.tickets WHERE id='race-attachment'",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    println!(
        "writer first: attachment outcome purged={}, attachment_exists={}",
        actual.0, actual.1
    );
    assert_eq!(
        actual,
        (false, true),
        "fresh attachment must reset closed-ticket age; retention={attached}"
    );
}

pub(super) async fn closed_purge_keeps_a_new_live_link_to_an_old_object() {
    let (_serial, f, _) = regression_fixture().await;
    sqlx::query(
        "UPDATE checklist.projects SET closed_days=3,closed_purge_enabled=true WHERE id=$1",
    )
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
    let task = "race-live-link";
    ticket(&f, task, 1, "canceled", false, 40).await;
    let object = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO checklist.objects
         (id,object_series_id,object_version,project_id,kind,bucket,object_key,state,display_name,
          size,sha256,revision,created_at,updated_at)
         VALUES ($1,$1,1,$2,'capture','fixture-managed','synthetic/old/capture','available',
                 'Synthetic old capture',8,$3,1,now()-interval '40 days',now()-interval '40 days')",
    )
    .bind(object)
    .bind(PROJECT)
    .bind([24_u8; 32].as_slice())
    .execute(&f.pool)
    .await
    .unwrap();

    let (cleanup, ()) =
        closed_turn_after_writer(&f, task, publish_old_capture_link(&f, task, object)).await;
    assert_eq!(cleanup["state"], "skipped");
    assert!(
        scalar(
            &f,
            "SELECT NOT purged FROM checklist.tickets WHERE id='race-live-link'"
        )
        .await
    );
    assert!(
        store::due_tickets(&f.store, PROJECT, None)
            .await
            .unwrap()
            .is_empty()
    );
}

pub(super) async fn done_evidence_succeeds_after_an_unrelated_commit() {
    let (_serial, f, _) = regression_fixture().await;
    ticket(&f, "done-evidence", 1, "done", false, 0).await;
    let mut tx = f.pool.begin().await.unwrap();
    retention::save_closed_policy(&mut tx, PROJECT, ClosedPolicy::default())
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let result =
        while_unrelated_commits(&f, store::closed_turn(&f.store, PROJECT, "done-evidence"))
            .await
            .unwrap();
    assert_eq!(result["cause"], "done_evidence", "{result}");
    assert_eq!(result["state"], "completed");
    assert!(result["id"].is_string());
}

pub(super) async fn done_evidence_and_reopen_share_lock_order() {
    let (_serial, f, _) = regression_fixture().await;
    sqlx::query(
        "UPDATE checklist.projects SET closed_purge_enabled=false,done_evidence_enabled=true
                 WHERE id=$1",
    )
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
    ticket(&f, "done-lock-order", 1, "done", false, 0).await;
    let (cleanup, reopened) = order_reopen_against_done_evidence(&f).await;
    println!(
        "done-evidence retention sqlstate={:?}; reopen returned={}",
        cleanup.as_ref().err().and_then(Error::sqlstate),
        reopened.is_ok()
    );
    let receipt = reopened.expect("project writer failed while ordering against Done evidence");
    success(receipt.outcome);
    assert!(
        scalar(
            &f,
            "SELECT NOT purged AND status_id='open' AND closed_at IS NULL
                         FROM checklist.tickets WHERE id='done-lock-order'"
        )
        .await
    );
    assert!(
        cleanup.is_ok(),
        "Done evidence blocked while holding the project lock: {cleanup:?}"
    );
}

async fn assert_reopen_and_note_win(f: &Fixture) {
    let args = reopen_args("race-reopen");
    let (reopened, result) = closed_turn_after_writer(
        f,
        "race-reopen",
        project_command(f, "task_transition", &args),
    )
    .await;
    success(result);
    assert_eq!(reopened["state"], "skipped");
    assert!(
        scalar(
            f,
            "SELECT NOT purged AND status_id='open' AND closed_at IS NULL
                          FROM checklist.tickets WHERE id='race-reopen'"
        )
        .await
    );
    println!("writer first: reopened ticket survives");

    let (noted, result) =
        closed_turn_after_writer(f, "race-note", owner_note(f, "race-note")).await;
    success(result);
    assert_eq!(noted["state"], "skipped");
    assert!(
        scalar(
            f,
            "SELECT NOT purged AND EXISTS (
        SELECT FROM checklist.messages WHERE task_id='race-note' AND body='Ordering note')
        FROM checklist.tickets WHERE id='race-note'"
        )
        .await
    );
    println!("writer first: note and its ticket survive");
}

async fn assert_incoming_reference_survives_purge(f: &Fixture) {
    let link = json!({"task_id":"race-source","expected_revision":1,"target_task_id":"race-ref",
                      "relation":"depends_on"});
    let (referenced, result) =
        closed_turn_after_writer(f, "race-ref", project_command(f, "task_link", &link)).await;
    success(result);
    assert_eq!(referenced["task"]["purged"], true);
    assert!(
        scalar(
            f,
            "SELECT EXISTS (SELECT FROM checklist.relations WHERE source_task_id='race-source'
                                      AND target_task_id='race-ref' AND state='active')"
        )
        .await
    );
    assert_eq!(failure(owner_note(f, "race-ref").await), "NOT_FOUND");
    assert_eq!(
        failure(project_command(f, "task_transition", &reopen_args("race-ref")).await),
        "NOT_FOUND"
    );
    println!(
        "writer first: inbound prerequisite survives on tombstone; purge first: later note and reopen are refused"
    );
}

async fn publish_old_capture_link(f: &Fixture, task: &str, object: Uuid) {
    let mut tx = f.pool.begin().await.unwrap();
    sqlx::query("SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$1 FOR SHARE")
        .bind(PROJECT)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.object_references
         (object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
         VALUES ($1,'capture','synthetic-link','original',$2,$3,true)",
    )
    .bind(object)
    .bind(PROJECT)
    .bind(task)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

async fn order_reopen_against_done_evidence(
    f: &Fixture,
) -> (
    Result<Value, Error>,
    Result<Receipt, checklist_store_core::AuthError>,
) {
    let args = reopen_args("done-lock-order");
    let signature = sign_command(f, "task_transition", Some(PROJECT), &args).await;
    let mut barrier = f.pool.begin().await.unwrap();
    let blocker: i32 = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM checklist.project_work_fences WHERE project_id=$1 FOR UPDATE",
    )
    .bind(PROJECT)
    .fetch_one(&mut *barrier)
    .await
    .unwrap();
    let work_lock = ["%project_work_fences WHERE project_id=% FOR UPDATE%"];
    let writer_locks = ["%project_removal_fences%FOR SHARE%"];
    let (cleanup, reopened) = tokio::join!(
        store::closed_turn(&f.store, PROJECT, "done-lock-order"),
        async {
            let retention_pid = wait_for_blocked_query(f, &[blocker], &work_lock, None).await;
            println!("Done evidence is queued for the project lock");
            let (_, reopened) = tokio::join!(
                async {
                    wait_for_blocked_query(
                        f,
                        &[blocker, retention_pid],
                        &writer_locks,
                        Some(retention_pid),
                    )
                    .await;
                    println!("Signed reopen is blocked by the barrier or by Done evidence");
                    barrier.commit().await.unwrap();
                },
                f.service.write_project_resource(
                    &f.owner.access_token,
                    "task_transition",
                    Some(PROJECT),
                    &args,
                    signature.mutation(),
                )
            );
            reopened
        },
    );
    (cleanup, reopened)
}
