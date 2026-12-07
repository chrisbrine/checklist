//! Disposable server checks for owner access, redacted readiness, and issue events.
#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "provider_operability/scenario.rs"]
mod scenario;

use checklist_api_registry::registry::{Access, deployment_routes};
use checklist_domain::identity::Audience;
use checklist_store_activity::{CursorKey, Start};
use checklist_store_runtime::identity::ActivityAuthority;
use identity_fixture::{OTHER_PROJECT, OWNER_ID, PROJECT, sign_command};
use reqwest::StatusCode;
use scenario::{Scenario, TASK};
use serde_json::{Value, json};

#[test]
fn provider_operability_routes_are_registered_for_clients() {
    let routes = deployment_routes().unwrap();
    for (method, path) in [
        ("GET", "/v1/queries/delivery_host_status"),
        ("POST", "/v1/commands/connection_allow"),
        ("POST", "/v1/commands/connection_revoke"),
    ] {
        let route = routes
            .iter()
            .find(|route| route.method == method && route.path == path)
            .unwrap_or_else(|| panic!("missing {method} {path}"));
        assert_eq!(route.access, Access::Client);
    }
}

#[tokio::test]
async fn owner_provider_status_is_scoped_and_redacts_host_evidence() {
    let h = Scenario::with_scope("codex_desktop").await;
    h.seed_delivery().await;
    let target = h.address(1, 1);
    let data = proved(
        h.host_status(PROJECT, &target, &h.fixture.owner.access_token)
            .await,
    );
    assert_eq!(data["task_id"], TASK);
    assert_eq!(data["session_id"], h.worker.issuer_id);
    assert_eq!(data["authorization_generation"], "1");
    assert_eq!(data["readiness"], "unknown");
    assert_eq!(data["missing_capability"], "current_host_readiness");
    assert_eq!(data["last_host_observation"]["status"], "provider_accepted");
    assert!(data["last_host_observation"]["observed_at"].is_string());
    assert!(!data.to_string().contains("private-fixture-effect"));
    assert!(!data.to_string().contains("private-fixture-note"));

    let stale = h.address(1, 2);
    refused(
        h.host_status(PROJECT, &stale, &h.fixture.owner.access_token)
            .await,
        "SESSION_TARGET_CHANGED",
    );
    refused(
        h.host_status(OTHER_PROJECT, &target, &h.fixture.owner.access_token)
            .await,
        "SESSION_TARGET_CHANGED",
    );
    let (status, _) = h
        .host_status(PROJECT, &target, &h.worker.access_token)
        .await;
    assert!(status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn owner_disconnect_replays_and_allow_requires_verified_bootstrap() {
    let h = Scenario::new().await;
    h.seed_attempt(false).await;
    let original = h.address(1, 1);
    let signed = sign_command(&h.fixture, "connection_revoke", Some(PROJECT), &original).await;
    let revoked = proved(
        h.signed(PROJECT, "connection_revoke", &original, &signed)
            .await,
    );
    assert_eq!(revoked["pending_attempt_ids"], json!([]));
    assert_eq!(revoked["released_attempt_ids"], json!(["attempt"]));
    assert_eq!(revoked["authorization_generation"], "2");
    let replay = proved(
        h.signed(PROJECT, "connection_revoke", &original, &signed)
            .await,
    );
    assert_eq!(replay, revoked);
    let sessions = h.session_rows(&h.fixture.owner.access_token).await;
    assert_eq!(sessions[0]["state"], "revoked");
    assert_eq!(sessions[0]["owner_revoked"], true);
    assert_eq!(sessions[0]["role"], "worker");
    assert_eq!(sessions[0]["installation"], h.binding.native_installation);
    h.assert_old_token_fenced().await;
    assert!(h.reenroll().await.is_err());

    let allowed = proved(
        h.owner_call(PROJECT, "connection_allow", &h.address(2, 2))
            .await,
    );
    assert_eq!(allowed["state"], "reconnect_pending");
    assert_eq!(allowed["authorization_generation"], "2");
    let pending = h.session_rows(&h.fixture.owner.access_token).await;
    assert_eq!(pending[0]["state"], "reconnect_pending");
    assert_eq!(pending[0]["owner_reconnect_allowed"], true);
    h.assert_old_token_fenced().await;

    let fresh = h.reenroll().await.unwrap();
    assert_eq!(fresh.issuer_id, h.worker.issuer_id);
    assert!(
        h.fixture
            .service
            .authenticate(&fresh.access_token, Audience::Agent)
            .await
            .is_ok()
    );
    h.assert_old_token_fenced().await;
}

#[tokio::test]
async fn owner_connection_refuses_foreign_stale_and_live_source_attempts() {
    let h = Scenario::new().await;
    h.seed_attempt(true).await;
    let exact = h.address(1, 1);
    for (project, field, value) in [
        (OTHER_PROJECT, "task_id", json!(TASK)),
        (PROJECT, "installation", json!("other-installation")),
        (PROJECT, "expected_revision", json!(2)),
        (PROJECT, "authorization_generation", json!("2")),
    ] {
        let mut wrong = exact.clone();
        wrong[field] = value;
        refused(
            h.owner_call(project, "connection_revoke", &wrong).await,
            "SESSION_TARGET_CHANGED",
        );
    }
    sqlx::query(
        "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities)
         VALUES($1,$2,1,'[]')",
    )
    .bind(OTHER_PROJECT)
    .bind(&h.worker.issuer_id)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
    refused(
        h.owner_call(PROJECT, "connection_revoke", &exact).await,
        "SESSION_TARGET_CHANGED",
    );
    sqlx::query(
        "UPDATE checklist.project_grants SET revoked_at=now() WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(OTHER_PROJECT)
    .bind(&h.worker.issuer_id)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
    let revoked = proved(h.owner_call(PROJECT, "connection_revoke", &exact).await);
    assert_eq!(revoked["pending_attempt_ids"], json!(["attempt"]));
    assert_eq!(revoked["released_attempt_ids"], json!([]));
    refused(
        h.owner_call(PROJECT, "connection_allow", &h.address(2, 2))
            .await,
        "RECOVERY_REQUIRED",
    );
    let (state, token_retained): (String, bool) = sqlx::query_as(
        "SELECT state,token_verifier IS NOT NULL FROM checklist.attempts WHERE project_id=$1 AND id='attempt'",
    ).bind(PROJECT).fetch_one(&h.fixture.pool).await.unwrap();
    assert_eq!(state, "active");
    assert!(!token_retained);
}

#[tokio::test]
async fn owner_disconnect_reports_unproved_retained_attempts() {
    let h = Scenario::new().await;
    h.seed_attempt(false).await;
    sqlx::query(
        "UPDATE checklist.attempts SET details=details-'installation'
         WHERE project_id=$1 AND id='attempt'",
    )
    .bind(PROJECT)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
    let revoked = proved(
        h.owner_call(PROJECT, "connection_revoke", &h.address(1, 1))
            .await,
    );
    assert_eq!(revoked["released_attempt_ids"], json!([]));
    assert_eq!(revoked["pending_attempt_ids"], json!(["attempt"]));
    assert_eq!(revoked["authorization_generation"], "2");
    h.assert_old_token_fenced().await;
    let revision: i64 = sqlx::query_scalar(
        "SELECT revision::bigint FROM checklist.attempts WHERE project_id=$1 AND id='attempt' AND state='active'",
    ).bind(PROJECT).fetch_one(&h.fixture.pool).await.unwrap();
    assert_eq!(revision, 1);
    refused(
        h.owner_call(PROJECT, "connection_allow", &h.address(2, 2))
            .await,
        "RECOVERY_REQUIRED",
    );
}

#[tokio::test]
async fn owner_delivery_events_address_exact_tickets_and_resolutions() {
    let h = Scenario::new().await;
    h.seed_delivery().await;
    sqlx::query(
        "UPDATE checklist.project_grants SET revoked_at=now() WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(OTHER_PROJECT)
    .bind(OWNER_ID)
    .execute(&h.fixture.pool)
    .await
    .unwrap();

    let store = &h.fixture.store;
    let owner =
        ActivityAuthority::new(h.fixture.service.clone(), &h.fixture.owner.access_token).unwrap();
    let worker = ActivityAuthority::new(h.fixture.service.clone(), &h.worker.access_token).unwrap();
    let key = CursorKey::new(1, [65; 32]);
    let (owner_start, ()) = store
        .activity_bootstrap(&owner, &key, async |_, _| Ok(()))
        .await
        .unwrap();
    let (worker_start, ()) = store
        .activity_bootstrap(&worker, &key, async |_, _| Ok(()))
        .await
        .unwrap();

    h.publish_delivery_issue().await;
    let pending = store
        .activity_events(&owner, &key, Start::Resume(&owner_start))
        .await
        .unwrap();
    assert!(!pending.body.contains(OTHER_PROJECT));
    let issue = delivery_in(&pending.body, "native_delivery_observed");
    assert_eq!(
        issue,
        json!({"project_id":PROJECT,"task_id":TASK,"message_id":"note",
        "delivery_id":"delivery","recipient_authorization_generation":"1","issue_state":"unavailable"})
    );
    let worker_events = store
        .activity_events(&worker, &key, Start::Resume(&worker_start))
        .await
        .unwrap();
    assert!(
        !worker_events
            .body
            .contains("recipient_authorization_generation")
    );
    assert!(!pending.body.contains("private-fixture"));

    proved(
        h.owner_call(PROJECT, "connection_revoke", &h.address(1, 1))
            .await,
    );
    let done = store
        .activity_events(&owner, &key, Start::Resume(&pending.cursor))
        .await
        .unwrap();
    let mut resolution = issue;
    resolution["issue_state"] = json!("clear");
    assert_eq!(
        delivery_in(&done.body, "message_delivery_fenced"),
        resolution
    );
}

fn delivery_in(frames: &str, kind: &str) -> Value {
    frames
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|event| event["kind"] == kind)
        .unwrap_or_else(|| panic!("missing {kind}"))["delivery"]
        .clone()
}

fn proved((status, body): (StatusCode, Value)) -> Value {
    assert_eq!(status, StatusCode::OK, "{body}");
    body["data"].clone()
}

fn refused((status, body): (StatusCode, Value), code: &str) {
    assert!(status.is_client_error(), "{status} {body}");
    assert_eq!(body["error"]["code"], code, "{body}");
}
