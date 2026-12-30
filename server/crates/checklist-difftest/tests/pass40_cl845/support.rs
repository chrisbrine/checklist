//! Done-ticket/backup seeding and worker attempt drivers for Pass 40 (CL-845).

use super::s3::{MANAGED_BUCKET, RECOVERY_BUCKET, TestS3};
use crate::suite_pass40_cl845::identity_fixture::{Fixture, OTHER_PROJECT, PROJECT};
use checklist_domain::retention_records::ClosedPolicy;
use checklist_object_recovery::cleanup::{Cleanup, Error as CleanupError, Step, WorkerPermit};
use checklist_store_admission::{
    AdmissionStore,
    proof::AdmissionKey,
    queues::{FailureDisposition, Lease, WorkerLane},
};
use checklist_store_retention::retention_records::save_closed_policy;
use checklist_store_runtime::{
    Store, production::recheck_retention_object, retention_records as store,
};
use sqlx::PgPool;
use std::sync::Arc;
use uuid::Uuid;

pub(crate) const ELIGIBLE_BYTES: &[u8] = b"cl845-eligible-done-evidence-object";
pub(crate) const SHARED_BYTES: &[u8] = b"cl845-shared-still-needed-object";

pub(crate) struct SeededObjects {
    pub(crate) ticket_id: String,
    pub(crate) eligible_id: Uuid,
    pub(crate) eligible_key: String,
    pub(crate) shared_id: Uuid,
    pub(crate) shared_key: String,
}

pub(crate) async fn init_fixture() -> Fixture {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    sqlx::query("UPDATE checklist.projects SET agent_rule_changes='allowed' WHERE id=$1")
        .bind(PROJECT)
        .execute(&f.pool)
        .await
        .unwrap();
    for project in [PROJECT, OTHER_PROJECT] {
        sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES ($1)")
            .bind(project)
            .execute(&f.pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO checklist.epics(project_id,id,key,revision,name)
             VALUES ($1,'epic-cl845','EP-1',1,'CL-845 fixture')",
        )
        .bind(project)
        .execute(&f.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.statuses(project_id,id,name,category,revision,sort_order)
             VALUES ($1,'open','Open','queued',1,1),($1,'done','Done','done',1,2)",
        )
        .bind(project)
        .execute(&f.pool)
        .await
        .unwrap();
    }
    let mut tx = f.pool.begin().await.unwrap();
    save_closed_policy(&mut tx, PROJECT, ClosedPolicy::default())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    f
}

pub(crate) async fn seed_done_ticket_with_shared_and_eligible(
    f: &Fixture,
    s3: &TestS3,
) -> SeededObjects {
    let ticket_id = "done-cl845".to_owned();
    seed_tickets(&f.pool, &ticket_id).await;
    let (eligible_id, shared_id) = (Uuid::new_v4(), Uuid::new_v4());
    let eligible_key =
        format!("projects/{PROJECT}/tickets/{ticket_id}/attachment/{eligible_id}/v1/eligible.bin");
    let shared_key =
        format!("projects/{PROJECT}/tickets/{ticket_id}/attachment/{shared_id}/v1/shared.bin");
    seed_object(
        f,
        s3,
        (&ticket_id, "att-eligible", eligible_id, &eligible_key),
        ELIGIBLE_BYTES,
    )
    .await;
    seed_object(
        f,
        s3,
        (&ticket_id, "att-shared", shared_id, &shared_key),
        SHARED_BYTES,
    )
    .await;
    seed_verified_backups(
        f,
        s3,
        &[(eligible_id, ELIGIBLE_BYTES), (shared_id, SHARED_BYTES)],
    )
    .await;
    sqlx::query(
        "INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,state,details)
         VALUES ('wf-shared-ref',$1,'open-holder','source_capture',1,'completed',
                 jsonb_build_object('pinned_object',$2::text))",
    )
    .bind(OTHER_PROJECT)
    .bind(shared_id.to_string())
    .execute(&f.pool)
    .await
    .unwrap();
    SeededObjects {
        ticket_id,
        eligible_id,
        eligible_key,
        shared_id,
        shared_key,
    }
}

async fn seed_tickets(pool: &PgPool, ticket_id: &str) {
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,
             created_at,updated_at,closed_at,close_activity_at)
         VALUES ($1,$2,'ID-845',1,'epic-cl845','done','Done ticket with stuck cleanup','ready',
                 clock_timestamp(),clock_timestamp(),clock_timestamp(),clock_timestamp()),
                ($3,'open-holder','OP-1',1,'epic-cl845','open','Open holder','ready',
                 clock_timestamp(),clock_timestamp(),NULL,NULL)",
    )
    .bind(PROJECT)
    .bind(ticket_id)
    .bind(OTHER_PROJECT)
    .execute(pool)
    .await
    .unwrap();
}

async fn seed_object(
    f: &Fixture,
    s3: &TestS3,
    (ticket, att_id, object_id, key): (&str, &str, Uuid, &str),
    bytes: &[u8],
) {
    s3.put(MANAGED_BUCKET, key, bytes.to_vec());
    let size = bytes.len() as i64;
    let display = format!("{att_id}.bin");
    sqlx::query(
        "WITH ins_obj AS (
            INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,
                object_version,bucket,object_key,bucket_role,display_name,size,sha256,state,
                created_at,updated_at)
            VALUES ($1,$1,$2,$3,'attachment',1,1,$4,$5,'managed',$6,$7,sha256($8::bytea),
                'available',clock_timestamp(),clock_timestamp())
            RETURNING id
         ), ins_att AS (
            INSERT INTO checklist.attachments(project_id,id,revision,task_id,artifact_id,name,mode,
                availability,sha256,size,created_at)
            VALUES ($2,$9,1,$3,$9,$6,'managed','available',sha256($8::bytea),$7,clock_timestamp())
         )
         INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,
             project_id,ticket_id,active)
         SELECT id,'attachment',$9,'original',$2,$3,true FROM ins_obj",
    )
    .bind(object_id)
    .bind(PROJECT)
    .bind(ticket)
    .bind(MANAGED_BUCKET)
    .bind(key)
    .bind(&display)
    .bind(size)
    .bind(bytes)
    .bind(att_id)
    .execute(&f.pool)
    .await
    .unwrap();
}

async fn seed_verified_backups(f: &Fixture, s3: &TestS3, entries: &[(Uuid, &[u8])]) {
    let backup_id = "backup-cl845";
    let manifest_id = Uuid::new_v4();
    let manifest = b"{}";
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,
             object_version,bucket,object_key,bucket_role,display_name,size,sha256,state,
             created_at,updated_at)
         VALUES ($1,$1,NULL,NULL,'backup_manifest',1,1,$2,$3,'operator_recovery','manifest.json',
                 $4,sha256($5::bytea),'available',clock_timestamp(),clock_timestamp())",
    )
    .bind(manifest_id)
    .bind(RECOVERY_BUCKET)
    .bind("system/backups/backup-cl845/manifest/backup-cl845")
    .bind(manifest.len() as i64)
    .bind(manifest.as_slice())
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.backup_generations(id,revision,state,created_at,completed_at,
             manifest_object,manifest_sha256,cleanup_proof_order,verified_at)
         VALUES ($1,1,'complete',clock_timestamp(),clock_timestamp(),$2,sha256($3::bytea),1,clock_timestamp())",
    )
    .bind(backup_id)
    .bind(manifest_id)
    .bind(manifest.as_slice())
    .execute(&f.pool)
    .await
    .unwrap();
    for &(object_id, bytes) in entries {
        let loc = format!("system/backups/{backup_id}/managed/{object_id}");
        s3.put(RECOVERY_BUCKET, &loc, bytes.to_vec());
        sqlx::query(
            "INSERT INTO checklist.backup_objects(backup_id,object_id,sha256,size,locator,verified_at)
             VALUES ($1,$2,sha256($3::bytea),$4,$5,clock_timestamp())",
        )
        .bind(backup_id)
        .bind(object_id)
        .bind(bytes)
        .bind(bytes.len() as i64)
        .bind(&loc)
        .execute(&f.pool)
        .await
        .unwrap();
    }
}

fn recovery_runtime(f: &Fixture, rec_pool: &PgPool, s3: &TestS3) -> (AdmissionStore, Cleanup) {
    let rec_store = Store::for_verified_primary(
        rec_pool.clone(),
        f.store.identity(),
        AdmissionKey::new(&[53; 32]),
    );
    let admission =
        AdmissionStore::new(rec_store.primary(), Arc::new(AdmissionKey::new(&[53; 32])));
    let cleanup = Cleanup::new(
        rec_pool.clone(),
        f.store.identity().incarnation,
        s3.storage(MANAGED_BUCKET),
        s3.storage(RECOVERY_BUCKET),
    )
    .unwrap();
    (admission, cleanup)
}

async fn claim_retention_job(
    admission: &AdmissionStore,
    pool: &PgPool,
    job_id: &str,
    label: &str,
) -> (Lease, WorkerPermit) {
    let lane = WorkerLane {
        kind: "retention_bytes",
        machine_id: None,
        owner: Uuid::new_v4(),
    };
    make_ready_now(pool, job_id).await;
    let lease = admission
        .claim_jobs(&lane, 1)
        .await
        .expect(label)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("expected claimable retention_bytes job ({label})"));
    let permit = WorkerPermit {
        job_id: lease.id(),
        owner: lease.owner(),
        epoch: lease.epoch(),
    };
    (lease, permit)
}

pub(crate) async fn exhaust_worker_attempts(
    f: &Fixture,
    rec_pool: &PgPool,
    s3: &TestS3,
    job_id: &str,
) {
    let (admission, cleanup) = recovery_runtime(f, rec_pool, s3);
    for attempt in 1..=4 {
        let label = format!("attempt {attempt}");
        let (lease, permit) = claim_retention_job(&admission, &f.pool, job_id, &label).await;
        let err = cleanup
            .step_exact(permit, recheck_retention_object)
            .await
            .expect_err("must fail with OBJECT_EFFECT_UNPROVED without project_work_fences grant");
        assert!(
            matches!(err, CleanupError::Unproved),
            "attempt {attempt}: {err:?}"
        );
        admission
            .fail_job(&lease, err.code(), FailureDisposition::SafeRetry)
            .await
            .unwrap();
    }
}

pub(crate) async fn run_worker_to_completion(
    f: &Fixture,
    rec_pool: &PgPool,
    s3: &TestS3,
    job_id: &str,
) {
    let (admission, cleanup) = recovery_runtime(f, rec_pool, s3);
    let (lease, permit) = claim_retention_job(&admission, &f.pool, job_id, "retried job").await;
    for _ in 0..8 {
        match cleanup
            .step_exact(permit, recheck_retention_object)
            .await
            .expect("repaired recovery role must step cleanly")
        {
            Step::Finished => {
                admission.complete_job(&lease).await.unwrap();
                let _ = store::due_tickets(&f.store, PROJECT, None).await.unwrap();
                return;
            }
            Step::Admitted | Step::Recorded => (),
        }
    }
    panic!("cleanup job did not finish within 8 steps");
}

async fn make_ready_now(pool: &PgPool, job_id: &str) {
    sqlx::query(
        "UPDATE checklist.worker_jobs SET available_at=clock_timestamp()-interval '1 second'
         WHERE kind='retention_bytes' AND dedupe_key=$1 AND state='ready'",
    )
    .bind(job_id)
    .execute(pool)
    .await
    .unwrap();
}
