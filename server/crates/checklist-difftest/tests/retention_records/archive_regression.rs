use super::*;
use checklist_store_retention::retention_records as retention;

pub(super) async fn closed_ticket_with_unknown_change_time_is_kept() {
    let (_serial, f, _) = regression_fixture().await;
    ticket(&f, "unknown-change", 1, "canceled", false, 40).await;
    sqlx::query("UPDATE checklist.tickets SET updated_at=NULL WHERE id='unknown-change'")
        .execute(&f.pool)
        .await
        .unwrap();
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

    assert!(
        store::due_tickets(&f.store, PROJECT, None)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store::closed_turn(&f.store, PROJECT, "unknown-change")
            .await
            .unwrap()["state"],
        "skipped"
    );
    assert!(
        scalar(
            &f,
            "SELECT NOT purged FROM checklist.tickets WHERE id='unknown-change'"
        )
        .await
    );
}

pub(super) async fn archive_preview(f: &Fixture, service: &Retention) -> Value {
    success(
        command(
            f,
            service,
            Method::ArchivePreview,
            json!({"task_id":"archive-ticket"}),
        )
        .await,
    )
}

pub(super) async fn confirm_archive(
    f: &Fixture,
    service: &Retention,
    revision: i64,
    preview: &Value,
) -> ReceiptOutcome {
    command(
        f,
        service,
        Method::ArchiveWithCleanup,
        json!({
            "task_id":"archive-ticket","expected_revision":revision,"cleanup":true,
            "cleanup_preview_id":preview["cleanup_preview_id"],
        }),
    )
    .await
}

pub(super) async fn archive_preview_and_cleanup_succeed_after_an_unrelated_commit() {
    let (_serial, f, service) = regression_fixture().await;
    let object = archive_original(&f, &service).await;
    let run = async |method: Method, args: Value| {
        let signed = sign_command(&f, method.name(), Some(PROJECT), &args).await;
        let receipt = api::submit(
            &service,
            &f.owner.access_token,
            PROJECT,
            method,
            &args,
            signed.mutation(),
        )
        .await
        .unwrap();
        let (lease, run) = start(&f, PROJECT, queued(receipt)).await;
        while_unrelated_commits(
            &f,
            service.finish_queued(method, (caller(), scope(PROJECT)), &run, &lease, &Runner),
        )
        .await
        .unwrap();
        success(
            f.service
                .owner_receipt(
                    &f.owner.access_token,
                    Some(PROJECT),
                    signed.mutation().command_id,
                )
                .await
                .unwrap()
                .outcome,
        )
    };
    let preview = run(Method::ArchivePreview, json!({"task_id":"archive-ticket"})).await;
    assert_eq!(preview["attachment_ids"], json!(["live-managed-original"]));
    let applied = run(
        Method::ArchiveWithCleanup,
        json!({"task_id":"archive-ticket","expected_revision":1,"cleanup":true,
               "cleanup_preview_id":preview["cleanup_preview_id"]}),
    )
    .await;
    assert_eq!(applied["task"]["archived"], true);
    let queued_object: Uuid =
        sqlx::query_scalar("SELECT object_id FROM checklist.storage_job_items WHERE job_id=$1")
            .bind(applied["cleanup_job"]["id"].as_str().unwrap())
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(queued_object, object);
}

pub(super) async fn archive_preview_and_admission_use_the_active_attachment() {
    let (_serial, f, service) = regression_fixture().await;
    let object = archive_original(&f, &service).await;
    sqlx::raw_sql(
        "UPDATE checklist.attachments SET revision=7 WHERE id='live-managed-original';
         INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability,size,sha256,unlinked)
         VALUES ('project-identity','inactive-original',99,'archive-ticket','inactive.txt',
                 'managed','available',8,sha256('fixture'::bytea),true)"
    ).execute(&f.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.object_references VALUES
         ($1,'attachment','inactive-original','original',$2,'archive-ticket',false)",
    )
    .bind(object)
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();

    let preview = archive_preview(&f, &service).await;
    assert_eq!(preview["attachment_ids"], json!(["live-managed-original"]));
    assert_eq!(preview["clean_bytes"], 8);
    let applied = success(confirm_archive(&f, &service, 1, &preview).await);
    let job = applied["cleanup_job"]["id"].as_str().unwrap();
    archive_admission_ready(&f, job, object).await;
    assert_active_attachment_descriptor(&f, job, object).await;
    assert_foreign_preview_blocks_admission(&f, job, object).await;
}

async fn assert_foreign_preview_blocks_admission(f: &Fixture, job: &str, object: Uuid) {
    foreign_preview_ticket(f).await;
    let body = payload(f, &json!({"object_id":object}).to_string()).await;
    sqlx::query(
        "INSERT INTO checklist.cleanup_previews(project_id,id,preview_id,task_id,revision,task_revision,
          settings_revision,plan_fingerprint,created_at,historical,details,payload_id)
         VALUES ($1,'source-preview','source-token','preview-source-ticket',1,1,1,'fixture',
                 clock_timestamp(),true,'{}',$2)",
    )
    .bind(OTHER_PROJECT)
    .bind(body)
    .execute(&f.pool)
    .await
    .unwrap();
    let mut tx = f.pool.begin().await.unwrap();
    assert!(matches!(
        retention::recheck_archive_item(&mut tx, PROJECT, job, object, None).await,
        Err(Error::RetentionUnproved)
    ));
    tx.rollback().await.unwrap();
}

async fn assert_active_attachment_descriptor(f: &Fixture, job: &str, object: Uuid) {
    let hash: String = sqlx::query_scalar("SELECT encode(sha256('fixture'::bytea),'hex')")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let exact = json!({
        "object_id":object,"revision":1,"size":8,"sha256":hash,"kind":"attachment_original",
        "attachment_id":"live-managed-original","attachment_revision":7,"reason":null,
    });
    let queued: Value = sqlx::query_scalar(
        "SELECT descriptor::jsonb FROM checklist.storage_job_items WHERE job_id=$1 AND object_id=$2"
    ).bind(job).bind(object).fetch_one(&f.pool).await.unwrap();
    assert_eq!(queued, exact);
    let mut tx = f.pool.begin().await.unwrap();
    let admitted = retention::recheck_archive_item(&mut tx, PROJECT, job, object, None)
        .await
        .unwrap();
    assert_eq!(serde_json::to_value(admitted).unwrap(), exact);
    tx.rollback().await.unwrap();
}
