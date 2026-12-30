//! Tests for `external_item_link` and `external_item_unlink` (single-tx atomicity,
//! display key resolution, credential rejection, conflict refusal, history events,
//! outbox cancellation, record preservation, and edge-backed link).

use checklist_integration_core::{
    ExternalVisibility, IntegrationRefusalCode, NormalizedExternalState,
};
use checklist_integration_intake::external_items::reject_raw_credentials_in_json;
use checklist_integration_intake::{
    ExternalItemLinkRequest, ExternalItemLinkResult, ExternalItemUnlinkRequest,
    ExternalItemUnlinkResult, IntakeError, IntegrationIntakeService,
};
use checklist_store_core::Lane;
use checklist_store_events::finish_transaction;
use checklist_store_integrations::{ExternalItemDisposition, lookup_latest_external_item};
use serde_json::json;
use time::OffsetDateTime;

use super::harness::{Cl755Fixture, PROJ, github_item};

#[checklist_test_pg::integration_test]
async fn link_refuses_already_linked_and_unlink_preserves_record_and_cancels_outbox() {
    let fx = Cl755Fixture::open().await;
    fx.insert_ticket("task-a", "EXT-1", "Existing ticket A")
        .await;
    fx.insert_ticket("task-b", "EXT-2", "Existing ticket B")
        .await;
    let scope = "acme/api";
    let item = github_item(
        scope,
        "99",
        "Edge fetched issue",
        "Body",
        OffsetDateTime::now_utc(),
    );
    let env = fx.seed_github_env(scope, "tok-cl755-link", item).await;

    verify_credential_guard();
    verify_tx_rollback_atomicity(&fx, &env.service, &env.link_id, scope).await;
    let ext_id = verify_manual_link_and_dup(&fx, &env.service, &env.link_id, scope).await;
    verify_unlink_preserves_record(
        &fx,
        &env.service,
        (&ext_id, &env.link_id, &env.conn_id, scope),
    )
    .await;
    verify_edge_link_and_tombstone(&fx, &env.service, &env.link_id, scope).await;
    fx.teardown().await;
}

fn verify_credential_guard() {
    for secret in [
        "ghp_1234567890abcdefghijklmnopqrstuvwxyz",
        "github_pat_11ABCDEF_secretvalue",
        "sntrys_eyJpYXQiOjE3MDAwMDAwMDB9_secret",
        "Bearer super-secret-token",
    ] {
        let err = reject_raw_credentials_in_json(&json!({"nested": {"note": secret}})).unwrap_err();
        assert_eq!(
            err.refusal_code(),
            Some(IntegrationRefusalCode::IntegrationCredentialInMcpArg)
        );
        assert!(!err.to_string().contains(secret));
    }
    assert!(
        reject_raw_credentials_in_json(&json!({"task_id": "EXT-1", "external_id": "77"})).is_ok()
    );
}

async fn run_link_tx(
    fx: &Cl755Fixture,
    svc: &IntegrationIntakeService,
    req: &ExternalItemLinkRequest,
) -> Result<ExternalItemLinkResult, IntakeError> {
    let prepared = svc.prepare_external_item_link(req).await?;
    let (mut tx, _) = fx.primary.begin(Lane::Write).await?;
    let (res, events) = svc
        .external_item_link_in_tx(&mut tx, &prepared, req)
        .await?;
    finish_transaction(tx, events, false).await?;
    Ok(res)
}

async fn run_unlink_tx(
    fx: &Cl755Fixture,
    svc: &IntegrationIntakeService,
    req: &ExternalItemUnlinkRequest,
) -> Result<ExternalItemUnlinkResult, IntakeError> {
    let (mut tx, _) = fx.primary.begin(Lane::Write).await?;
    let (res, events) = svc.external_item_unlink_in_tx(&mut tx, req).await?;
    finish_transaction(tx, events, false).await?;
    Ok(res)
}

fn manual_req(task_id: &str, link_id: &str, scope: &str, ext_id: &str) -> ExternalItemLinkRequest {
    ExternalItemLinkRequest {
        project_id: PROJ.into(),
        task_id: task_id.into(),
        provider_id: "github".into(),
        link_id: Some(link_id.into()),
        host: Some("github.com".into()),
        external_scope: Some(scope.into()),
        external_id: ext_id.into(),
        external_key: Some(format!("{scope}#{ext_id}")),
        short_ref: Some(format!("#{ext_id}")),
        url: Some(format!("https://github.com/{scope}/issues/{ext_id}")),
        normalized_state: Some(NormalizedExternalState::Open),
        state_label: None,
        visibility: Some(ExternalVisibility::Private),
        counts: None,
        fetch_from_edge: false,
        actor: "agent:worker-1".into(),
        correlation_id: "cl755-link".into(),
    }
}

async fn verify_tx_rollback_atomicity(
    fx: &Cl755Fixture,
    svc: &IntegrationIntakeService,
    link_id: &str,
    scope: &str,
) {
    let req = manual_req("EXT-1", link_id, scope, "77");
    let prepared = svc.prepare_external_item_link(&req).await.unwrap();
    let (mut tx, _) = fx.primary.begin(Lane::Write).await.unwrap();
    let (res, events) = svc
        .external_item_link_in_tx(&mut tx, &prepared, &req)
        .await
        .unwrap();
    assert_eq!(res.external_item.coords.task_id.as_deref(), Some("task-a"));
    assert_eq!(events.len(), 2);
    tx.rollback().await.unwrap();
    assert_eq!(
        fx.count("SELECT count(*) FROM checklist.external_items")
            .await,
        0
    );
    assert_eq!(
        fx.count("SELECT count(*) FROM checklist.events WHERE kind = 'external_item_linked'")
            .await,
        0
    );
}

async fn verify_manual_link_and_dup(
    fx: &Cl755Fixture,
    svc: &IntegrationIntakeService,
    link_id: &str,
    scope: &str,
) -> String {
    // Pass display keys ("EXT-1", "EXT-2") to prove key resolution into canonical IDs.
    let linked = run_link_tx(fx, svc, &manual_req("EXT-1", link_id, scope, "77"))
        .await
        .unwrap();
    assert_eq!(
        linked.external_item.disposition,
        ExternalItemDisposition::Linked
    );
    assert_eq!(
        linked.external_item.coords.task_id.as_deref(),
        Some("task-a")
    );
    assert_eq!(linked.host, "github.com");
    assert_eq!(
        fx.count("SELECT count(*) FROM checklist.events WHERE kind = 'external_item_linked'")
            .await,
        2
    );
    let dup = run_link_tx(fx, svc, &manual_req("EXT-2", link_id, scope, "77"))
        .await
        .unwrap_err();
    assert_eq!(
        dup.refusal_code(),
        Some(IntegrationRefusalCode::IntegrationItemAlreadyLinked)
    );
    linked.external_item.id
}

async fn insert_pending_action(fx: &Cl755Fixture, ext_id: &str, link_id: &str, conn_id: &str) {
    sqlx::query(
        "INSERT INTO checklist.integration_actions (
             id, project_id, task_id, external_item_id, link_id, connection_id,
             trigger_event, action_kind, idempotency_marker, comment_body,
             state, attempts, max_attempts, due_at, created_at, updated_at
         ) VALUES (
             'act-pending-1', $1, 'task-a', $2, $3, $4,
             'done', 'close_completed', 'marker-unlink-1', 'Fixed.',
             'pending', 0, 10, clock_timestamp(), clock_timestamp(), clock_timestamp()
         )",
    )
    .bind(PROJ)
    .bind(ext_id)
    .bind(link_id)
    .bind(conn_id)
    .execute(&fx.pool)
    .await
    .unwrap();
}

async fn verify_unlink_preserves_record(
    fx: &Cl755Fixture,
    svc: &IntegrationIntakeService,
    (ext_id, link_id, conn_id, scope): (&str, &str, &str, &str),
) {
    insert_pending_action(fx, ext_id, link_id, conn_id).await;

    // Unlink using ticket display key "EXT-1" (resolves to canonical "task-a").
    let unlinked = run_unlink_tx(
        fx,
        svc,
        &ExternalItemUnlinkRequest {
            project_id: PROJ.into(),
            task_id: "EXT-1".into(),
            external_item_id: Some(ext_id.into()),
            provider_id: None,
            external_key: None,
            reason: Some("Linked to wrong ticket".into()),
            actor: "agent:worker-1".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        (
            unlinked.previous_task_id.as_str(),
            unlinked.canceled_pending_actions
        ),
        ("task-a", 1)
    );
    assert_eq!(
        unlinked.external_item.disposition,
        ExternalItemDisposition::Unlinked
    );
    assert!(unlinked.external_item.coords.task_id.is_none());
    assert_eq!(
        fx.count("SELECT count(*) FROM checklist.events WHERE kind = 'external_item_unlinked'")
            .await,
        2
    );
    let mut conn = fx.pool.acquire().await.unwrap();
    let preserved = lookup_latest_external_item(&mut conn, "github", "github.com", scope, "77")
        .await
        .unwrap()
        .expect("record preserved after unlink");
    assert_eq!(preserved.disposition, ExternalItemDisposition::Unlinked);
    assert!(preserved.task_id.is_none());
}

async fn verify_edge_link_and_tombstone(
    fx: &Cl755Fixture,
    svc: &IntegrationIntakeService,
    link_id: &str,
    scope: &str,
) {
    let mut req = manual_req("EXT-2", link_id, scope, "99");
    req.fetch_from_edge = true;
    req.host = None;
    req.external_scope = None;
    req.external_key = None;
    req.url = None;
    let edge_linked = run_link_tx(fx, svc, &req).await.unwrap();
    assert_eq!(edge_linked.external_item.coords.external_key, "acme/api#99");
    assert_eq!(
        edge_linked.external_item.coords.task_id.as_deref(),
        Some("task-b")
    );

    sqlx::query(
        "UPDATE checklist.external_items
         SET disposition = 'tombstone_purged', task_id = NULL, updated_at = clock_timestamp()
         WHERE project_id = $1 AND id = $2",
    )
    .bind(PROJ)
    .bind(&edge_linked.external_item.id)
    .execute(&fx.pool)
    .await
    .unwrap();
    assert!(
        run_link_tx(fx, svc, &manual_req("EXT-1", link_id, scope, "99"))
            .await
            .is_err()
    );
}
