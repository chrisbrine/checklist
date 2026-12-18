#[path = "wake_context_case.rs"]
mod wake_context_case;

use super::{Case, DesktopProvider, TASK, case::approve_machine, delivery};
use crate::identity_fixture::{Key, PROJECT, native_binding};
use checklist_store_runtime::identity::{CommunicationProjection, CommunicationRead};
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

#[tokio::test]
async fn mac_delivery_hint_claims_only_its_exact_committed_note() {
    let case = Case::new(DesktopProvider::Codex, true).await;
    assert!(case.lease(json!({"action":"activate"})).await.is_null());
    let access = &case.machine.access_token;
    let service = case.fixture.service.access_handle();
    let (scope, before) = service.delivery_hint_page(access, None).await.unwrap();
    assert!(
        service
            .delivery_hint_page(&case.agent.access_token, None)
            .await
            .is_err()
    );
    let first = case.note(false).await;
    let second = case.note(false).await;
    let (_, page) = service
        .delivery_hint_page(access, Some((&scope, before.checkpoint)))
        .await
        .unwrap();
    let [(seq, first_hint)] = page.hints.as_slice() else {
        panic!("expected one exact hint")
    };
    assert_desktop_frame(&case, &first, first_hint.payload()).await;
    let witnesses = [first_hint.authority.clone()];
    service
        .check_delivery_hint_transport(access, &scope, &witnesses)
        .await
        .unwrap();
    let (_, page) = service
        .delivery_hint_page(access, Some((&scope, *seq)))
        .await
        .unwrap();
    assert_eq!(page.hints[0].1.message_id, second["id"].as_str().unwrap());
    let job = case
        .lease(json!({"action":"claim_hint","message_id":second["id"]}))
        .await;
    assert_eq!(job["delivery_id"], *delivery(&second));
    let other = case
        .lease(json!({"action":"claim_hint","message_id":Uuid::new_v4()}))
        .await;
    assert!(other.is_null());
    sqlx::query(
        "UPDATE checklist.identity_workspace_capabilities SET capabilities='[]'::jsonb
         WHERE workspace_id=(SELECT workspace_id FROM checklist.identity_broker_sessions WHERE session_id=$1)",
    )
    .bind(&case.target.session_id)
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    let (_, revoked) = service
        .delivery_hint_page(access, Some((&scope, before.checkpoint)))
        .await
        .unwrap();
    assert!(revoked.hints.is_empty());
    assert!(
        service
            .check_delivery_hint_transport(access, &scope, &witnesses)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn transport_check_preserves_admission_token_revocation_and_primary_fences() {
    let case = Case::new(DesktopProvider::Codex, true).await;
    let access = &case.machine.access_token;
    let service = case.fixture.service.access_handle();
    let (scope, before) = service.delivery_hint_page(access, None).await.unwrap();
    let _note = case.note(false).await;
    let (_, page) = service
        .delivery_hint_page(access, Some((&scope, before.checkpoint)))
        .await
        .unwrap();
    let witnesses = [page.hints[0].1.authority.clone()];

    // Exclusive ADMISSION_LOCK (recover_owner / fence) must still serialize transport checks.
    let maint_primary = checklist_store_core::Primary::for_verified_primary(
        case.fixture.pool.clone(),
        case.fixture.store.identity(),
    );
    let (maint_tx, _) = maint_primary.begin_maintenance(None).await.unwrap();
    assert!(
        service
            .check_delivery_hint_transport(access, &scope, &witnesses)
            .await
            .is_err()
    );
    maint_tx.rollback().await.unwrap();

    // Token revocation and primary block must both fail closed immediately.
    let token_id: Uuid = access.split('.').nth(2).unwrap().parse().unwrap();
    sqlx::query("UPDATE checklist.auth_tokens SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(token_id)
        .execute(&case.fixture.pool)
        .await
        .unwrap();
    assert!(
        service
            .check_delivery_hint_transport(access, &scope, &witnesses)
            .await
            .is_err()
    );
    sqlx::query("UPDATE checklist.auth_tokens SET revoked_at=NULL WHERE id=$1")
        .bind(token_id)
        .execute(&case.fixture.pool)
        .await
        .unwrap();
    service
        .check_delivery_hint_transport(access, &scope, &witnesses)
        .await
        .unwrap();

    case.fixture.service.block_primary();
    assert!(
        service
            .check_delivery_hint_transport(access, &scope, &witnesses)
            .await
            .is_err()
    );
}

async fn assert_desktop_frame(case: &Case, note: &Value, frame: Value) {
    assert_eq!(
        frame,
        json!({"recipient_session_id":case.target.session_id,"message_id":note["id"]})
    );
    let (route, body) = result_request(case, note, json!({"kind":"relayed"}));
    assert_eq!(case.request(&route, body).await.0, 403);
}

#[tokio::test]
async fn mac_inactive_hint_never_admits_a_provider_effect() {
    let case = Case::new(DesktopProvider::Claude, true).await;
    let note = case.note(false).await;
    let message = note["id"].as_str().unwrap().parse().unwrap();
    let session = case.target.session_id.parse().unwrap();
    let service = case.fixture.service.access_handle();
    let access = &case.machine.access_token;
    assert!(
        service
            .inactive_delivery_hint(access, Uuid::new_v4(), message)
            .await
            .is_err()
    );
    assert!(
        service
            .inactive_delivery_hint(&case.agent.access_token, session, message)
            .await
            .is_err()
    );
    service
        .inactive_delivery_hint(access, session, message)
        .await
        .unwrap();
    service
        .inactive_delivery_hint(access, session, message)
        .await
        .unwrap();
    assert_eq!(case.delivery_state(delivery(&note)).await.0, "queued");
    let job = case
        .lease(json!({"action":"claim_hint","message_id":message}))
        .await;
    assert_eq!(job["delivery_id"], *delivery(&note));
}

#[tokio::test]
async fn container_delivery_hint_reaches_only_its_container_issuer() {
    container_hint(DesktopProvider::Claude, "claude_container", Some(TASK)).await;
    container_hint(DesktopProvider::Codex, "codex_container", None).await;
    container_hint(DesktopProvider::Gemini, "gemini_container", Some(TASK)).await;
}

async fn container_hint(provider: DesktopProvider, scope: &str, task: Option<&str>) {
    let scoped = |binding: &mut checklist_domain::identity::BrokerBinding| {
        binding.binding_scope = scope.to_owned();
    };
    let case = Case::with_binding(provider, true, true, Key::new(), scoped).await;
    let access = &case.machine.access_token;
    let service = case.fixture.service.access_handle();
    let (hint_scope, before) = service.delivery_hint_page(access, None).await.unwrap();
    let mut other_binding = native_binding();
    other_binding.workspace_id = "other-container-root".into();
    other_binding.provider = provider.name().into();
    other_binding.binding_scope = scope.into();
    let other = approve_machine(
        &case.fixture,
        "other-container",
        &Key::new(),
        &other_binding,
    )
    .await;
    let (other_scope, other_before) = service
        .delivery_hint_page(&other.access_token, None)
        .await
        .unwrap();
    let note = case.note_on(task, false).await;
    let after = Some((&hint_scope, before.checkpoint));
    let (_, page) = service.delivery_hint_page(access, after).await.unwrap();
    let [(_, hint)] = page.hints.as_slice() else {
        panic!("expected one container hint for {scope}")
    };
    let key = task.map(|_| "D-1");
    assert_wake(&case, &note, hint.payload(), key).await;
    let (_, foreign) = service
        .delivery_hint_page(
            &other.access_token,
            Some((&other_scope, other_before.checkpoint)),
        )
        .await
        .unwrap();
    assert!(foreign.hints.is_empty());
    assert_container_inactive(&case, &note).await;
    assert_container_result(&case, &other.access_token, &note).await;
}

async fn assert_container_inactive(case: &Case, note: &Value) {
    let message: Uuid = note["id"].as_str().unwrap().parse().unwrap();
    let session = case.target.session_id.parse().unwrap();
    let access = &case.machine.access_token;
    let agent = &case.agent.access_token;
    let service = case.fixture.service.access_handle();
    service
        .inactive_delivery_hint(access, session, message)
        .await
        .unwrap();
    let refused = service
        .inactive_delivery_hint(agent, session, message)
        .await;
    assert!(refused.is_err());
    assert_eq!(case.delivery_state(delivery(note)).await.0, "queued");
    // The desktop lease route stays closed to a container session.
    let lease = json!({"action":"claim_hint","message_id":message});
    let body = json!({"target":case.target,"lease":lease});
    let (status, _) = case.request("deliveries/lease", body).await;
    assert_ne!(status, 200);
}

async fn assert_wake(case: &Case, note: &Value, frame: Value, key: Option<&str>) {
    let created: OffsetDateTime = sqlx::query_scalar(
        "SELECT created_at FROM checklist.messages WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(note["id"].as_str().unwrap())
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap();
    let wire_time = frame["wake"]["created_at"].as_str().unwrap();
    assert!(wire_time.ends_with('Z'));
    assert_eq!(OffsetDateTime::parse(wire_time, &Rfc3339).unwrap(), created);
    assert_eq!(
        frame,
        json!({
            "recipient_session_id":case.target.session_id,"message_id":note["id"],
            "wake":{"delivery_id":delivery(note),"recipient_generation":case.target.recipient_generation,
                "created_at":wire_time,"ticket_key":key}
        })
    );
}

fn result_request(case: &Case, note: &Value, result: Value) -> (String, Value) {
    let route = format!("deliveries/{}/result", delivery(note).as_str().unwrap());
    let body = json!({"recipient_session_id":case.target.session_id,
        "recipient_generation":case.target.recipient_generation,"container_result":result});
    (route, body)
}

async fn assert_container_result(case: &Case, other: &str, note: &Value) {
    let (route, body) = result_request(
        case,
        note,
        json!({"kind":"refused","reason":"no_host_route"}),
    );
    assert_result_rejections(case, other, &route, &body).await;

    let (status, refused) = case.request(&route, body.clone()).await;
    assert_eq!(status, 200, "{refused}");
    assert_eq!(
        refused["data"]["route_receipt"],
        json!({
            "route":"t3_thread_send","result":"refused","reason":"no_host_route",
        })
    );
    let saved: Value = sqlx::query_scalar(
        "SELECT details->'transport_receipt' FROM checklist.deliveries WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(delivery(note).as_str().unwrap())
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap();
    assert_eq!(saved, refused["data"]["route_receipt"]);
    if matches!(
        case.target.provider,
        DesktopProvider::Claude | DesktopProvider::Gemini
    ) {
        assert_relayed(case, note, &route, body).await;
    }
    let (state, _, acked) = case.delivery_state(delivery(note)).await;
    assert_eq!(state, "queued");
    assert!(!acked);
}

async fn assert_result_rejections(case: &Case, other: &str, route: &str, body: &Value) {
    assert_eq!(case.post(route, other, body).await.0, 403);
    let mut stale = body.clone();
    stale["recipient_generation"] = json!(case.target.recipient_generation + 1);
    assert_eq!(case.request(route, stale).await.0, 403);
    let mut malformed = body.clone();
    malformed["container_result"]["reason"] = json!("arbitrary host text");
    assert_eq!(case.request(route, malformed).await.0, 400);
}

async fn assert_relayed(case: &Case, note: &Value, route: &str, refused: Value) {
    let (_, body) = result_request(case, note, json!({"kind":"relayed"}));
    let expected = json!({"route":"t3_thread_send","result":"relayed"});
    for result in [body.clone(), body, refused] {
        let (status, recorded) = case.request(route, result).await;
        assert_eq!(status, 200, "{recorded}");
        assert_eq!(recorded["data"]["route_receipt"], expected);
    }
    let read = case
        .fixture
        .service
        .communication_read(
            &case.fixture.owner.access_token,
            CommunicationRead::Deliveries {
                project: PROJECT,
                message: note["id"].as_str().unwrap(),
                task: Some(TASK),
                triage: None,
            },
        )
        .await
        .unwrap();
    let CommunicationProjection::Json(read) = read else {
        panic!("expected delivery receipts")
    };
    let saved = &read["deliveries"][0];
    assert_eq!(saved["route_receipt"], expected);
    assert_eq!(saved["state"], "queued");
    assert_eq!(saved["external_outcome"], "never_dispatched");
}
