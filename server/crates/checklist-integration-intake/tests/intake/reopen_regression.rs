//! Tests for closed-then-reopened import once and Sentry regression after resolve (§4.5).

use std::collections::BTreeMap;
use std::sync::Arc;

use checklist_integration_core::{
    ActionAppliedVia, ActionReceiptState, CredentialKind, ExternalActionKind,
    ExternalActionReceipt, ExternalItem, FakeIssueSource, FakeItemRecord, LinkFilterConfig,
    NormalizedExternalState, ResolvedCredential, StartMode,
};
use checklist_store_integrations::{
    ActionTriggerEvent, EnqueueActionInput, ExternalItemDisposition,
};
use time::{Duration, OffsetDateTime};

use super::builders::{fake_manifest, make_github_item, valid_fake_config};
use super::driver::{ImportedTicketSummary, IntakeLinkRequest, IntakeTestService};
use super::fixture::IntakeFixture;

#[checklist_test_pg::integration_test]
async fn closed_reopened_imported_once_and_sentry_regression_creates_related_draft() {
    let fx = IntakeFixture::open().await;
    verify_closed_then_reopened(&fx).await;
    verify_sentry_regression(&fx).await;
    fx.teardown().await;
}

async fn verify_closed_then_reopened(fx: &IntakeFixture) {
    let gh_conn = fx
        .seed_connection("github", "github.com", CredentialKind::FineGrainedPat)
        .await;
    let gh_link = fx
        .seed_link_with_filters(
            &gh_conn,
            ("github", "github.com", "acme/reopen"),
            StartMode::AllOpen,
            25,
            LinkFilterConfig {
                include_closed: true,
                ..Default::default()
            },
        )
        .await;
    let now = OffsetDateTime::now_utc();
    let mut item = make_github_item("acme/reopen", "77", "Flaky test", "Closed earlier", now);
    item.normalized_state = NormalizedExternalState::Closed;
    item.state_label = "Closed".into();

    let svc1 = build_single_item_service(fx, &gh_conn, item.clone(), false);
    let first = svc1
        .intake_link(&IntakeLinkRequest::new(&gh_link, "c1"))
        .await
        .unwrap();
    assert_eq!((first.new, first.skipped), (0, 1));

    item.normalized_state = NormalizedExternalState::Open;
    item.state_label = "Open".into();
    item.updated_at = now + Duration::minutes(10);
    let svc2 = build_single_item_service(fx, &gh_conn, item, false);
    assert_eq!(
        svc2.intake_link(&IntakeLinkRequest::new(&gh_link, "c2"))
            .await
            .unwrap()
            .new,
        1
    );
    assert_eq!(
        svc2.intake_link(&IntakeLinkRequest::new(&gh_link, "c3"))
            .await
            .unwrap()
            .new,
        0
    );
}

fn build_single_item_service(
    fx: &IntakeFixture,
    conn_id: &str,
    item: ExternalItem,
    is_sentry: bool,
) -> IntakeTestService {
    let (id, name, triage, host, secret, kind) = if is_sentry {
        (
            "sentry",
            "Sentry",
            "Sentry errors",
            "sentry.io",
            "tok-s",
            CredentialKind::InternalIntegrationToken,
        )
    } else {
        (
            "github",
            "GitHub",
            "GitHub issues",
            "github.com",
            "tok-gh",
            CredentialKind::FineGrainedPat,
        )
    };
    let manifest = fake_manifest(id, name, triage, host, &[host]);
    let scope = item.external_scope.clone();
    let rec = FakeItemRecord {
        item,
        is_pull_request: false,
        deleted_or_transferred: false,
    };
    let cfg = valid_fake_config(secret, host, &scope, vec![rec], BTreeMap::new());
    let creds = BTreeMap::from([(
        conn_id.to_owned(),
        ResolvedCredential::new(kind, secret, host),
    )]);
    fx.build_service(vec![Arc::new(FakeIssueSource::new(manifest, cfg))], creds)
        .0
}

async fn verify_sentry_regression(fx: &IntakeFixture) {
    let conn_id = fx
        .seed_connection(
            "sentry",
            "sentry.io",
            CredentialKind::InternalIntegrationToken,
        )
        .await;
    let link_id = fx
        .seed_link(
            &conn_id,
            ("sentry", "sentry.io", "acme/api"),
            StartMode::AllOpen,
            25,
        )
        .await;
    let now = OffsetDateTime::now_utc();
    let mut err_item = make_sentry_item(now);

    let svc1 = build_single_item_service(fx, &conn_id, err_item.clone(), true);
    let gen0 = svc1
        .intake_link(&IntakeLinkRequest::new(&link_id, "s1"))
        .await
        .unwrap()
        .created
        .remove(0);
    mark_resolved_in_checklist(fx, &conn_id, &link_id, &gen0, now + Duration::minutes(2)).await;

    err_item.regression_of_resolved = true;
    err_item.updated_at = now + Duration::minutes(10);
    let svc2 = build_single_item_service(fx, &conn_id, err_item, true);
    let gen1 = svc2
        .intake_link(&IntakeLinkRequest::new(&link_id, "s2"))
        .await
        .unwrap()
        .created
        .remove(0);
    assert_regression_result(fx, &gen0, &gen1).await;
}

fn make_sentry_item(now: OffsetDateTime) -> ExternalItem {
    let mut err_item = make_github_item("acme/api", "500", "Panic: handler", "Boom", now);
    err_item.provider_id = "sentry".into();
    err_item.host = "sentry.io".into();
    err_item.external_key = "API-500".into();
    err_item.url = "https://sentry.io/issues/500".into();
    err_item
}

async fn mark_resolved_in_checklist(
    fx: &IntakeFixture,
    conn_id: &str,
    link_id: &str,
    gen0: &ImportedTicketSummary,
    at: OffsetDateTime,
) {
    let action = fx
        .store
        .enqueue_action(&EnqueueActionInput {
            project_id: "proj-intake".into(),
            task_id: gen0.task_id.clone(),
            external_item_id: gen0.external_item_id.clone(),
            link_id: link_id.into(),
            connection_id: conn_id.into(),
            trigger_event: ActionTriggerEvent::Done,
            action_kind: ExternalActionKind::Resolve,
            idempotency_marker: "resolve-500".into(),
            comment_body: "Resolved.".into(),
            commit_sha: None,
            max_attempts: 3,
        })
        .await
        .unwrap();
    fx.store.lease_due_actions("w1", 60, 5).await.unwrap();
    fx.store
        .record_action_receipt(
            &action.id,
            "w1",
            &ExternalActionReceipt {
                state: ActionReceiptState::Applied,
                applied_via: Some(ActionAppliedVia::Executed),
                text: "Resolved in Sentry".into(),
                at,
                external_action_id: None,
                reason_code: None,
            },
        )
        .await
        .unwrap();
}

async fn assert_regression_result(
    fx: &IntakeFixture,
    gen0: &ImportedTicketSummary,
    gen1: &ImportedTicketSummary,
) {
    assert_eq!(gen1.regression_generation, 1);
    assert_ne!(gen1.task_id, gen0.task_id);
    let old_disp: String =
        sqlx::query_scalar("SELECT disposition FROM checklist.external_items WHERE id = $1")
            .bind(&gen0.external_item_id)
            .fetch_one(&fx.pool)
            .await
            .unwrap();
    assert_eq!(old_disp, "resolved_then_regressed");
    let mut conn = fx.pool.acquire().await.unwrap();
    let rels =
        checklist_store_tickets::relation_list(&mut conn, "proj-intake", Some(&gen1.task_id))
            .await
            .unwrap();
    assert!(rels["relations"].as_array().unwrap().iter().any(|r| {
        r["relation"] == "related_to" && r["target_task_id"] == gen0.task_id.as_str()
    }));
    let items = fx
        .store
        .list_ticket_external_items("proj-intake", &gen1.task_id)
        .await
        .unwrap();
    assert_eq!(items[0].disposition, ExternalItemDisposition::Imported);
}
