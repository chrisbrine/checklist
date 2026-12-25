//! CL-886: a purge ends the operations that name what it removes, and no other. An operation that
//! waits goes on, and one that runs starts again on the records that remain.

use super::*;

const DOOMED: &str = "doomed-ticket";
const NOTE: &str = "doomed-note";

pub(crate) async fn a_purge_ends_only_the_operations_that_name_its_records() {
    let (_serial, f, _service) = regression_fixture().await;
    aged(&f, DOOMED, 30, NOTE).await;
    let running = preview(&f, json!({"text":"unrelated, running"})).await;
    let (lease, run) = start(&f, PROJECT, running).await;
    let named = preview(&f, json!({"text":NOTE})).await;
    let unrelated = preview(&f, json!({"text":"unrelated, waiting"})).await;

    let turn = store::closed_turn(&f.store, PROJECT, DOOMED).await.unwrap();
    assert_eq!(turn["task"]["purged"], true, "{turn}");

    // The operation that names the note is gone with its intent, and no worker can claim it.
    let gone = observe(&f, named).await;
    assert!(matches!(gone, Err(Error::ResultExpired)));
    let left: (bool, String) = sqlx::query_as(
        "SELECT o.intent IS NULL AND o.intent_payload_id IS NULL,j.state
         FROM checklist.operations o JOIN checklist.worker_jobs j ON j.target_id=o.id::text
         WHERE o.id=$1",
    )
    .bind(named)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(left, (true, "complete".into()));

    // What the running one has read may be removed now: its callback never runs.
    let overtaken = f
        .store
        .finish_operation(
            (caller(), scope(PROJECT)),
            &run,
            &lease,
            &Runner,
            async |_| panic!("a run that a purge overtook cannot publish"),
        )
        .await;
    assert!(matches!(overtaken, Err(Error::Interrupted)));
    assert_eq!(
        observe(&f, running).await.unwrap().state,
        OperationState::Queued
    );

    // Both others finish, the overtaken one on its first attempt again.
    for id in [unrelated, running] {
        let (lease, run) = start_exact(&f, id).await;
        publish(&f, PROJECT, &run, &lease).await.unwrap();
        let done = observe(&f, id).await.unwrap().state;
        assert!(matches!(done, OperationState::Succeeded(_)), "{done:?}");
    }
}

/// Only a preview may be ended. Any other open operation that names a record keeps its ticket.
pub(crate) async fn an_open_write_keeps_the_ticket_that_it_names() {
    let (_serial, f, _service) = regression_fixture().await;
    aged(&f, DOOMED, 30, NOTE).await;
    let intent = json!({"task_id":DOOMED});
    let write = waiting_with(&f, PROJECT, RemovalScope::Project, "task_archive", intent).await;
    let turn = store::closed_turn(&f.store, PROJECT, DOOMED).await.unwrap();
    assert_eq!(turn["reason"], "PURGE_RECEIPT_PROTECTED", "{turn}");
    let (lease, run) = start_exact(&f, write).await;
    publish(&f, PROJECT, &run, &lease).await.unwrap();
    let done = observe(&f, write).await.unwrap().state;
    assert!(matches!(done, OperationState::Succeeded(_)), "{done:?}");
}

async fn aged(f: &Fixture, id: &str, number: i32, note_id: &str) {
    ticket(f, id, number, "done", false, 40).await;
    note(f, note_id, id).await;
    sqlx::raw_sql(
        "UPDATE checklist.messages SET created_at=clock_timestamp()-interval '40 days';
         UPDATE checklist.projects SET closed_days=3,closed_purge_enabled=true,done_evidence_enabled=false",
    )
    .execute(&f.pool)
    .await
    .unwrap();
}

async fn preview(f: &Fixture, intent: Value) -> Uuid {
    let method = "media_intake_preview";
    waiting_with(f, PROJECT, RemovalScope::Project, method, intent).await
}

async fn start_exact(f: &Fixture, id: Uuid) -> (Lease, OperationRun) {
    // The other waiting jobs step back, so that the lane claims this one.
    sqlx::query(
        "UPDATE checklist.worker_jobs SET available_at=CASE WHEN target_id=$1 THEN clock_timestamp()
             ELSE clock_timestamp()+interval '1 hour' END WHERE kind='operation' AND state='ready'",
    )
    .bind(id.to_string())
    .execute(&f.pool)
    .await
    .unwrap();
    start(f, PROJECT, id).await
}

async fn observe(f: &Fixture, id: Uuid) -> Result<checklist_store_admission::Operation, Error> {
    f.store
        .operation_get(caller(), scope(PROJECT), id, &Runner)
        .await
}

pub(super) async fn publish(
    f: &Fixture,
    project: &str,
    run: &OperationRun,
    lease: &Lease,
) -> Result<(), Error> {
    f.store
        .finish_operation(
            (caller(), scope(project)),
            run,
            lease,
            &Runner,
            async |_| {
                let body = ReceiptBody::Inline(json!({"published":true}));
                Ok(TransactionWork::new(Terminal::Success(body)))
            },
        )
        .await
}

pub(super) async fn background(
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

pub(super) async fn background_with(
    f: &Fixture,
    project: &str,
    removal_scope: RemovalScope,
    method: &str,
    intent: Value,
) -> (Uuid, Lease, OperationRun) {
    let id = waiting_with(f, project, removal_scope, method, intent).await;
    let (lease, run) = start(f, project, id).await;
    (id, lease, run)
}

async fn waiting_with(
    f: &Fixture,
    project: &str,
    removal_scope: RemovalScope,
    method: &str,
    intent: Value,
) -> Uuid {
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
    queued(first)
}
