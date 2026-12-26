//! Integration tests for strict exclusions (Checklist's own outbox actions, Done/Canceled
//! tickets, `activity_notes_enabled = false`) and ordinary handler + Triage orchestrator
//! delivery routing without granting authority (`CL-750`).

use checklist_integration_activity::{ActivityOutcome, ActivitySkipReason};
use checklist_integration_core::{
    CredentialKind, EdgeRequestContext, ExternalAction, ExternalActionKind, ExternalItem,
    IssueSource, NormalizedExternalState, ProviderCategory, ResolvedCredential,
};
use checklist_store_integrations::{
    ActionTriggerEvent, EnqueueActionInput, ExternalItemRecord, IntegrationLinkRecord,
};
use time::{Duration, OffsetDateTime};

use super::fake_builders::{
    build_fake_source, fetch_from_fake, make_comment, sample_item, sample_scope,
};
use super::fixture::{ActivityFixture, PROJECT_ID};
use super::sessions::{
    assign_handler, orchestrate_triage, read_inbox, seed_live_session, set_ticket_status,
};

#[tokio::test]
async fn checklist_own_outbox_actions_produce_zero_notes_while_mixed_external_comment_posts() {
    let fx = ActivityFixture::open().await;
    let (conn_id, link) = fx
        .seed_link("github", "github.com", "acme/self", true)
        .await;
    let t0 = OffsetDateTime::now_utc() - Duration::minutes(15);
    let initial = sample_item("github", "github.com", "acme/self", "7", t0);
    let (task_id, _, record) = fx.import_with_snapshot(&link, &initial).await;

    let t1 = t0 + Duration::minutes(5);
    let fetched_self =
        apply_checklist_close(&fx, (&conn_id, &link, &task_id, &record), &initial, t1).await;
    let self_outcome = fx
        .run_item("GitHub", &link, &record, &fetched_self, "run-self")
        .await;
    assert!(matches!(
        self_outcome,
        ActivityOutcome::Skipped {
            reason: ActivitySkipReason::NoReportableChanges,
            ..
        }
    ));
    assert_eq!(fx.message_count(&task_id).await, 0);

    let mut mixed = fetched_self;
    let t2 = t1 + Duration::minutes(2);
    mixed.updated_at = t2;
    mixed
        .comments
        .push(make_comment("ext-9", "dana", "Thanks for fixing this!", t2));
    let posted = match fx
        .run_item("GitHub", &link, &record, &mixed, "run-mixed")
        .await
    {
        ActivityOutcome::Posted(p) => p,
        other => panic!("expected Posted for external comment, got {other:?}"),
    };
    assert!(posted.body.contains("Thanks for fixing this!"));
    assert!(!posted.body.contains("Resolved cleanly."));
    assert!(!posted.body.contains("closed elsewhere"));
    assert_eq!(fx.message_count(&task_id).await, 1);
    fx.teardown().await;
}

#[tokio::test]
async fn done_canceled_and_disabled_links_produce_zero_notes() {
    let fx = ActivityFixture::open().await;
    let (_, active_link) = fx.seed_link("github", "github.com", "acme/ex", true).await;
    let (_, disabled_link) = fx
        .seed_link("github", "github.com", "acme/off", false)
        .await;
    let t0 = OffsetDateTime::now_utc() - Duration::minutes(10);
    let t1 = t0 + Duration::minutes(4);

    assert_status_excluded(&fx, &active_link, "10", "d", t0, t1).await;
    assert_status_excluded(&fx, &active_link, "11", "c", t0, t1).await;

    let off_item = sample_item("github", "github.com", "acme/off", "12", t0);
    let (off_task, _, off_rec) = fx.import_with_snapshot(&disabled_link, &off_item).await;
    let mut off_changed = off_item;
    off_changed.updated_at = t1;
    off_changed
        .comments
        .push(make_comment("c-o", "grace", "Comment when disabled", t1));
    let res_off = fx
        .run_item("GitHub", &disabled_link, &off_rec, &off_changed, "run-off")
        .await;
    assert!(matches!(
        res_off,
        ActivityOutcome::Skipped {
            reason: ActivitySkipReason::ActivityNotesDisabled,
            ..
        }
    ));
    assert_eq!(fx.message_count(&off_task).await, 0);
    fx.teardown().await;
}

#[tokio::test]
async fn activity_note_routes_to_handler_and_triage_orchestrator_without_granting_authority() {
    let fx = ActivityFixture::open().await;
    let (_, link) = fx
        .seed_link("github", "github.com", "acme/route", true)
        .await;
    let t0 = OffsetDateTime::now_utc() - Duration::minutes(10);
    let initial = sample_item("github", "github.com", "acme/route", "55", t0);
    let (task_id, triage_id, record) = fx.import_with_snapshot(&link, &initial).await;

    seed_live_session(&fx.pool, "sess-handler", "codex").await;
    seed_live_session(&fx.pool, "sess-orch", "claude").await;
    let attempt_id = assign_handler(&fx.pool, &task_id, "sess-handler").await;
    orchestrate_triage(&fx.pool, &triage_id, "sess-orch").await;
    let before = fx.ticket_snapshot(&task_id).await;

    let mut updated = initial;
    updated.updated_at = t0 + Duration::minutes(3);
    updated.comments.push(make_comment(
        "c-r1",
        "heidi",
        "Customer added repro steps",
        updated.updated_at,
    ));
    let posted = match fx
        .run_item("GitHub", &link, &record, &updated, "run-route")
        .await
    {
        ActivityOutcome::Posted(p) => p,
        other => panic!("expected Posted, got {other:?}"),
    };

    assert_eq!(posted.delivery_status, "queued");
    assert_eq!(posted.deliveries.len(), 2);
    assert!(
        posted
            .deliveries
            .iter()
            .any(|d| d.recipient_session_id == "sess-handler" && d.recipient_role == "handler")
    );
    assert!(posted.deliveries.iter().any(
        |d| d.recipient_session_id == "sess-orch" && d.recipient_role == "triage_orchestrator"
    ));
    assert_inbox_and_zero_authority(&fx, &task_id, &attempt_id, &before, &posted.message_id).await;
    fx.teardown().await;
}

async fn apply_checklist_close(
    fx: &ActivityFixture,
    refs: (&str, &IntegrationLinkRecord, &str, &ExternalItemRecord),
    initial: &ExternalItem,
    at: OffsetDateTime,
) -> ExternalItem {
    let marker = "act_marker_7001";
    let action_id = enqueue_and_lease_close(fx, refs, marker).await;
    let scope = sample_scope("github.com", "acme/self");
    let fake = build_fake_source(
        "github",
        ProviderCategory::CodeHost,
        scope.clone(),
        vec![initial.clone()],
        false,
    );
    let ctx = EdgeRequestContext {
        correlation_id: "corr-act".into(),
        host: "github.com".into(),
        observed_at: at,
        max_response_bytes: 8 * 1024 * 1024,
    };
    let cred = ResolvedCredential::new(CredentialKind::FineGrainedPat, "test-token", "github.com");
    let action = ExternalAction {
        kind: ExternalActionKind::CloseCompleted,
        idempotency_marker: marker.into(),
        comment_body: "Resolved cleanly.".into(),
        commit_sha: None,
        resolve_preference: None,
    };
    let receipt = fake
        .apply_action(&ctx, &cred, &scope, "7", &action)
        .await
        .unwrap();
    fx.store
        .record_action_receipt(&action_id, "worker-1", &receipt)
        .await
        .unwrap();
    fetch_from_fake(&fake, &scope, "7", at + Duration::seconds(5)).await
}

async fn enqueue_and_lease_close(
    fx: &ActivityFixture,
    refs: (&str, &IntegrationLinkRecord, &str, &ExternalItemRecord),
    marker: &str,
) -> String {
    let (conn_id, link, task_id, record) = refs;
    let action = fx
        .store
        .enqueue_action(&EnqueueActionInput {
            project_id: PROJECT_ID.into(),
            task_id: task_id.into(),
            external_item_id: record.id.clone(),
            link_id: link.id.clone(),
            connection_id: conn_id.into(),
            trigger_event: ActionTriggerEvent::Done,
            action_kind: ExternalActionKind::CloseCompleted,
            idempotency_marker: marker.into(),
            comment_body: "Resolved cleanly.".into(),
            commit_sha: None,
            max_attempts: 5,
        })
        .await
        .unwrap();
    let leased = fx
        .store
        .lease_due_actions("worker-1", 60, 10)
        .await
        .unwrap();
    assert_eq!(leased.len(), 1);
    action.id
}

async fn assert_status_excluded(
    fx: &ActivityFixture,
    link: &IntegrationLinkRecord,
    ext_id: &str,
    status_suffix: &str,
    t0: OffsetDateTime,
    t1: OffsetDateTime,
) {
    let item = sample_item("github", "github.com", "acme/ex", ext_id, t0);
    let (task_id, _, rec) = fx.import_with_snapshot(link, &item).await;
    set_ticket_status(&fx.pool, &task_id, status_suffix).await;
    let mut changed = item;
    changed.updated_at = t1;
    changed.normalized_state = NormalizedExternalState::Closed;
    changed
        .comments
        .push(make_comment("c-closed", "erin", "Comment on closed", t1));
    let outcome = fx
        .run_item("GitHub", link, &rec, &changed, "run-closed")
        .await;
    assert!(matches!(
        outcome,
        ActivityOutcome::Skipped {
            reason: ActivitySkipReason::TicketClosed,
            ..
        }
    ));
    assert_eq!(fx.message_count(&task_id).await, 0);
}

async fn assert_inbox_and_zero_authority(
    fx: &ActivityFixture,
    task_id: &str,
    attempt_id: &str,
    before: &super::fixture::TicketSnapshot,
    message_id: &str,
) {
    for session in ["sess-handler", "sess-orch"] {
        let msgs = read_inbox(&fx.pool, session).await;
        assert_eq!(msgs.len(), 1, "expected 1 inbox message for {session}");
        assert_eq!(msgs[0]["id"], message_id);
        assert_eq!(msgs[0]["author"], "service:integration-github");
        assert_eq!(msgs[0]["origin"], "integration_activity");
        assert_eq!(msgs[0]["requires_action"], false);
    }
    let after = fx.ticket_snapshot(task_id).await;
    assert_eq!(before, &after);
    assert_eq!(after.active_attempt_id.as_deref(), Some(attempt_id));
    let attempts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.attempts WHERE project_id = $1 AND task_id = $2",
    )
    .bind(PROJECT_ID)
    .bind(task_id)
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert_eq!(attempts, 1);
}
