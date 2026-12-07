use super::{Case, DesktopProvider, delivery};
use serde_json::json;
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
    assert_eq!(first_hint.recipient_session_id, case.target.session_id);
    assert_eq!(first_hint.message_id, first["id"].as_str().unwrap());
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
