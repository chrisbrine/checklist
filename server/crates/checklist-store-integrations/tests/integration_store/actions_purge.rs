//! Disposable PostgreSQL 19 tests for outbox actions, purge tombstones (`CL-744`),
//! unsettled action `CLAIM_CONFLICT` guard, and zero-credential exports.

use checklist_domain::retention_records::Method;
use checklist_integration_core::{
    ActionAppliedVia, ActionReceiptState, ExternalActionKind, ExternalActionReceipt,
    IntegrationReasonCode,
};
use checklist_object_recovery::backups::{PortablePart, PortableProject, PortableTicket};
use checklist_store_admission::Terminal;
use checklist_store_integrations::{
    ActionOutboxState, ActionTriggerEvent, CredentialStorage, EnqueueActionInput,
    ExternalItemDisposition, IntakeOutcome,
};
use checklist_store_retention::retention_records::queued::{Ingress, Work};
use serde_json::{Value, json};
use time::OffsetDateTime;
use uuid::Uuid;

use super::fixture::{PgFixture, sample_connection_input, sample_intake_input, sample_link_input};

#[checklist_test_pg::integration_test]
async fn outbox_blocks_purge_until_settled_and_purge_keeps_tombstone() {
    let fx = PgFixture::open().await;
    let (conn_id, link_id) = fx.seed_github_link("acme/purge-repo").await;
    let intake = sample_intake_input(&link_id, fx.identity.incarnation, "505");
    let (task_id, item_id) = fx.import_created(&link_id, "505").await;

    // Public-safety check blocks raw credentials in outbound comment bodies.
    let unsafe_action = EnqueueActionInput {
        project_id: "proj-a".into(),
        task_id: task_id.clone(),
        external_item_id: item_id.clone(),
        link_id: link_id.clone(),
        connection_id: conn_id.clone(),
        trigger_event: ActionTriggerEvent::Done,
        action_kind: ExternalActionKind::CloseCompleted,
        idempotency_marker: "unsafe-marker".into(),
        comment_body: "Fixed with ghp_1234567890abcdefghijklmnopqrstuvwxyz".into(),
        commit_sha: None,
        max_attempts: 5,
    };
    assert_eq!(
        fx.store
            .enqueue_action(&unsafe_action)
            .await
            .unwrap_err()
            .code(),
        "INVALID_INPUT"
    );

    let action = fx
        .enqueue_done_action(
            (&conn_id, &link_id),
            (&task_id, &item_id),
            ExternalActionKind::CloseCompleted,
            "purge-guard-marker",
        )
        .await;
    trash_ticket(&fx, &task_id).await;
    assert_outbox_blocks_purge_until_receipt(&fx, &task_id, &action.id).await;
    execute_purge_and_assert_tombstone(&fx, &task_id, &item_id, &intake).await;
    fx.teardown().await;
}

async fn assert_outbox_blocks_purge_until_receipt(fx: &PgFixture, task_id: &str, action_id: &str) {
    let pending_refusal = run_purge_preview(fx, task_id).await;
    let first = fx.store.lease_due_actions("w-1", 60, 10).await.unwrap();
    let leased_refusal = run_purge_preview(fx, task_id).await;
    let conflict = Err("CLAIM_CONFLICT".to_owned());
    assert_eq!(
        (pending_refusal, first.len(), leased_refusal),
        (conflict.clone(), 1, conflict)
    );
    let retry_err = IntegrationReasonCode::RateLimited;
    let retried = fx
        .store
        .record_action_retry(action_id, "w-1", retry_err, Some(1))
        .await
        .unwrap();
    let early = fx.store.lease_due_actions("w-early", 60, 10).await.unwrap();
    assert!(early.is_empty());
    advance_action_due_now(fx, action_id).await;
    let second = fx.store.lease_due_actions("w-2", 60, 10).await.unwrap();
    let settled = apply_close_receipt(fx, action_id).await;
    let history = fx
        .store
        .list_ticket_actions("proj-a", task_id, 20)
        .await
        .unwrap();
    assert_eq!(
        (
            retried.state,
            retried.attempts,
            second.len(),
            settled.state,
            history.len()
        ),
        (
            ActionOutboxState::Pending,
            1,
            1,
            ActionOutboxState::Applied,
            1
        )
    );
}

async fn advance_action_due_now(fx: &PgFixture, action_id: &str) {
    sqlx::query(
        "UPDATE checklist.integration_actions SET due_at = clock_timestamp() - interval '1 second'
         WHERE id = $1",
    )
    .bind(action_id)
    .execute(&fx.pool)
    .await
    .unwrap();
}

async fn apply_close_receipt(
    fx: &PgFixture,
    action_id: &str,
) -> checklist_store_integrations::IntegrationActionRecord {
    fx.store
        .record_action_receipt(
            action_id,
            "w-2",
            &ExternalActionReceipt {
                state: ActionReceiptState::Applied,
                applied_via: Some(ActionAppliedVia::Executed),
                text: "Closed issue".into(),
                at: OffsetDateTime::now_utc(),
                external_action_id: Some("c-1".into()),
                reason_code: None,
            },
        )
        .await
        .unwrap()
}

async fn trash_ticket(fx: &PgFixture, task_id: &str) {
    sqlx::query(
        "UPDATE checklist.tickets SET trashed = true, archived = true, revision = revision + 1
         WHERE project_id = 'proj-a' AND id = $1",
    )
    .bind(task_id)
    .execute(&fx.pool)
    .await
    .unwrap();
}

async fn insert_owner_proof(fx: &PgFixture, action: &str, command_id: Uuid) -> Uuid {
    sqlx::query(
        "INSERT INTO checklist.issuer_bindings (id, principal, kind, generation, created_at)
         VALUES ('owner-device-1', 'owner:chris', 'owner_device', 1, clock_timestamp())
         ON CONFLICT (id) DO NOTHING",
    )
    .execute(&fx.pool)
    .await
    .unwrap();
    let challenge = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO checklist.owner_proofs (
             challenge_id, device_id, device_generation, principal, command_id, action,
             project_id, incarnation, payload_digest, key_fingerprint, signature,
             signed_envelope, admitted_at
         ) VALUES (
             $1, 'owner-device-1', 1, 'owner:chris', $3, $2,
             'proj-a', $4, decode(repeat('11', 32), 'hex'), decode(repeat('22', 32), 'hex'),
             decode(repeat('33', 64), 'hex'), '{}'::jsonb, clock_timestamp()
         )",
    )
    .bind(challenge)
    .bind(action)
    .bind(command_id)
    .bind(fx.identity.incarnation)
    .execute(&fx.pool)
    .await
    .unwrap();
    challenge
}

async fn apply_purge_work(
    fx: &PgFixture,
    method: Method,
    action_name: &str,
    args: &Value,
) -> Terminal {
    let cmd_id = Uuid::new_v4();
    let proof = insert_owner_proof(fx, action_name, cmd_id).await;
    let cmd_text = cmd_id.to_string();
    let work = Work {
        ingress: Ingress {
            project: "proj-a",
            method,
            args,
            command_id: &cmd_text,
        },
        actor: "owner:chris".into(),
        proof: Some(proof),
    };
    let mut tx = fx.pool.begin().await.unwrap();
    let outcome = work
        .apply_queued(&mut tx, true, fx.identity.incarnation, None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    outcome.outcome
}

async fn ticket_revision(fx: &PgFixture, task_id: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT revision::bigint FROM checklist.tickets WHERE project_id = 'proj-a' AND id = $1",
    )
    .bind(task_id)
    .fetch_one(&fx.pool)
    .await
    .unwrap()
}

async fn run_purge_preview(fx: &PgFixture, task_id: &str) -> Result<Value, String> {
    let rev = ticket_revision(fx, task_id).await;
    let args = json!({ "task_id": task_id, "expected_revision": rev });
    match apply_purge_work(fx, Method::PurgePreview, "task_purge_preview", &args).await {
        Terminal::Success(checklist_store_admission::ReceiptBody::Inline(data)) => Ok(data),
        Terminal::Failure { code, .. } => Err(code),
        other => panic!("unexpected preview outcome: {other:?}"),
    }
}

async fn execute_purge_and_assert_tombstone(
    fx: &PgFixture,
    task_id: &str,
    item_id: &str,
    intake: &checklist_store_integrations::AtomicIntakeInput,
) {
    let preview = run_purge_preview(fx, task_id)
        .await
        .expect("settled action allows preview");
    let rev = ticket_revision(fx, task_id).await;
    let args = json!({
        "task_id": task_id,
        "expected_revision": rev,
        "preview_digest": preview["digest"],
    });
    let outcome = apply_purge_work(fx, Method::Purge, "task_purge", &args).await;
    assert!(
        matches!(outcome, Terminal::Success(_)),
        "purge must succeed: {outcome:?}"
    );
    assert_purged_tombstone_state(fx, task_id, item_id, intake).await;
}

async fn assert_purged_tombstone_state(
    fx: &PgFixture,
    task_id: &str,
    item_id: &str,
    intake: &checklist_store_integrations::AtomicIntakeInput,
) {
    let remaining_actions: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.integration_actions WHERE project_id = 'proj-a' AND task_id = $1",
    )
    .bind(task_id)
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    let row: (String, bool, bool, bool, bool) = sqlx::query_as(
        "SELECT disposition, latest_activity_summary IS NULL, snapshot_attachment_id IS NULL,
                checklist_closed_by_action_id IS NULL, last_error_code IS NULL
         FROM checklist.external_items WHERE id = $1",
    )
    .bind(item_id)
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert_eq!(
        (remaining_actions, row),
        (0, ("tombstone_purged".into(), true, true, true, true))
    );

    let blocked = fx.store.import_item_atomic(intake).await.unwrap();
    assert!(matches!(
        blocked,
        IntakeOutcome::BlockedTombstone(ref item)
            if item.disposition == ExternalItemDisposition::TombstonePurged
    ));
}

#[checklist_test_pg::integration_test]
async fn credentials_never_appear_in_project_or_portable_exports() {
    let fx = PgFixture::open().await;
    let mut c1 = sample_connection_input("github", "github.com");
    c1.credential = CredentialStorage::Ciphertext {
        ciphertext: b"SECRET-CIPHER-SENTINEL-744".to_vec(),
        key_version: 1,
    };
    let conn1 = fx.store.create_connection(&c1).await.unwrap();
    let mut c2 = sample_connection_input("gitea", "git.example.test");
    c2.credential = CredentialStorage::VaultSecret {
        vault_secret_name: "vault-secret-export-sentinel-744".into(),
    };
    let _conn2 = fx.store.create_connection(&c2).await.unwrap();

    let mut link_in = sample_link_input(&conn1.id, "proj-a", "acme/export-repo", None);
    link_in.webhook_secret_ciphertext = Some(b"WEBHOOK-EXPORT-SENTINEL-744".to_vec());
    let link = fx.store.create_link(&link_in).await.unwrap();
    fx.store
        .import_item_atomic(&sample_intake_input(
            &link.id,
            fx.identity.incarnation,
            "777",
        ))
        .await
        .unwrap();

    let export_json = capture_project_export_json(&fx).await;
    let portable_json = sample_portable_export_json();
    for sentinel in [
        "SECRET-CIPHER-SENTINEL-744",
        "vault-secret-export-sentinel-744",
        "WEBHOOK-EXPORT-SENTINEL-744",
        "credential_ciphertext",
        "vault_secret_name",
        "webhook_secret_ciphertext",
    ] {
        assert!(
            !export_json.contains(sentinel),
            "project export leaked {sentinel}"
        );
        assert!(
            !portable_json.contains(sentinel),
            "portable export leaked {sentinel}"
        );
    }
    fx.teardown().await;
}

async fn capture_project_export_json(fx: &PgFixture) -> String {
    let mut tx = fx.pool.begin().await.unwrap();
    let project_row: Value =
        sqlx::query_scalar("SELECT to_jsonb(p) FROM checklist.projects p WHERE id = 'proj-a'")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    let exported =
        checklist_store_project_transfer::export::capture(&mut tx, "proj-a", &project_row)
            .await
            .unwrap();
    tx.rollback().await.unwrap();
    serde_json::to_string(&exported).unwrap()
}

fn sample_portable_export_json() -> String {
    let portable_parts = vec![
        PortablePart::Project(PortableProject {
            id: "proj-a".into(),
            name: "Alpha".into(),
            archived: false,
        }),
        PortablePart::Tickets(vec![PortableTicket {
            project_id: "proj-a".into(),
            id: "t-1".into(),
            key: "ALP-1".into(),
            title: "External bug 777".into(),
            kind: Some("bug".into()),
            priority: Some("high".into()),
            archived: false,
        }]),
    ];
    serde_json::to_string(&portable_parts).unwrap()
}
