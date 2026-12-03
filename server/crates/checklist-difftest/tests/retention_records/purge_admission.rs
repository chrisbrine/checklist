use super::*;

pub(super) async fn unknown_delivery_blocks_purge_with_or_without_attempt_evidence() {
    let (_serial, f, service) = regression_fixture().await;
    ticket(&f, "regression-purge", 1, "open", true, 0).await;
    note(&f, "unresolved-note", "regression-purge").await;
    let before_delivery = success(purge_preview(&f, &service).await);
    sqlx::query(
        "INSERT INTO checklist.deliveries(project_id,id,revision,message_id,recipient_session_id,
             recipient_generation,state,created_at,external_outcome)
         VALUES ($1,'unresolved-delivery',1,'unresolved-note','historical-recipient',1,
             'quarantined',clock_timestamp(),'unknown')",
    )
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();

    assert_eq!(failure(purge_preview(&f, &service).await), "CLAIM_CONFLICT");
    assert_eq!(
        failure(confirm_purge(&f, &service, &before_delivery).await),
        "CLAIM_CONFLICT"
    );
    assert_delivery_attempt_blocks_purge(&f, &service).await;
}

pub(super) async fn current_archive_preview_remains_usable_after_thirty_minutes() {
    let (_serial, f, service) = regression_fixture().await;
    archive_original(&f, &service).await;
    let preview = archive_preview(&f, &service).await;
    sqlx::query(
        "UPDATE checklist.cleanup_previews
         SET created_at=created_at-interval '31 minutes',expires_at=expires_at-interval '31 minutes'
         WHERE preview_id=$1",
    )
    .bind(preview["cleanup_preview_id"].as_str())
    .execute(&f.pool)
    .await
    .unwrap();

    let applied = success(confirm_archive(&f, &service, 1, &preview).await);
    assert_eq!(applied["cleanup_job"]["state"], "queued");
}

pub(super) async fn stale_and_day_old_native_previews_remain_unusable() {
    let (_serial, f, service) = regression_fixture().await;
    archive_original(&f, &service).await;
    let stale = archive_preview(&f, &service).await;
    sqlx::query("UPDATE checklist.tickets SET revision=2 WHERE id='archive-ticket'")
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        failure(confirm_archive(&f, &service, 2, &stale).await),
        "CLEANUP_PREVIEW_REQUIRED"
    );
    let current = archive_preview(&f, &service).await;
    let id = current["cleanup_preview_id"].as_str().unwrap();
    sqlx::query(
        "UPDATE checklist.cleanup_previews SET created_at=created_at-interval '23 hours',
          expires_at=expires_at-interval '23 hours' WHERE preview_id=$1",
    )
    .bind(id)
    .execute(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        archive_preview(&f, &service).await["cleanup_preview_id"],
        id
    );

    sqlx::query(
        "UPDATE checklist.cleanup_previews SET created_at=created_at-interval '2 hours',
         expires_at=expires_at-interval '2 hours' WHERE preview_id=$1",
    )
    .bind(id)
    .execute(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        failure(confirm_archive(&f, &service, 2, &current).await),
        "CLEANUP_PREVIEW_REQUIRED"
    );
    assert_expired_previews_retire(&f).await;
}

pub(super) async fn purge_review_covers_cleanup_preview_content_and_shared_references() {
    let (_serial, f, service) = regression_fixture().await;
    ticket(&f, "regression-purge", 1, "open", true, 0).await;
    let initial = success(purge_preview(&f, &service).await);
    sqlx::query(
        "INSERT INTO checklist.cleanup_previews(project_id,id,preview_id,task_id,revision,task_revision,
          settings_revision,plan_fingerprint,created_at,expires_at,historical,details)
         SELECT $1,v.id,v.preview_id,'regression-purge',1,1,1,'fixture',
           clock_timestamp(),clock_timestamp()+interval '24 hours',v.historical,'{}'
         FROM (VALUES ('late-preview','late-preview',false),('shared-preview','share-token',true))
           v(id,preview_id,historical)"
    ).bind(PROJECT).execute(&f.pool).await.unwrap();
    assert_eq!(
        failure(confirm_purge(&f, &service, &initial).await),
        "PURGE_PREVIEW_STALE"
    );

    seed_shared_preview(&f).await;
    assert_preview_content_is_digest_bound(&f, &service).await;
    assert_purge_keeps_shared_preview(&f, &service).await;
}

async fn assert_delivery_attempt_blocks_purge(f: &Fixture, service: &Retention) {
    sqlx::raw_sql(
        "UPDATE checklist.deliveries SET external_outcome='delivered' WHERE id='unresolved-delivery';
         WITH job AS (
             INSERT INTO checklist.worker_jobs(id,kind,dedupe_key,project_id,target_id,state,available_at)
             VALUES (gen_random_uuid(),'delivery_push','unresolved-fixture','project-identity',
                     'unresolved-delivery','complete',clock_timestamp()) RETURNING id
         )
         INSERT INTO checklist.delivery_effect_attempts(project_id,delivery_id,ordinal,intent_id,
             job_id,lease_epoch,recipient_generation,admitted_at,outcome)
         SELECT 'project-identity','unresolved-delivery',0,gen_random_uuid(),id,1,1,
             clock_timestamp(),'unknown' FROM job"
    ).execute(&f.pool).await.unwrap();

    assert_eq!(failure(purge_preview(f, service).await), "CLAIM_CONFLICT");
    assert!(
        scalar(
            f,
            "SELECT EXISTS(SELECT FROM checklist.deliveries WHERE id='unresolved-delivery')
        AND EXISTS(SELECT FROM checklist.messages WHERE id='unresolved-note')"
        )
        .await
    );
    sqlx::query("UPDATE checklist.delivery_effect_attempts SET outcome='delivered' WHERE delivery_id='unresolved-delivery'")
        .execute(&f.pool).await.unwrap();
    let preview = success(purge_preview(f, service).await);
    assert_eq!(
        success(confirm_purge(f, service, &preview).await)["task"]["purged"],
        true
    );
}

async fn assert_expired_previews_retire(f: &Fixture) {
    let (retired, next) = store::retire_cleanup_previews(&f.store, PROJECT, None)
        .await
        .unwrap();
    assert_eq!(retired, 2);
    let (retired, end) = store::retire_cleanup_previews(&f.store, PROJECT, next.as_deref())
        .await
        .unwrap();
    assert_eq!((retired, end), (0, None));
    assert!(scalar(f, "SELECT count(*)=0 FROM checklist.cleanup_previews").await);
}

async fn seed_shared_preview(f: &Fixture) {
    sqlx::raw_sql(
        "INSERT INTO checklist.workflow_records(id,project_id,family,revision,details)
         VALUES ('independent','other-project','checkpoint',1,'{\"preview\":\"share-token\"}');
         INSERT INTO checklist.storage_jobs
             (id,project_id,task_id,revision,kind,state,created_at,updated_at,details,summary)
         VALUES ('shared-job','project-identity','regression-purge',1,'archive_cleanup','canceled',
                 clock_timestamp(),clock_timestamp(),'{\"cleanup_preview_id\":\"share-token\"}','{}'),
                ('late-job','project-identity','regression-purge',1,'archive_cleanup','completed',
                 clock_timestamp(),clock_timestamp(),'{\"cleanup_preview_id\":\"late-preview\"}','{}');
         UPDATE checklist.cleanup_previews SET applied_job_id='shared-job' WHERE id='shared-preview';
         UPDATE checklist.cleanup_previews SET applied_job_id='late-job' WHERE id='late-preview';"
    ).execute(&f.pool).await.unwrap();
    note(f, "preview-dependency", "regression-purge").await;
    let body = payload(f, "{\"note_id\":\"preview-dependency\"}").await;
    sqlx::query("UPDATE checklist.cleanup_previews SET payload_id=$1 WHERE id='shared-preview'")
        .bind(body)
        .execute(&f.pool)
        .await
        .unwrap();
}

async fn assert_preview_content_is_digest_bound(f: &Fixture, service: &Retention) {
    let before_edit = success(purge_preview(f, service).await);
    assert_eq!(
        before_edit["impact"]["record_counts"],
        json!({"cleanup_job":1,"cleanup_preview":1})
    );
    assert_eq!(before_edit["impact"]["removed_record_count"], 2);
    assert_eq!(before_edit["impact"]["shared_record_count"], 3);
    sqlx::query("UPDATE checklist.cleanup_previews SET details='{\"changed\":true}' WHERE id='late-preview'")
        .execute(&f.pool).await.unwrap();
    assert_eq!(
        failure(confirm_purge(f, service, &before_edit).await),
        "PURGE_PREVIEW_STALE"
    );
}

async fn assert_purge_keeps_shared_preview(f: &Fixture, service: &Retention) {
    let current = success(purge_preview(f, service).await);
    let applied = success(confirm_purge(f, service, &current).await);
    assert_eq!(
        applied["counts"]["removed_records"],
        current["impact"]["removed_record_count"]
    );
    assert!(
        scalar(
            f,
            "SELECT EXISTS(SELECT FROM checklist.cleanup_previews WHERE id='shared-preview')
        AND EXISTS(SELECT FROM checklist.storage_jobs WHERE id='shared-job')
        AND EXISTS(SELECT FROM checklist.messages WHERE id='preview-dependency')
        AND NOT EXISTS(SELECT FROM checklist.cleanup_previews WHERE id='late-preview')
        AND NOT EXISTS(SELECT FROM checklist.storage_jobs WHERE id='late-job')"
        )
        .await
    );
}
