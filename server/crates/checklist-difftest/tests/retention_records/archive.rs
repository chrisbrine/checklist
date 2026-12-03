use super::*;
use checklist_store_retention::retention_records as retention;

pub(super) async fn archive(f: &Fixture, service: &Retention) -> Value {
    let object = archive_original(f, service).await;
    let (stale, applied) = archive_after_refused_preview(f, service, object).await;
    let job = applied["cleanup_job"]["id"].as_str().unwrap();
    assert_archive_waits_for_backup_and_live_references(f, job, object).await;
    let canceled = success(
        command(
            f,
            service,
            Method::CleanupCancel,
            json!({"cleanup_job_id":job,"expected_revision":1}),
        )
        .await,
    );
    assert_eq!(canceled["items"][0]["state"], "canceled");
    let mut tx = f.pool.begin().await.unwrap();
    assert!(
        retention::recheck_archive_item(&mut tx, PROJECT, job, object, None)
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();
    let count = canceled["selected_logical_original_bytes"]
        .as_i64()
        .unwrap();
    json!({"selected_bytes":count,"stale":stale,"canceled":canceled["state"]=="canceled",
        "original_preserved":scalar(f,"SELECT state='available' FROM checklist.objects WHERE ticket_id='archive-ticket'").await,
        "external_excluded":canceled["items"].as_array().unwrap().len()==1})
}

pub(super) async fn archive_original(f: &Fixture, service: &Retention) -> Uuid {
    ticket(f, "archive-ticket", 3, "open", false, 0).await;
    let settings = json!({"expected_revision":1,"settings_revision":1,"archive_storage":{
        "preset":"clean_large_managed_on_archive","large_original_bytes":1,"retained_budget_bytes":0}});
    success(command(f, service, Method::ArchiveSettings, settings).await);
    let object = Uuid::new_v4();
    for (id, mode) in [
        ("live-managed-original", "managed"),
        ("external-archive", "reference"),
    ] {
        sqlx::query(
            "INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability,size,sha256)
             VALUES ($1,$2,1,'archive-ticket','fixture.txt',$3,'available',8,sha256('fixture'::bytea))"
        ).bind(PROJECT).bind(id).bind(mode).execute(&f.pool).await.unwrap();
    }
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,
         object_key,display_name,size,sha256,state,created_at,updated_at)
         VALUES ($1,$1,$2,'archive-ticket','attachment_original',1,1,'fixture','fixture/original','fixture',8,
                 sha256('fixture'::bytea),'available',clock_timestamp(),clock_timestamp())",
    ).bind(object).bind(PROJECT).execute(&f.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.object_references VALUES ($1,'attachment','live-managed-original','original',$2,'archive-ticket',true)",
    ).bind(object).bind(PROJECT).execute(&f.pool).await.unwrap();
    object
}

pub(super) async fn archive_admission_ready(f: &Fixture, job: &str, object: Uuid) {
    sqlx::query(
        "UPDATE checklist.storage_jobs SET details=jsonb_set(details::jsonb,'{not_before}',
        to_jsonb(clock_timestamp()-interval '1 second')) WHERE id=$1",
    )
    .bind(job)
    .execute(&f.pool)
    .await
    .unwrap();
    let proof = "fixture-backup";
    sqlx::query("INSERT INTO checklist.backup_generations(id,revision,state,created_at,completed_at,verified_at,cleanup_proof_order)
        VALUES ($1,1,'complete',clock_timestamp(),clock_timestamp(),clock_timestamp(),1)")
        .bind(proof).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.backup_objects(backup_id,object_id,sha256,size,locator,verified_at)
        SELECT $1,id,sha256,size,'fixture/backup',clock_timestamp() FROM checklist.objects WHERE id=$2")
        .bind(proof).bind(object).execute(&f.pool).await.unwrap();
}

async fn archive_after_refused_preview(
    f: &Fixture,
    service: &Retention,
    object: Uuid,
) -> (String, Value) {
    let args = json!({"task_id":"archive-ticket"});
    let preview = success(command(f, service, Method::ArchivePreview, args.clone()).await);
    assert_eq!(preview["attachment_ids"], json!(["live-managed-original"]));
    assert_eq!(preview["clean_bytes"], 8);
    sqlx::query("UPDATE checklist.objects SET hold=true WHERE id=$1")
        .bind(object)
        .execute(&f.pool)
        .await
        .unwrap();
    let archive_args = json!({"task_id":"archive-ticket","expected_revision":1,"cleanup":true,
        "cleanup_preview_id":preview["cleanup_preview_id"]});
    let stale =
        failure(command(f, service, Method::ArchiveWithCleanup, archive_args.clone()).await);
    assert_eq!(stale, "CLEANUP_PREVIEW_REQUIRED");
    assert!(
        scalar(
            f,
            "SELECT NOT archived FROM checklist.tickets WHERE id='archive-ticket'"
        )
        .await
    );
    sqlx::query("UPDATE checklist.objects SET hold=false WHERE id=$1")
        .bind(object)
        .execute(&f.pool)
        .await
        .unwrap();
    let repeat = success(command(f, service, Method::ArchivePreview, args).await);
    assert_eq!(repeat["cleanup_preview_id"], preview["cleanup_preview_id"]);
    let applied = success(command(f, service, Method::ArchiveWithCleanup, archive_args).await);
    (stale, applied)
}

async fn assert_archive_waits_for_backup_and_live_references(f: &Fixture, job: &str, object: Uuid) {
    let mut tx = f.pool.begin().await.unwrap();
    assert!(
        retention::recheck_archive_item(&mut tx, PROJECT, job, object, None)
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();
    archive_admission_ready(f, job, object).await;
    assert_foreign_workflow_blocks_archive(f, job, object).await;
    sqlx::query("UPDATE checklist.workflow_records SET details='{}' WHERE id='new-foreign-user'")
        .execute(&f.pool)
        .await
        .unwrap();
    let mut tx = f.pool.begin().await.unwrap();
    assert_eq!(
        retention::recheck_archive_item(&mut tx, PROJECT, job, object, None)
            .await
            .unwrap()
            .object_id,
        object
    );
    tx.rollback().await.unwrap();
}

async fn assert_foreign_workflow_blocks_archive(f: &Fixture, job: &str, object: Uuid) {
    sqlx::query(
        "INSERT INTO checklist.workflow_records(id,project_id,family,revision,details)
        VALUES ('new-foreign-user',$1,'source_capture',1,jsonb_build_object('artifact',$2::text))",
    )
    .bind(OTHER_PROJECT)
    .bind(object.to_string())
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
