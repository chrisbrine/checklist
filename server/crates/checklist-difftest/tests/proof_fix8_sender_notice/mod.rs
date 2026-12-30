//! Definitive desktop relay results and the original sender's scoped notice.
pub(crate) use checklist_difftest_support::identity as fixtures;
#[path = "fixture.rs"]
mod support;
#[path = "ticketless.rs"]
mod ticketless;

use checklist_store_core::{AuthError, Error};
use checklist_store_native_service::desktop_observations::{
    ClaudeStatus, DesktopProvider, FailedObservationWrite, ObservationFailureReceipt, RelayResult,
};
use fixtures::PROJECT;
use serde_json::json;
use support::{Case, Endpoint, ResultState, string};

#[checklist_test_pg::pg_test]
async fn codex_refusal_notifies_only_original_sender() {
    assert_refusal(DesktopProvider::Codex, DesktopProvider::Claude).await;
}

#[checklist_test_pg::pg_test]
async fn claude_refusal_notifies_only_original_sender() {
    assert_refusal(DesktopProvider::Claude, DesktopProvider::Codex).await;
}

async fn assert_refusal(provider: DesktopProvider, return_route: DesktopProvider) {
    let case = Case::new(provider, return_route).await;
    let original = case.send(Some(&case.recipient)).await;
    let admission = case.admit(&case.recipient, &original["id"]).await;
    assert_eq!(
        admission.delivery.to_string(),
        original["deliveries"][0]["id"]
    );
    admission.record(RelayResult::Refused).await.unwrap();
    assert_eq!(admission.state().await, ResultState::refused("queued"));
    let notice = case.exact_notice(&original["id"]).await;
    assert_eq!(
        notice["recipient_session_id"],
        case.recipient.target.session_id
    );
    let queued = case.claim(&case.sender).await;
    assert_eq!(queued["message_id"], notice["id"]);
    assert_eq!(queued["origin"], "system");
    assert_eq!(queued["reply_allowed"], false);
}

#[checklist_test_pg::pg_test]
async fn replay_conflict_and_invalid_result_leave_exactly_one_notice() {
    let case = Case::claude().await;
    let original = case.send(Some(&case.recipient)).await;
    let admission = case.admit(&case.recipient, &original["id"]).await;
    assert!(matches!(
        admission
            .record(RelayResult::ProviderAccepted { item_id: None })
            .await,
        Err(AuthError::Store(Error::InvalidInput))
    ));
    assert_eq!(admission.state().await, ResultState::unknown());
    assert_eq!(case.notice_count().await, 0);
    let recorded = admission.record(RelayResult::Refused).await.unwrap();
    assert_eq!(
        admission.record(RelayResult::Refused).await.unwrap(),
        recorded
    );
    assert!(matches!(
        admission
            .record(RelayResult::Uncertain { receipt: None })
            .await,
        Err(AuthError::Store(Error::Conflict))
    ));
    assert_eq!(admission.state().await, ResultState::refused("queued"));
    case.exact_notice(&original["id"]).await;
}

#[checklist_test_pg::pg_test]
async fn result_failure_rolls_back_notice_and_result_then_retry_queues_one() {
    let case = Case::claude().await;
    let original = case.send(Some(&case.recipient)).await;
    let admission = case.admit(&case.recipient, &original["id"]).await;
    sqlx::query(
        "ALTER TABLE checklist.deliveries ADD CONSTRAINT fixture_reject_notice_result
         CHECK (details->>'native_sender_notice' IS DISTINCT FROM 'queued')",
    )
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    assert!(matches!(
        admission.record(RelayResult::Refused).await,
        Err(AuthError::Store(Error::Database(_)))
    ));
    assert_eq!(admission.state().await, ResultState::unknown());
    assert_eq!(case.notice_count().await, 0);
    sqlx::query("ALTER TABLE checklist.deliveries DROP CONSTRAINT fixture_reject_notice_result")
        .execute(&case.fixture.pool)
        .await
        .unwrap();
    admission.record(RelayResult::Refused).await.unwrap();
    case.exact_notice(&original["id"]).await;
}

#[checklist_test_pg::pg_test]
async fn refusing_two_copies_of_one_message_queues_one_notice() {
    let case = Case::claude().await;
    let other = Endpoint::enroll(&case.fixture, "notice-other", DesktopProvider::Claude).await;
    case.route_to_two(&other).await;
    let original = case.send(None).await;
    assert_eq!(original["deliveries"].as_array().unwrap().len(), 2);
    let first = case.admit(&case.recipient, &original["id"]).await;
    let second = case.admit(&other, &original["id"]).await;
    let (left, right) = tokio::join!(
        first.record(RelayResult::Refused),
        second.record(RelayResult::Refused),
    );
    left.unwrap();
    right.unwrap();
    let notice = case.exact_notice(&original["id"]).await;
    let (winner, duplicate) = if notice["recipient_session_id"] == case.recipient.target.session_id
    {
        (first, second)
    } else {
        assert_eq!(notice["recipient_session_id"], other.target.session_id);
        (second, first)
    };
    assert_eq!(winner.state().await, ResultState::refused("queued"));
    assert_eq!(
        duplicate.state().await,
        ResultState::refused("already_queued")
    );
}

#[checklist_test_pg::pg_test]
async fn native_success_and_uncertainty_do_not_notify() {
    for (provider, success) in [
        (
            DesktopProvider::Codex,
            RelayResult::ProviderAccepted {
                item_id: Some("fixture-item".into()),
            },
        ),
        (DesktopProvider::Claude, RelayResult::TransportWritten),
    ] {
        let case = Case::new(provider, DesktopProvider::Claude).await;
        let original = case.send(Some(&case.recipient)).await;
        let uncertain = case.admit(&case.recipient, &original["id"]).await;
        uncertain
            .record(RelayResult::Uncertain { receipt: None })
            .await
            .unwrap();
        assert_eq!(
            uncertain.state().await,
            ResultState::recorded("unknown", "uncertain")
        );
        let original = case.send(Some(&case.recipient)).await;
        let delivered = case.admit(&case.recipient, &original["id"]).await;
        let response = delivered.record(success).await.unwrap();
        assert_eq!(
            delivered.state().await,
            ResultState::recorded("delivered", string(&response["push_state"]))
        );
        assert_eq!(case.notice_count().await, 0);
    }
}

#[checklist_test_pg::pg_test]
async fn claude_observation_failures_after_write_do_not_notify() {
    let case = Case::claude().await;
    let original = case.send(Some(&case.recipient)).await;
    let admission = case.admit(&case.recipient, &original["id"]).await;
    admission
        .record(RelayResult::TransportWritten)
        .await
        .unwrap();
    for receipt in [
        ObservationFailureReceipt::HostStatusRecordFailed {
            failed_write: FailedObservationWrite::DeliveryHostStatus,
            attempts: 3,
            route_generation: "1".into(),
            host_status: ClaudeStatus::Refused,
        },
        ObservationFailureReceipt::NativeReplyRecordFailed {
            failed_write: FailedObservationWrite::NativeReplyRecord,
            attempts: 3,
            route_generation: "1".into(),
        },
    ] {
        admission
            .record(RelayResult::Uncertain {
                receipt: Some(receipt),
            })
            .await
            .unwrap();
    }
    assert_eq!(
        admission.state().await,
        ResultState::recorded("delivered", "transport_written")
    );
    assert_eq!(case.notice_count().await, 0);
}

#[checklist_test_pg::pg_test]
async fn changed_sender_generation_and_grant_each_suppress_notice() {
    for generation in [true, false] {
        let case = Case::claude().await;
        let original = case.send(Some(&case.recipient)).await;
        let admission = case.admit(&case.recipient, &original["id"]).await;
        case.rotate_sender(generation).await;
        admission.record(RelayResult::Refused).await.unwrap();
        assert_eq!(
            admission.state().await,
            ResultState::refused("sender_authority_changed")
        );
        assert_eq!(case.notice_count().await, 0);
    }
}

#[checklist_test_pg::pg_test]
async fn revoked_sender_and_historical_send_each_suppress_notice() {
    let case = Case::claude().await;
    let original = case.send(Some(&case.recipient)).await;
    let historical = case.admit(&case.recipient, &original["id"]).await;
    sqlx::query("UPDATE checklist.deliveries SET details=details-'native_sender' WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(historical.delivery.to_string()).execute(&case.fixture.pool).await.unwrap();
    historical.record(RelayResult::Refused).await.unwrap();
    assert_eq!(
        historical.state().await,
        ResultState::refused("missing_sender_fence")
    );
    let original = case.send(Some(&case.recipient)).await;
    let revoked = case.admit(&case.recipient, &original["id"]).await;
    sqlx::query("UPDATE checklist.project_grants SET revoked_at=clock_timestamp() WHERE project_id=$1 AND issuer_id=$2")
        .bind(PROJECT).bind(&case.sender.target.session_id).execute(&case.fixture.pool).await.unwrap();
    revoked.record(RelayResult::Refused).await.unwrap();
    assert_eq!(
        revoked.state().await,
        ResultState::refused("sender_inbox_unavailable")
    );
    assert_eq!(case.notice_count().await, 0);
}

#[checklist_test_pg::pg_test]
async fn refusing_a_system_notice_does_not_recurse() {
    let case = Case::claude().await;
    let original = case.send(Some(&case.recipient)).await;
    let admission = case.admit(&case.recipient, &original["id"]).await;
    admission.record(RelayResult::Refused).await.unwrap();
    let notice = case.exact_notice(&original["id"]).await;
    let returning = case.admit(&case.sender, &notice["id"]).await;
    returning.record(RelayResult::Refused).await.unwrap();
    assert_eq!(
        returning.state().await,
        ResultState::refused("ineligible_message")
    );
    assert_eq!(case.notice_count().await, 1);
    assert_eq!(case.claim(&case.recipient).await, json!(null));
}
