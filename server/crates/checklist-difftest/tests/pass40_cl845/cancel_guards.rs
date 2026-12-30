//! Negative & positive regression tests for `cleanup_job_cancel`,
//! `lock_cleanup_job`, `job_get.sql`, `failed_cleanups.sql`, and
//! `retry_cleanup_job` `details.not_before` isolation (CL-845 f-1 & f-3).

use super::checks::read_agent_my_work;
use crate::suite_pass40_cl845::identity_fixture::{
    Fixture, Key, PROJECT, approve_bound_workspace, native_binding, sign_command,
};
use checklist_api::retention_records as api;
use checklist_domain::identity::{Audience, Permission};
use checklist_domain::retention_records::Method;
use checklist_store_admission::{Receipt, ReceiptBody, ReceiptOutcome, Terminal};
use checklist_store_identity::Credentials;
use checklist_store_runtime::{
    identity::Mutation,
    retention_records::{Retention, RetentionError},
};
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) async fn enroll_cleanup_worker(f: &Fixture) -> Credentials {
    let mut binding = native_binding();
    binding.conversation = "cl845-cleanup-worker".to_owned();
    binding.capabilities = [
        "cleanup_job_get",
        "cleanup_job_list",
        "cleanup_job_cancel",
        "cleanup_job_retry",
    ]
    .map(str::to_owned)
    .into();
    let key = Key::new();
    let approval = approve_bound_workspace(&binding, Permission::Write);
    let machine = f
        .enroll_approved_machine("cl845-machine", &key, approval)
        .await;
    f.agent(&key, &machine, &binding).await
}

pub(crate) async fn assert_done_evidence_cannot_cancel(
    f: &Fixture,
    service: &Retention,
    worker: &Credentials,
    done_job_id: &str,
) {
    let before = job_state_and_rev(f, done_job_id).await;
    assert_eq!(before.0, "queued");
    assert_refused_both(
        f,
        service,
        worker,
        Method::CleanupCancel,
        (done_job_id, before.1),
        "CONFLICT",
    )
    .await;
    assert_eq!(job_state_and_rev(f, done_job_id).await, before);
}

pub(crate) async fn assert_cancel_and_state_guards(
    f: &Fixture,
    service: &Retention,
    worker: &Credentials,
) {
    assert_media_round_delete_guards_and_retry(f, service, worker).await;
    assert_task_purge_cannot_cancel(f, service, worker).await;
    assert_archive_cleanup_cancel_and_re_cancel(f, service, worker).await;
}

async fn get_cleanup(service: &Retention, access: &str, job_id: &str) -> Result<Value, String> {
    api::read(
        service,
        access,
        PROJECT,
        Method::CleanupGet,
        &json!({"cleanup_job_id": job_id}),
    )
    .await
    .map_err(|err| err.code().to_owned())
}

async fn submit_worker(
    f: &Fixture,
    service: &Retention,
    worker: &Credentials,
    method: Method,
    args: &Value,
) -> Result<Receipt, RetentionError> {
    let adm = f
        .service
        .mint(&worker.access_token, Audience::Agent)
        .await
        .expect("mint worker admission");
    let cid = adm.command_id.to_string();
    let mutation = Mutation {
        command_id: &cid,
        admission: Some(adm.proof()),
        signature: None,
    };
    api::submit(
        service,
        &worker.access_token,
        PROJECT,
        method,
        args,
        mutation,
    )
    .await
}

async fn submit_owner(
    f: &Fixture,
    service: &Retention,
    method: Method,
    args: &Value,
) -> Result<Receipt, RetentionError> {
    let signed = sign_command(f, method.name(), Some(PROJECT), args).await;
    api::submit(
        service,
        &f.owner.access_token,
        PROJECT,
        method,
        args,
        signed.mutation(),
    )
    .await
}

fn unwrap_inline(receipt: Receipt) -> Value {
    match receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(body))) => body,
        other => panic!("expected inline terminal success, got {other:?}"),
    }
}

fn expect_refusal(result: Result<Receipt, RetentionError>) -> String {
    match result {
        Err(err) => err.code().to_owned(),
        Ok(Receipt {
            outcome: ReceiptOutcome::Terminal(Terminal::Failure { code, .. }),
            ..
        }) => code,
        Ok(other) => panic!("expected command refusal, got {other:?}"),
    }
}

async fn assert_refused_both(
    f: &Fixture,
    service: &Retention,
    worker: &Credentials,
    method: Method,
    (job_id, expected_revision): (&str, i64),
    expected_code: &str,
) {
    let args = json!({"cleanup_job_id": job_id, "expected_revision": expected_revision});
    assert_eq!(
        expect_refusal(submit_worker(f, service, worker, method, &args).await),
        expected_code
    );
    assert_eq!(
        expect_refusal(submit_owner(f, service, method, &args).await),
        expected_code
    );
}

async fn job_state_and_rev(f: &Fixture, job_id: &str) -> (String, i64) {
    sqlx::query_as("SELECT state, revision::bigint FROM checklist.storage_jobs WHERE id=$1")
        .bind(job_id)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}

async fn first_item_state(f: &Fixture, job_id: &str) -> String {
    sqlx::query_scalar("SELECT state FROM checklist.storage_job_items WHERE job_id=$1")
        .bind(job_id)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}

async fn seed_round_row(
    f: &Fixture,
    (round_id, round_state): (&str, &str),
    (job_id, job_state): (&str, &str),
    details: &Value,
) {
    sqlx::query(
        "INSERT INTO checklist.media_records(project_id,id,family,revision,state,details)
         VALUES ($1,$2,'media_round',1,$3,'{}')",
    )
    .bind(PROJECT)
    .bind(round_id)
    .bind(round_state)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.storage_jobs(id,project_id,media_round_id,cause,revision,kind,state,
             created_at,updated_at,selected_bytes,retained_bytes,cleared_bytes,item_count,
             processed_count,details)
         VALUES ($1,$2,$3,'media_round_delete',1,'media_round_delete',$4,
                 clock_timestamp(),clock_timestamp(),16,0,0,1,0,$5)",
    )
    .bind(job_id)
    .bind(PROJECT)
    .bind(round_id)
    .bind(job_state)
    .bind(details)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.storage_job_items(job_id,section,ordinal,state,size,sha256,descriptor)
         VALUES ($1,'files',0,'pending',16,sha256('round'::bytea),'{}')",
    )
    .bind(job_id)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.worker_jobs(id,kind,dedupe_key,project_id,target_id,state,
             attempt_count,last_error_code,available_at)
         VALUES ($1,'retention_bytes',$2,$3,$2,'failed',4,'OBJECT_EFFECT_UNPROVED',clock_timestamp())",
    )
    .bind(Uuid::new_v4())
    .bind(job_id)
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
}

async fn seed_ticket_job(
    f: &Fixture,
    (job_id, task_id): (&str, &str),
    (kind, cause): (&str, &str),
    details: &Value,
) {
    sqlx::query(
        "INSERT INTO checklist.storage_jobs(id,project_id,task_id,cause,revision,kind,state,
             created_at,updated_at,selected_bytes,retained_bytes,cleared_bytes,item_count,
             processed_count,details)
         VALUES ($1,$2,$3,$4,1,$5,'queued',
                 clock_timestamp(),clock_timestamp(),24,0,0,1,0,$6)",
    )
    .bind(job_id)
    .bind(PROJECT)
    .bind(task_id)
    .bind(cause)
    .bind(kind)
    .bind(details)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.storage_job_items(job_id,section,ordinal,state,size,sha256,descriptor)
         VALUES ($1,'originals',0,'pending',24,sha256($2::bytea),'{}')",
    )
    .bind(job_id)
    .bind(cause.as_bytes())
    .execute(&f.pool)
    .await
    .unwrap();
}

async fn assert_media_round_delete_guards_and_retry(
    f: &Fixture,
    service: &Retention,
    worker: &Credentials,
) {
    for (r_state, j_state) in [
        ("closed", "preparing"),
        ("deleting", "deleting"),
        ("tombstone", "retired"),
    ] {
        let rid = format!("round-guard-{j_state}");
        let jid = format!("job-guard-{j_state}");
        seed_round_row(f, (&rid, r_state), (&jid, j_state), &json!({"m": j_state})).await;
        assert_eq!(
            get_cleanup(service, &f.owner.access_token, &jid).await,
            Err("NOT_FOUND".to_owned())
        );
        for method in [Method::CleanupCancel, Method::CleanupRetry] {
            assert_refused_both(f, service, worker, method, (&jid, 1), "NOT_FOUND").await;
        }
        assert_eq!(job_state_and_rev(f, &jid).await, (j_state.to_owned(), 1));
    }

    let tomb_job = "job-guard-queued";
    let tomb_details = json!({"deleted": true, "cleanup_state": "queued"});
    seed_round_row(
        f,
        ("round-guard-queued", "tombstone"),
        (tomb_job, "queued"),
        &tomb_details,
    )
    .await;
    let view = read_agent_my_work(f).await;
    assert_eq!(view["counts"]["failed_cleanups"], 1, "{view}");
    assert_eq!(view["attention"][0]["cleanup_job_id"], tomb_job);
    assert_tombstoned_round_cancel_and_retry(f, service, worker, tomb_job, &tomb_details).await;
}

async fn assert_queued_cancel_refused(
    f: &Fixture,
    service: &Retention,
    worker: &Credentials,
    job_id: &str,
) {
    assert_refused_both(
        f,
        service,
        worker,
        Method::CleanupCancel,
        (job_id, 1),
        "CONFLICT",
    )
    .await;
    assert_eq!(job_state_and_rev(f, job_id).await, ("queued".to_owned(), 1));
    assert_eq!(first_item_state(f, job_id).await, "pending");
}

async fn assert_tombstoned_round_cancel_and_retry(
    f: &Fixture,
    service: &Retention,
    worker: &Credentials,
    job_id: &str,
    orig_details: &Value,
) {
    let got = get_cleanup(service, &worker.access_token, job_id)
        .await
        .expect("tombstoned round cleanup_job_get");
    assert_eq!(got["can_cancel_remaining"], false, "{got}");
    assert_eq!(got["can_retry"], true, "{got}");
    assert!(got["not_before"].is_null(), "{got}");
    assert_queued_cancel_refused(f, service, worker, job_id).await;

    let args = json!({"cleanup_job_id": job_id, "expected_revision": 1});
    let body = unwrap_inline(
        submit_owner(f, service, Method::CleanupRetry, &args)
            .await
            .expect("retry tombstoned media_round_delete"),
    );
    assert_eq!(body["state"], "queued", "{body}");
    assert_eq!(body["attempt_count"], 0, "{body}");
    assert_eq!(body["can_cancel_remaining"], false, "{body}");
    assert!(body["not_before"].is_null(), "f-3 regression: {body}");
    let stored: Value =
        sqlx::query_scalar("SELECT details::jsonb FROM checklist.storage_jobs WHERE id=$1")
            .bind(job_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(stored.get("not_before").is_none(), "f-3 leak: {stored}");
    assert_eq!(&stored, orig_details);
}

async fn assert_task_purge_cannot_cancel(f: &Fixture, service: &Retention, worker: &Credentials) {
    let (task_id, job_id) = ("purged-cl845", "job-purge-cl845");
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,title,archived,trashed,purged,
             purged_at,details)
         VALUES ($1,$2,'ID-846',2,'Purged ticket',true,true,true,clock_timestamp(),'{}')",
    )
    .bind(PROJECT)
    .bind(task_id)
    .execute(&f.pool)
    .await
    .unwrap();
    seed_ticket_job(
        f,
        (job_id, task_id),
        ("ticket_object_delete", "task_purge"),
        &json!({"cleanup_policy_version": 2}),
    )
    .await;
    let got = get_cleanup(service, &worker.access_token, job_id)
        .await
        .expect("worker cleanup_job_get on task_purge");
    assert_eq!(got["can_cancel_remaining"], false, "{got}");
    assert_queued_cancel_refused(f, service, worker, job_id).await;
}

async fn assert_archive_cleanup_cancel_and_re_cancel(
    f: &Fixture,
    service: &Retention,
    worker: &Credentials,
) {
    let job_id = "job-archive-cl845";
    seed_ticket_job(
        f,
        (job_id, "done-cl845"),
        ("archive_cleanup", "archive"),
        &json!({}),
    )
    .await;
    let got = get_cleanup(service, &worker.access_token, job_id)
        .await
        .expect("archive_cleanup get");
    assert_eq!(got["can_cancel_remaining"], true, "{got}");
    let args = json!({"cleanup_job_id": job_id, "expected_revision": 1});
    let body = unwrap_inline(
        submit_worker(f, service, worker, Method::CleanupCancel, &args)
            .await
            .expect("worker cancel on archive_cleanup"),
    );
    assert_eq!(body["state"], "canceled", "{body}");
    assert_eq!(body["can_cancel_remaining"], false, "{body}");
    assert_eq!(body["items"][0]["state"], "canceled", "{body}");
    assert_refused_both(
        f,
        service,
        worker,
        Method::CleanupCancel,
        (job_id, 2),
        "CONFLICT",
    )
    .await;
}
