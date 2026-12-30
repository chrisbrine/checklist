//! Visibility, retry, safe completion, and round-deletion recheck assertions
//! for Pass 40 (CL-845).

use super::s3::{MANAGED_BUCKET, TestS3};
use super::support::{ELIGIBLE_BYTES, SeededObjects};
use crate::suite_pass40_cl845::identity_fixture::{Fixture, PROJECT, sign_command};
use checklist_api::retention_records as api;
use checklist_domain::retention_records::Method;
use checklist_store_admission::{ReceiptBody, ReceiptOutcome, Terminal};
use checklist_store_agent_service::my_work::{MyWorkCaller, MyWorkQuery, read_my_work};
use checklist_store_media_decisions::recheck_round_item;
use checklist_store_runtime::retention_records::Retention;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

pub(crate) async fn assert_failed_state_and_files_intact(
    f: &Fixture,
    s3: &TestS3,
    seeded: &SeededObjects,
    job_id: &str,
) {
    let (w_state, attempts, err): (String, i32, Option<String>) = sqlx::query_as(
        "SELECT state, attempt_count, last_error_code FROM checklist.worker_jobs
         WHERE kind='retention_bytes' AND dedupe_key=$1",
    )
    .bind(job_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        (w_state.as_str(), attempts, err.as_deref()),
        ("failed", 4, Some("OBJECT_EFFECT_UNPROVED"))
    );
    let intents: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.object_removal_intents")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        intents, 0,
        "no removal intents may be admitted before fence"
    );
    assert!(s3.exists(MANAGED_BUCKET, &seeded.eligible_key));
    assert!(s3.exists(MANAGED_BUCKET, &seeded.shared_key));
}

pub(crate) async fn assert_cleanup_reads_report_failed(
    f: &Fixture,
    service: &Retention,
    ticket_id: &str,
    job_id: &str,
) {
    let list = api::read(
        service,
        &f.owner.access_token,
        PROJECT,
        Method::CleanupList,
        &json!({"task_id": ticket_id}),
    )
    .await
    .expect("cleanup_job_list");
    assert_eq!(list["total_count"], 1, "{list}");
    let listed = &list["cleanup_jobs"][0];
    assert_eq!(listed["id"], job_id);
    assert_eq!(listed["state"], "failed");
    assert_eq!(listed["last_error_code"], "OBJECT_EFFECT_UNPROVED");
    assert_eq!(listed["attempt_count"], 4);
    assert_eq!(listed["can_retry"], true);
    assert_eq!(listed["next_step"]["tool"], "cleanup_job_retry");

    let got = api::read(
        service,
        &f.owner.access_token,
        PROJECT,
        Method::CleanupGet,
        &json!({"cleanup_job_id": job_id}),
    )
    .await
    .expect("cleanup_job_get");
    assert_eq!(got["state"], "failed", "{got}");
    assert_eq!(got["worker_state"], "failed");
    assert_eq!(got["cause"], "done_evidence");
    assert_eq!(got["can_cancel_remaining"], false);
    assert_eq!(got["next_step"]["arguments"]["expected_revision"], 1);
}

pub(crate) async fn read_agent_my_work(f: &Fixture) -> Value {
    let mut tx = f.pool.begin().await.unwrap();
    let grants = [(PROJECT.to_owned(), 1_i64)];
    let caller = MyWorkCaller {
        session_id: "session-cl845",
        generation: 1,
        authority_epoch: 1,
        identity: f.store.identity(),
        projects: &grants,
    };
    let args = json!({"project_id": PROJECT});
    let query = MyWorkQuery::from_args(&args).unwrap();
    let view = read_my_work(&mut tx, caller, query, &[9u8; 32])
        .await
        .expect("read_my_work");
    tx.commit().await.unwrap();
    view
}

pub(crate) async fn assert_my_work_surfaces_failed_cleanup(f: &Fixture, job_id: &str) {
    let view = read_agent_my_work(f).await;
    assert_eq!(view["counts"]["failed_cleanups"], 1, "{view}");
    let rec = &view["recommended_next_step"];
    assert_eq!(
        (
            &rec["kind"],
            &rec["cleanup_job_id"],
            &rec["next_read"]["tool"],
            &rec["action_template"]["tool"],
        ),
        (
            &json!("failed_cleanup"),
            &json!(job_id),
            &json!("cleanup_job_get"),
            &json!("cleanup_job_retry"),
        )
    );
    let attn = &view["attention"][0];
    assert_eq!(
        (&attn["last_error_code"], &attn["attempt_count"]),
        (&json!("OBJECT_EFFECT_UNPROVED"), &json!(4))
    );
    assert_owner_only_failed_cleanup(f).await;
}

async fn assert_owner_only_failed_cleanup(f: &Fixture) {
    // Also verify owner_only projects keep the failure visible without suggesting unauthorized tools.
    sqlx::query("UPDATE checklist.projects SET agent_rule_changes='owner_only' WHERE id=$1")
        .bind(PROJECT)
        .execute(&f.pool)
        .await
        .unwrap();
    let owner_view = read_agent_my_work(f).await;
    let rec = &owner_view["recommended_next_step"];
    assert_eq!(owner_view["counts"]["failed_cleanups"], 1, "{owner_view}");
    assert_eq!(rec["next_read"]["tool"], "task_context");
    assert!(rec["action_template"].is_null());
    assert_eq!(rec["judgment_needed"]["owner_or_agent"], "owner");
    sqlx::query("UPDATE checklist.projects SET agent_rule_changes='allowed' WHERE id=$1")
        .bind(PROJECT)
        .execute(&f.pool)
        .await
        .unwrap();
}

pub(crate) async fn retry_via_command_and_verify_reset(
    f: &Fixture,
    service: &Retention,
    job_id: &str,
) {
    let args = json!({"cleanup_job_id": job_id, "expected_revision": 1});
    let signed = sign_command(f, Method::CleanupRetry.name(), Some(PROJECT), &args).await;
    let receipt = api::submit(
        service,
        &f.owner.access_token,
        PROJECT,
        Method::CleanupRetry,
        &args,
        signed.mutation(),
    )
    .await
    .expect("cleanup_job_retry submit");
    let body = match receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(body))) => body,
        other => panic!("expected retry success, got {other:?}"),
    };
    assert_eq!(body["state"], "queued", "{body}");
    assert_eq!(body["revision"], 2, "{body}");
    assert_eq!(body["attempt_count"], 0, "{body}");
    assert!(body["last_error_code"].is_null(), "{body}");

    let dup_args = json!({"cleanup_job_id": job_id, "expected_revision": 2});
    let dup_signed = sign_command(f, Method::CleanupRetry.name(), Some(PROJECT), &dup_args).await;
    let dup_receipt = api::submit(
        service,
        &f.owner.access_token,
        PROJECT,
        Method::CleanupRetry,
        &dup_args,
        dup_signed.mutation(),
    )
    .await
    .expect("duplicate retry submit");
    match dup_receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Failure { code, .. }) => {
            assert_eq!(code, "CLEANUP_RETRY_REFUSED");
        }
        other => panic!("expected CLEANUP_RETRY_REFUSED, got {other:?}"),
    }
}

pub(crate) async fn assert_completed_safely_and_cleared_from_my_work(
    f: &Fixture,
    s3: &TestS3,
    seeded: &SeededObjects,
    job_id: &str,
) {
    let (j_state, cleared): (String, i64) = sqlx::query_as(
        "SELECT state, cleared_bytes::bigint FROM checklist.storage_jobs WHERE id=$1",
    )
    .bind(job_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(j_state, "completed");
    assert_eq!(cleared, ELIGIBLE_BYTES.len() as i64);

    let (e_state, trash_key): (String, Option<String>) =
        sqlx::query_as("SELECT state, trash_key FROM checklist.objects WHERE id=$1")
            .bind(seeded.eligible_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(e_state, "trashed");
    assert!(!s3.exists(MANAGED_BUCKET, &seeded.eligible_key));
    assert!(s3.exists(MANAGED_BUCKET, trash_key.as_deref().unwrap()));

    let s_state: String = sqlx::query_scalar("SELECT state FROM checklist.objects WHERE id=$1")
        .bind(seeded.shared_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(s_state, "available");
    assert!(s3.exists(MANAGED_BUCKET, &seeded.shared_key));

    let view = read_agent_my_work(f).await;
    assert_eq!(view["counts"]["failed_cleanups"], 0, "{view}");
}

async fn seed_round_delete_job(f: &Fixture, round_id: &str, receipt_id: &str) -> Uuid {
    let obj_id = Uuid::new_v4();
    let bytes = b"cl845-round-file";
    let key = format!("projects/{PROJECT}/media/{obj_id}/v1/round.bin");
    sqlx::query(
        "INSERT INTO checklist.media_records(project_id,id,family,revision,state,details)
         VALUES ($1,$2,'media_round',1,'tombstone','{}')",
    )
    .bind(PROJECT)
    .bind(round_id)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,
             object_version,bucket,object_key,bucket_role,display_name,size,sha256,state,
             created_at,updated_at)
         VALUES ($1,$1,$2,NULL,'media_item',1,1,$3,$4,'managed','round.bin',$5,
                 sha256($6::bytea),'available',clock_timestamp(),clock_timestamp())",
    )
    .bind(obj_id)
    .bind(PROJECT)
    .bind(MANAGED_BUCKET)
    .bind(&key)
    .bind(bytes.len() as i64)
    .bind(bytes.as_slice())
    .execute(&f.pool)
    .await
    .unwrap();
    insert_round_storage_job(f, round_id, receipt_id, obj_id, bytes).await;
    obj_id
}

async fn insert_round_storage_job(
    f: &Fixture,
    round_id: &str,
    receipt_id: &str,
    obj_id: Uuid,
    bytes: &[u8],
) {
    let sha: String = sqlx::query_scalar("SELECT encode(sha256($1::bytea),'hex')")
        .bind(bytes)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let desc = json!({
        "object_id": obj_id, "revision": 1, "size": bytes.len(), "sha256": sha,
        "kind": "media_item", "attachment_id": null, "attachment_revision": null, "reason": null
    });
    sqlx::query(
        "INSERT INTO checklist.storage_jobs(id,project_id,media_round_id,cause,revision,kind,state,
             created_at,updated_at,selected_bytes,retained_bytes,cleared_bytes,item_count,processed_count)
         VALUES ($1,$2,$3,'media_round_delete',1,'media_round_delete','queued',
                 clock_timestamp(),clock_timestamp(),$4,0,0,1,0)",
    )
    .bind(receipt_id)
    .bind(PROJECT)
    .bind(round_id)
    .bind(bytes.len() as i64)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.storage_job_items(job_id,section,ordinal,object_id,state,size,sha256,descriptor)
         VALUES ($1,'files',0,$2,'pending',$3,sha256($4::bytea),$5)",
    )
    .bind(receipt_id)
    .bind(obj_id)
    .bind(bytes.len() as i64)
    .bind(bytes)
    .bind(&desc)
    .execute(&f.pool)
    .await
    .unwrap();
}

pub(crate) async fn assert_round_recheck_succeeds_under_recovery_role(
    f: &Fixture,
    rec_pool: &PgPool,
) {
    let receipt_id = "round-job-cl845";
    let obj_id = seed_round_delete_job(f, "round-cl845", receipt_id).await;
    let mut tx = rec_pool.begin().await.unwrap();
    let target = recheck_round_item(&mut tx, PROJECT, receipt_id, obj_id, None)
        .await
        .expect("recheck_round_item must succeed under repaired recovery role");
    assert_eq!(target.object_id, obj_id);
    tx.rollback().await.unwrap();
}
