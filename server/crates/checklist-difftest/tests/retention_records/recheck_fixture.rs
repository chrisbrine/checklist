//! Shared fixtures for CL-680 cleanup-worker recheck and `preview_refs` tests
//! and production-scale measurements.

use super::identity_fixture::{Fixture, OTHER_PROJECT, PROJECT};
use super::mock_s3::{MANAGED_BUCKET, MockS3, RECOVERY_BUCKET};
use checklist_domain::retention_records::ClosedPolicy;
use checklist_object_recovery::cleanup::{Cleanup, WorkerPermit};
use checklist_store_retention::retention_records as retention;
use serde_json::json;
use uuid::Uuid;

pub(crate) const SAMPLE_BYTES: &[u8] = b"fixture-bytes-0123456789";

pub(crate) async fn init_recheck_fixture() -> Fixture {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let projects = [PROJECT, OTHER_PROJECT];
    sqlx::query("INSERT INTO checklist.project_work_fences(project_id) SELECT unnest($1::text[])")
        .bind(projects)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
         SELECT p,'epic','EP-1',1,'Recheck fixture' FROM unnest($1::text[]) p",
    )
    .bind(projects)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,name,category,revision,sort_order)
         SELECT p,v.id,v.name,v.cat,1,v.ord
         FROM unnest($1::text[]) p
         CROSS JOIN (VALUES ('open','Open','queued',1),('done','Done','done',2)) v(id,name,cat,ord)",
    )
    .bind(projects)
    .execute(&f.pool)
    .await
    .unwrap();
    set_closed_policy(&f, ClosedPolicy::default()).await;
    insert_ticket_at(&f, OTHER_PROJECT, "foreign-holder", "RT-90", "open", 0).await;
    f
}

pub(crate) async fn set_closed_policy(f: &Fixture, policy: ClosedPolicy) {
    let mut tx = f.pool.begin().await.unwrap();
    retention::save_closed_policy(&mut tx, PROJECT, policy)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

pub(crate) async fn insert_ticket_at(
    f: &Fixture,
    project: &str,
    id: &str,
    key: &str,
    status: &str,
    age_days: i32,
) {
    let closed = status != "open";
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,
             created_at,updated_at,closed_at,close_activity_at)
         SELECT $1,$2,$3,1,'epic',$4,'Synthetic','ready',at,at,
                CASE WHEN $5 THEN at END,CASE WHEN $5 THEN at END
         FROM (SELECT clock_timestamp()-make_interval(days => $6) AS at) ts",
    )
    .bind(project)
    .bind(id)
    .bind(key)
    .bind(status)
    .bind(closed)
    .bind(age_days)
    .execute(&f.pool)
    .await
    .unwrap();
}

/// Seed a `done` ticket with a managed object and verified backup (no storage job yet).
pub(crate) async fn seed_done_ticket_with_backup(
    f: &Fixture,
    s3: &MockS3,
    ticket: &str,
    att_id: &str,
    ticket_num: i32,
) -> Uuid {
    insert_ticket_at(f, PROJECT, ticket, &format!("RT-{ticket_num}"), "done", 0).await;
    let object_id = Uuid::new_v4();
    let object_key =
        format!("projects/{PROJECT}/tickets/{ticket}/attachment/{object_id}/v1/{att_id}.bin");
    s3.put(MANAGED_BUCKET, &object_key, SAMPLE_BYTES.to_vec());
    seed_object_and_attachment(f, ticket, att_id, object_id, &object_key).await;
    seed_verified_backup(f, s3, object_id, ticket_num).await;
    object_id
}

/// Seed a `done` ticket with a managed object, verified backup, queued
/// `ticket_object_delete` job and leased `retention_bytes` worker job.
pub(crate) async fn seed_recheck_job(
    f: &Fixture,
    s3: &MockS3,
    ticket: &str,
    att_id: &str,
    ticket_num: i32,
) -> (Cleanup, WorkerPermit, Uuid) {
    let object_id = seed_done_ticket_with_backup(f, s3, ticket, att_id, ticket_num).await;
    let permit = seed_cleanup_worker_job(f, ticket, att_id, object_id).await;
    let cleanup = Cleanup::new(
        f.pool.clone(),
        f.store.identity().incarnation,
        s3.storage(MANAGED_BUCKET),
        s3.storage(RECOVERY_BUCKET),
    )
    .unwrap();
    (cleanup, permit, object_id)
}

async fn seed_object_and_attachment(
    f: &Fixture,
    ticket: &str,
    att_id: &str,
    object_id: Uuid,
    object_key: &str,
) {
    let size = SAMPLE_BYTES.len() as i64;
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,
             object_version,bucket,object_key,bucket_role,display_name,size,sha256,state,
             created_at,updated_at)
         VALUES ($1,$1,$2,$3,'attachment',1,1,$4,$5,'managed',$6||'.bin',$7,sha256($8::bytea),
                 'available',clock_timestamp(),clock_timestamp())",
    )
    .bind(object_id)
    .bind(PROJECT)
    .bind(ticket)
    .bind(MANAGED_BUCKET)
    .bind(object_key)
    .bind(att_id)
    .bind(size)
    .bind(SAMPLE_BYTES)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.attachments(project_id,id,revision,task_id,artifact_id,name,mode,
             availability,sha256,size,created_at)
         VALUES ($1,$2,1,$3,$2,$2||'.bin','managed','available',sha256($4::bytea),$5,clock_timestamp())",
    )
    .bind(PROJECT)
    .bind(att_id)
    .bind(ticket)
    .bind(SAMPLE_BYTES)
    .bind(size)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,
             project_id,ticket_id,active)
         VALUES ($1,'attachment',$2,'original',$3,$4,true)",
    )
    .bind(object_id)
    .bind(att_id)
    .bind(PROJECT)
    .bind(ticket)
    .execute(&f.pool)
    .await
    .unwrap();
}

async fn seed_verified_backup(f: &Fixture, s3: &MockS3, object_id: Uuid, order: i32) {
    let backup_id = format!("backup-{order}-{object_id}");
    let manifest_id = Uuid::new_v4();
    let manifest_bytes = b"{}";
    let backup_locator = format!("system/backups/{backup_id}/managed/{object_id}");
    s3.put(RECOVERY_BUCKET, &backup_locator, SAMPLE_BYTES.to_vec());
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,
             object_version,bucket,object_key,bucket_role,display_name,size,sha256,state,
             created_at,updated_at)
         VALUES ($1,$1,NULL,NULL,'backup_manifest',1,1,$2,$3,'operator_recovery','manifest.json',
                 $4,sha256($5::bytea),'available',clock_timestamp(),clock_timestamp())",
    )
    .bind(manifest_id)
    .bind(RECOVERY_BUCKET)
    .bind(format!("system/backups/{backup_id}/manifest/{backup_id}"))
    .bind(manifest_bytes.len() as i64)
    .bind(manifest_bytes.as_slice())
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.backup_generations(id,revision,state,created_at,completed_at,
             manifest_object,manifest_sha256,cleanup_proof_order,verified_at)
         VALUES ($1,1,'complete',clock_timestamp(),clock_timestamp(),$2,sha256($3::bytea),$4,
                 clock_timestamp())",
    )
    .bind(&backup_id)
    .bind(manifest_id)
    .bind(manifest_bytes.as_slice())
    .bind(i64::from(order))
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.backup_objects(backup_id,object_id,sha256,size,locator,verified_at)
         VALUES ($1,$2,sha256($3::bytea),$4,$5,clock_timestamp())",
    )
    .bind(&backup_id)
    .bind(object_id)
    .bind(SAMPLE_BYTES)
    .bind(SAMPLE_BYTES.len() as i64)
    .bind(&backup_locator)
    .execute(&f.pool)
    .await
    .unwrap();
}

async fn seed_cleanup_worker_job(
    f: &Fixture,
    ticket: &str,
    att_id: &str,
    object_id: Uuid,
) -> WorkerPermit {
    let job_id = format!("recheck-job-{object_id}");
    seed_job_and_item(f, &job_id, ticket, att_id, object_id).await;
    seed_worker_lease(f, &job_id).await
}

async fn seed_job_and_item(f: &Fixture, job_id: &str, ticket: &str, att_id: &str, object_id: Uuid) {
    let settings_rev: i64 =
        sqlx::query_scalar("SELECT settings_revision::bigint FROM checklist.projects WHERE id=$1")
            .bind(PROJECT)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let sha_hex: String = sqlx::query_scalar("SELECT encode(sha256($1::bytea),'hex')")
        .bind(SAMPLE_BYTES)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let size = SAMPLE_BYTES.len() as i64;
    let descriptor = json!({
        "object_id": object_id, "revision": 1, "size": size, "sha256": sha_hex,
        "kind": "attachment", "attachment_id": att_id, "attachment_revision": 1, "reason": null
    });
    let details = json!({
        "task_revision": 1, "settings_revision": settings_rev,
        "cleanup_policy_version": 2, "not_before": "2020-01-01T00:00:00Z"
    });
    let summary = json!({
        "pending_count": 1, "pending_bytes": size,
        "retained_count": 0, "retained_bytes": 0, "retained_reasons": {}
    });
    sqlx::query(
        "INSERT INTO checklist.storage_jobs(id,project_id,task_id,cause,revision,kind,state,
             created_at,updated_at,selected_bytes,retained_bytes,cleared_bytes,item_count,
             processed_count,details,summary)
         VALUES ($1,$2,$3,'done_evidence',1,'ticket_object_delete','queued',clock_timestamp(),
                 clock_timestamp(),$4,0,0,1,0,$5,$6)",
    )
    .bind(job_id)
    .bind(PROJECT)
    .bind(ticket)
    .bind(size)
    .bind(&details)
    .bind(&summary)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.storage_job_items(job_id,section,ordinal,object_id,state,size,sha256,descriptor)
         VALUES ($1,'originals',0,$2,'pending',$3,sha256($4::bytea),$5)",
    )
    .bind(job_id)
    .bind(object_id)
    .bind(size)
    .bind(SAMPLE_BYTES)
    .bind(&descriptor)
    .execute(&f.pool)
    .await
    .unwrap();
}

async fn seed_worker_lease(f: &Fixture, job_id: &str) -> WorkerPermit {
    let worker_id = Uuid::new_v4();
    let owner = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO checklist.worker_jobs(id,kind,dedupe_key,project_id,target_id,state,
             available_at,lease_until,lease_epoch,lease_owner)
         VALUES ($1,'retention_bytes',$2,$3,$2,'leased',clock_timestamp(),
                 clock_timestamp()+interval '5 minutes',1,$4)",
    )
    .bind(worker_id)
    .bind(job_id)
    .bind(PROJECT)
    .bind(owner)
    .execute(&f.pool)
    .await
    .unwrap();
    WorkerPermit {
        job_id: worker_id,
        owner,
        epoch: 1,
    }
}

pub(crate) async fn seed_detached_previews(f: &Fixture, count: usize, pad_bytes: usize) {
    let body = json!({"pad": "p".repeat(pad_bytes)}).to_string();
    let payload_id = insert_payload(f, body.as_bytes()).await;
    sqlx::query(
        "INSERT INTO checklist.cleanup_previews(project_id,id,preview_id,task_id,revision,
             task_revision,settings_revision,plan_fingerprint,created_at,historical,details,payload_id)
         SELECT $1,'bulk-prev-'||n,'bulk-tok-'||n,'foreign-holder',1,1,1,'fixture',
                clock_timestamp()-interval '40 hours',true,'{}',$2
         FROM generate_series(1,$3) n",
    )
    .bind(OTHER_PROJECT)
    .bind(payload_id)
    .bind(count as i32)
    .execute(&f.pool)
    .await
    .unwrap();
}

pub(crate) async fn seed_large_workflow(f: &Fixture, id: &str, token: &str) {
    let body = json!({"pad": "x".repeat(2_100_000), "ref": token}).to_string();
    let payload_id = insert_payload(f, body.as_bytes()).await;
    sqlx::query(
        "INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,state,details,payload_id)
         VALUES ($1,$2,'foreign-holder','source_capture',1,'historical','{}',$3)",
    )
    .bind(id)
    .bind(OTHER_PROJECT)
    .bind(payload_id)
    .execute(&f.pool)
    .await
    .unwrap();
}

pub(crate) async fn insert_payload(f: &Fixture, bytes: &[u8]) -> Uuid {
    let parts: Vec<&[u8]> = bytes.chunks(256 * 1024).collect();
    let id = Uuid::new_v4();
    let mut tx = f.pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.payloads(id,bytes,sha256,part_count)
         VALUES ($1,$2,sha256($3::bytea),$4)",
    )
    .bind(id)
    .bind(bytes.len() as i64)
    .bind(bytes)
    .bind(parts.len() as i32)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.payload_parts(payload_id,ordinal,data)
         SELECT $1,p.ordinal-1,p.data FROM unnest($2::bytea[]) WITH ORDINALITY AS p(data,ordinal)",
    )
    .bind(id)
    .bind(&parts)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    id
}
