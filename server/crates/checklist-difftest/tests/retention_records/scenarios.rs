use super::identity_fixture::{
    Fixture, OTHER_PROJECT, OWNER_ID, OWNER_PRINCIPAL, PROJECT, sign_command,
};
use checklist_api::retention_records as api;
use checklist_domain::{
    identity::Audience,
    retention_records::{ClosedPolicy, Method},
};
use checklist_store_admission::queues::{Lease, WorkerLane};
use checklist_store_admission::{
    Access, Authorize, Caller, Command, CommandDigest, CommandOutcome, IssuerKind, OperationRun,
    OperationState, Receipt, ReceiptBody, ReceiptOutcome, RemovalScope, Scope, Terminal,
    TransactionWork,
};
use checklist_store_core::Error;
use checklist_store_runtime::retention_records as store;
use checklist_store_runtime::retention_records::Retention;
use serde_json::{Value, json};
use sqlx::PgConnection;
use tokio::sync::{Mutex, MutexGuard};
use uuid::Uuid;

#[path = "reviewed_purge.rs"]
mod reviewed_purge;
use reviewed_purge::{paired_preview_graph, purge};
#[path = "archive.rs"]
mod archive;
use archive::{archive, archive_admission_ready, archive_original};
#[path = "closed_policy.rs"]
mod closed_policy;
use closed_policy::{closed, done_and_routine_retention};
#[path = "archive_regression.rs"]
mod archive_regression;
use archive_regression::{archive_preview, confirm_archive};
#[path = "preview_references.rs"]
mod preview_references;
#[path = "purge_admission.rs"]
mod purge_admission;
use preview_references::{foreign_preview_ticket, insert_other_preview};
#[path = "detached_preview.rs"]
mod detached_preview;
#[path = "retained_previews.rs"]
mod retained_previews;
#[path = "writer_order.rs"]
mod writer_order;
use writer_order::{wait_for_blocked_query, while_unrelated_commits};

// Serialize disposable fixtures in this gate.
static RETENTION_GATE: Mutex<()> = Mutex::const_new(());

// Only synthetic background-operation methods use this fixture policy.
// Real purge and archive admission below use signed owner challenges.
struct Runner;

impl Authorize for Runner {
    async fn authorize(
        &self,
        _: &mut PgConnection,
        caller: Caller<'_>,
        _: Scope<'_>,
        _: Access<'_>,
    ) -> Result<(), Error> {
        assert_eq!(caller.principal(), OWNER_PRINCIPAL);
        Ok(())
    }
}

fn caller() -> Caller<'static> {
    Caller::Issuer {
        principal: OWNER_PRINCIPAL,
        id: OWNER_ID,
        kind: IssuerKind::OwnerDevice,
        generation: 1,
        authority_epoch: 1,
    }
}

fn scope(project: &str) -> Scope<'_> {
    Scope::Project {
        id: project,
        grant_generation: 1,
    }
}

fn queued(receipt: Receipt) -> Uuid {
    let ReceiptOutcome::Operation(op) = receipt.outcome else {
        panic!("expected queued operation, got {:?}", receipt.outcome)
    };
    assert_eq!(op.state, OperationState::Queued);
    op.id
}

#[track_caller]
fn success(outcome: ReceiptOutcome) -> Value {
    let body = match outcome {
        ReceiptOutcome::Terminal(Terminal::Success(body)) => body,
        ReceiptOutcome::Operation(op) => match op.state {
            OperationState::Succeeded(body) => body,
            other => panic!("unexpected operation state {other:?}"),
        },
        other => panic!("unexpected outcome {other:?}"),
    };
    let ReceiptBody::Inline(data) = body else {
        panic!("expected inline fixture reply")
    };
    data
}

#[track_caller]
fn failure(outcome: ReceiptOutcome) -> String {
    match outcome {
        ReceiptOutcome::Operation(op) => match op.state {
            OperationState::Failed(Terminal::Failure { code, .. }) => code,
            other => panic!("unexpected operation state {other:?}"),
        },
        ReceiptOutcome::Terminal(Terminal::Failure { code, .. }) => code,
        other => panic!("unexpected outcome {other:?}"),
    }
}

async fn command(f: &Fixture, service: &Retention, method: Method, args: Value) -> ReceiptOutcome {
    command_with_finish_policy(f, service, method, args, &Runner).await
}

async fn command_with_finish_policy(
    f: &Fixture,
    service: &Retention,
    method: Method,
    args: Value,
    finish_policy: &impl Authorize,
) -> ReceiptOutcome {
    let signed = sign_command(f, method.name(), Some(PROJECT), &args).await;
    let first = api::submit(
        service,
        &f.owner.access_token,
        PROJECT,
        method,
        &args,
        signed.mutation(),
    )
    .await
    .unwrap();
    if !method.queued() {
        return first.outcome;
    }
    let operation = queued(first);
    let (lease, run) = start(f, PROJECT, operation).await;
    service
        .finish_queued(
            method,
            (caller(), scope(PROJECT)),
            &run,
            &lease,
            finish_policy,
        )
        .await
        .unwrap_or_else(|error| panic!("{} operation finish: {error:?}", method.name()));
    f.service
        .owner_receipt(
            &f.owner.access_token,
            Some(PROJECT),
            signed.mutation().command_id,
        )
        .await
        .unwrap()
        .outcome
}

async fn start(f: &Fixture, project: &str, id: Uuid) -> (Lease, OperationRun) {
    let lane = WorkerLane {
        kind: "operation",
        machine_id: None,
        owner: Uuid::new_v4(),
    };
    let mut leases = f.store.claim_jobs(&lane, 1).await.unwrap();
    let lease = leases.pop().unwrap();
    assert_eq!(lease.target_id, id.to_string());
    let run = f
        .store
        .start_operation(caller(), scope(project), id, &lease, &Runner)
        .await
        .unwrap();
    (lease, run)
}

async fn background(
    f: &Fixture,
    project: &str,
    removal_scope: RemovalScope,
) -> (Uuid, Lease, OperationRun) {
    background_with(
        f,
        project,
        removal_scope,
        "media_intake_preview",
        json!({"fixture":true}),
    )
    .await
}

async fn background_with(
    f: &Fixture,
    project: &str,
    removal_scope: RemovalScope,
    method: &str,
    intent: Value,
) -> (Uuid, Lease, OperationRun) {
    let proof = f
        .service
        .mint(&f.owner.access_token, Audience::Owner)
        .await
        .unwrap();
    let wire_id = proof.command_id.to_string();
    let cmd = Command {
        caller: caller(),
        scope: scope(project),
        method,
        wire_id: &wire_id,
        proof: Some(proof.proof()),
        digest: CommandDigest::from_normalized(method, Some(project), &intent).unwrap(),
        legacy_digest: None,
        removal_scope,
        removes_content: false,
    };
    let first = f
        .store
        .submit(&cmd, &Runner, async |_| {
            Ok(TransactionWork::new(CommandOutcome::Queue {
                intent: ReceiptBody::Inline(intent.clone()),
            }))
        })
        .await
        .unwrap();
    let id = queued(first);
    let (lease, run) = start(f, project, id).await;
    (id, lease, run)
}

async fn seed(f: &Fixture) {
    f.store.prepare_event_window().await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO checklist.project_work_fences(project_id) SELECT id FROM checklist.projects;
         INSERT INTO checklist.epics(project_id,id,key,revision,name) SELECT id,'epic','EP-1',1,'Fixture' FROM checklist.projects;
         INSERT INTO checklist.statuses(project_id,id,name,category,revision,sort_order)
             SELECT p.id,v.id,v.id,v.category,1,v.pos
             FROM checklist.projects p CROSS JOIN (VALUES ('open','queued',1),('done','done',2),('canceled','canceled',3))
                 v(id,category,pos);"
    ).execute(&f.pool).await.unwrap();
}

async fn ticket(f: &Fixture, id: &str, n: i32, status: &str, trashed: bool, age: i32) {
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,archived,trashed,
             created_at,updated_at,closed_at,close_activity_at)
         VALUES ($1,$2,'RT-'||$3::int,1,'epic',$4,'Synthetic ticket','ready',$5,$5,
               clock_timestamp()-$6*interval '24 hours',clock_timestamp()-$6*interval '24 hours',
               CASE WHEN $4<>'open' THEN clock_timestamp()-$6*interval '24 hours' END,
               CASE WHEN $4<>'open' THEN clock_timestamp()-$6*interval '24 hours' END)",
    ).bind(PROJECT).bind(id).bind(n).bind(status).bind(trashed).bind(age).execute(&f.pool).await.unwrap();
}

async fn note(f: &Fixture, id: &str, task: &str) {
    sqlx::query(
        "INSERT INTO checklist.messages(project_id,id,revision,task_id,author,author_kind,origin,kind,
             effective_audience,body,created_at)
         VALUES ($1,$2,1,$3,'fixture','system','historical','note','all','fixture note',clock_timestamp())",
    ).bind(PROJECT).bind(id).bind(task).execute(&f.pool).await.unwrap();
}

async fn scalar(f: &Fixture, sql: &'static str) -> bool {
    sqlx::query_scalar(sql).fetch_one(&f.pool).await.unwrap()
}

async fn payload(f: &Fixture, text: &str) -> Uuid {
    let key = Uuid::new_v4();
    let data = text.as_bytes();
    let parts: Vec<&[u8]> = data.chunks(256 * 1024).collect();
    let mut tx = f.pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.payloads(id,bytes,sha256,part_count) VALUES($1,$2,sha256($3),$4)",
    )
    .bind(key)
    .bind(data.len() as i64)
    .bind(data)
    .bind(parts.len() as i32)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.payload_parts(payload_id,ordinal,data)
        SELECT $1,part.ordinality-1,part.data FROM unnest($2::bytea[]) WITH ORDINALITY part(data,ordinality)")
        .bind(key).bind(parts).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    key
}

async fn background_receipt(
    f: &Fixture,
    project: &str,
    scope_kind: RemovalScope,
    terminal: Terminal,
) -> Uuid {
    let (id, lease, run) = background(f, project, scope_kind).await;
    f.store
        .finish_operation(
            (caller(), scope(project)),
            &run,
            &lease,
            &Runner,
            async |_| Ok(TransactionWork::new(terminal)),
        )
        .await
        .unwrap();
    id
}

pub(crate) async fn run() -> Value {
    let _serial = RETENTION_GATE.lock().await;
    let f = Fixture::new().await;
    seed(&f).await;
    let service = Retention::new(f.store.clone(), f.service.clone(), &[51; 32]);
    let purge = purge(&f, &service).await;
    let closed = closed(&f).await;
    let archive = archive(&f, &service).await;
    done_and_routine_retention(&f, &service).await;
    let preview_graph = paired_preview_graph(&f, &service).await;
    json!({"purge":purge,"archive":archive,"closed":closed,"preview_graph":preview_graph})
}

async fn regression_fixture() -> (MutexGuard<'static, ()>, Fixture, Retention) {
    let serial = RETENTION_GATE.lock().await;
    let f = Fixture::new().await;
    seed(&f).await;
    let service = Retention::new(f.store.clone(), f.service.clone(), &[51; 32]);
    (serial, f, service)
}

async fn purge_preview(f: &Fixture, service: &Retention) -> ReceiptOutcome {
    command(
        f,
        service,
        Method::PurgePreview,
        json!({"task_id":"regression-purge","expected_revision":1}),
    )
    .await
}

async fn confirm_purge(f: &Fixture, service: &Retention, preview: &Value) -> ReceiptOutcome {
    command(
        f,
        service,
        Method::Purge,
        json!({
            "task_id":"regression-purge","expected_revision":1,"preview_digest":preview["digest"],
        }),
    )
    .await
}

#[tokio::test]
async fn closed_ticket_with_unknown_change_time_is_kept() {
    archive_regression::closed_ticket_with_unknown_change_time_is_kept().await;
}

#[tokio::test]
async fn archive_preview_and_cleanup_succeed_after_an_unrelated_commit() {
    archive_regression::archive_preview_and_cleanup_succeed_after_an_unrelated_commit().await;
}

#[tokio::test]
async fn archive_preview_and_admission_use_the_active_attachment() {
    archive_regression::archive_preview_and_admission_use_the_active_attachment().await;
}

#[tokio::test]
async fn unknown_delivery_blocks_purge_with_or_without_attempt_evidence() {
    purge_admission::unknown_delivery_blocks_purge_with_or_without_attempt_evidence().await;
}

#[tokio::test]
async fn current_archive_preview_remains_usable_after_thirty_minutes() {
    purge_admission::current_archive_preview_remains_usable_after_thirty_minutes().await;
}

#[tokio::test]
async fn stale_and_day_old_native_previews_remain_unusable() {
    purge_admission::stale_and_day_old_native_previews_remain_unusable().await;
}

#[tokio::test]
async fn purge_review_covers_cleanup_preview_content_and_shared_references() {
    purge_admission::purge_review_covers_cleanup_preview_content_and_shared_references().await;
}

#[tokio::test]
async fn purge_keeps_previews_referenced_by_another_tickets_preview() {
    preview_references::purge_keeps_previews_referenced_by_another_tickets_preview().await;
}

#[tokio::test]
async fn purge_keeps_previews_referenced_by_another_project() {
    preview_references::purge_keeps_previews_referenced_by_another_project().await;
}

#[tokio::test]
async fn purge_preserves_another_tickets_inline_note_reference() {
    preview_references::purge_preserves_another_tickets_inline_note_reference().await;
}

#[tokio::test]
async fn purge_preserves_another_tickets_detached_note_reference() {
    preview_references::purge_preserves_another_tickets_detached_note_reference().await;
}

#[tokio::test]
async fn a_preview_writer_that_wins_the_corpus_fence_invalidates_confirmation() {
    preview_references::a_preview_writer_that_wins_the_corpus_fence_invalidates_confirmation()
        .await;
}

#[tokio::test]
async fn routine_expiry_keeps_previews_named_by_a_foreign_retained_body() {
    preview_references::routine_expiry_keeps_previews_named_by_a_foreign_retained_body().await;
}

#[tokio::test]
async fn retained_preview_protects_an_archive_page_job_and_item_dependency() {
    preview_references::retained_preview_protects_an_archive_page_job_and_item_dependency().await;
}

#[tokio::test]
async fn retained_preview_protects_an_attachment_through_a_large_detached_manifest() {
    retained_previews::retained_preview_protects_an_attachment_through_a_large_detached_manifest()
        .await;
}

#[tokio::test]
async fn purge_and_routine_expiry_reclaim_only_unowned_preview_payloads() {
    retained_previews::purge_and_routine_expiry_reclaim_only_unowned_preview_payloads().await;
}

#[tokio::test]
async fn retention_migration_keeps_preview_with_retired_event_token() {
    retained_previews::retention_migration_keeps_preview_with_retired_event_token().await;
}

#[tokio::test]
async fn large_detached_preview_only_keeps_its_exact_targets() {
    detached_preview::large_detached_preview_only_keeps_its_exact_targets().await;
}

#[tokio::test]
async fn oversized_detached_preview_validates_surrogate_pairs() {
    detached_preview::oversized_detached_preview_validates_surrogate_pairs().await;
}

#[tokio::test]
async fn nested_detached_preview_only_keeps_its_exact_targets() {
    detached_preview::nested_detached_preview_only_keeps_its_exact_targets().await;
}

#[tokio::test]
async fn purge_succeeds_with_no_cleanup_previews() {
    detached_preview::purge_succeeds_with_no_cleanup_previews().await;
}

#[tokio::test]
async fn automatic_purge_retires_unreferenced_stale_and_historical_previews() {
    detached_preview::automatic_purge_retires_unreferenced_stale_and_historical_previews().await;
}

#[tokio::test]
async fn automatic_purge_keeps_only_referenced_owned_records() {
    detached_preview::automatic_purge_keeps_only_referenced_owned_records().await;
}

#[tokio::test]
async fn cancel_archive_settles_held_and_suspended_items_and_preserves_outcomes() {
    writer_order::cancel_archive_settles_held_and_suspended_items_and_preserves_outcomes().await;
}

#[tokio::test]
async fn closed_purge_rechecks_writers_in_commit_order() {
    writer_order::closed_purge_rechecks_writers_in_commit_order().await;
}

#[tokio::test]
async fn closed_purge_keeps_a_new_live_link_to_an_old_object() {
    writer_order::closed_purge_keeps_a_new_live_link_to_an_old_object().await;
}

#[tokio::test]
async fn done_evidence_succeeds_after_an_unrelated_commit() {
    writer_order::done_evidence_succeeds_after_an_unrelated_commit().await;
}

#[tokio::test]
async fn done_evidence_and_reopen_share_lock_order() {
    writer_order::done_evidence_and_reopen_share_lock_order().await;
}
