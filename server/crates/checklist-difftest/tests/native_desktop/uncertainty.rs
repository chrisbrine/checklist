use super::{Case, DesktopProvider, PROJECT, delivery};
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) async fn assert_claude_observation_uncertainty(receipt: Value) {
    let case = Case::new(DesktopProvider::Claude, true).await;
    let note = case.note(true).await;
    let job = case.lease(json!({"action":"claim"})).await;
    let intent = case.admit(&job).await;
    let result = json!({"kind":"uncertain","receipt":receipt});
    let transport = establish_transport(&case, &job, &intent, &result).await;

    assert_wrong_intent_rejected(&case, &job, &intent, &result).await;
    assert_uncertainty_accepted(&case, &job, &intent, &result).await;
    let revision =
        assert_stable_receipt(&case, &note, &job, &intent, &result, (&receipt, transport)).await;
    assert_eq!(
        case.delivery_state(delivery(&note)).await,
        ("queued".into(), Some("transport_written".into()), false)
    );
    assert_received_uncertainty(&case, &note).await;
    if receipt.get("host_status").is_some() {
        assert_reply_failure_recorded(
            &case,
            &note,
            &job,
            &intent,
            FailureRecord {
                result,
                receipt,
                revision,
            },
        )
        .await;
    }
}

async fn establish_transport(case: &Case, job: &Value, intent: &Value, result: &Value) -> Value {
    let transport = json!({"kind":"transport_written"});
    assert_eq!(case.record(job, intent, result.clone()).await.0, 409);
    let (code, response) = case.record(job, intent, transport.clone()).await;
    assert_eq!(code, 200, "{response}");

    transport
}

async fn assert_uncertainty_accepted(case: &Case, job: &Value, intent: &Value, result: &Value) {
    let (code, response) = case.record(job, intent, result.clone()).await;
    assert_eq!(
        code, 200,
        "the observation failure needs its own receipt: {response}"
    );
    assert_eq!(response["data"]["recorded"], true);
}

async fn assert_wrong_intent_rejected(case: &Case, job: &Value, intent: &Value, result: &Value) {
    let mut wrong_lease = job.clone();
    wrong_lease["lease"] = json!(Uuid::new_v4());
    assert_eq!(
        case.record(&wrong_lease, intent, result.clone()).await.0,
        409
    );
    assert_eq!(
        case.record(job, &json!(Uuid::new_v4()), result.clone())
            .await
            .0,
        409
    );
    let mut wrong_delivery = job.clone();
    wrong_delivery["delivery_id"] = json!(Uuid::new_v4());
    assert_eq!(
        case.record(&wrong_delivery, intent, result.clone()).await.0,
        409
    );
    let mut invalid = result.clone();
    invalid["receipt"]["attempts"] = json!(2);
    assert_eq!(case.record(job, intent, invalid).await.0, 400);
    let mut stale = result.clone();
    stale["receipt"]["route_generation"] = json!("2");
    assert_eq!(case.record(job, intent, stale).await.0, 409);
}

async fn snapshot(case: &Case, note: &Value) -> (i64, Value, bool) {
    sqlx::query_as::<_, (i64, Value, bool)>(
        "SELECT d.revision::bigint,d.details,COALESCE(m.details->'reply_used'='true'::jsonb,false)
         FROM checklist.deliveries d JOIN checklist.messages m
           ON (m.project_id,m.id)=(d.project_id,d.message_id)
         WHERE d.project_id=$1 AND d.id=$2",
    )
    .bind(PROJECT)
    .bind(delivery(note).as_str().unwrap())
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap()
}

async fn assert_stable_receipt(
    case: &Case,
    note: &Value,
    job: &Value,
    intent: &Value,
    result: &Value,
    transport_receipt: (&Value, Value),
) -> i64 {
    let (receipt, transport) = transport_receipt;
    let (revision, details, reply_used) = snapshot(case, note).await;
    assert_eq!(details["desktop_relay_result"], transport);
    assert_eq!(details["transport_receipt"], *receipt);
    assert!(details.get("host_status").is_none());
    assert!(!reply_used);
    assert_eq!(case.record(job, intent, result.clone()).await.0, 200);
    assert_eq!(case.record(job, intent, transport).await.0, 200);
    assert_conflicting_receipt_refused(case, job, intent, result, receipt).await;
    assert_eq!(snapshot(case, note).await, (revision, details, reply_used));
    revision
}

async fn assert_conflicting_receipt_refused(
    case: &Case,
    job: &Value,
    intent: &Value,
    result: &Value,
    receipt: &Value,
) {
    let mut conflicting = result.clone();
    if receipt.get("host_status").is_some() {
        conflicting["receipt"]["host_status"] = json!("expired");
        assert_eq!(case.record(job, intent, conflicting).await.0, 409);
    } else {
        conflicting["receipt"]["host_status"] = Value::Null;
        assert_eq!(case.record(job, intent, conflicting).await.0, 400);
    }
}

async fn assert_received_uncertainty(case: &Case, note: &Value) {
    let received = checklist_store_runtime::agents::received(
        case.fixture.service.clone(),
        &case.fixture.owner.access_token,
        &case.target.session_id,
        &checklist_store_agent_service::agents::ReceivedQuery {
            project_id: Some(PROJECT.into()),
            limit: None,
            cursor: None,
            message_id: None,
        },
        &[1; 32],
    )
    .await
    .unwrap();
    let row = received.data["items"]
        .as_array()
        .expect("Received items")
        .iter()
        .find(|row| row["message_id"] == note["id"])
        .expect("the original delivery appears in Received");
    assert_eq!(row["receipt"]["state"], "delivery_uncertain");
    assert_eq!(row["receipt"]["transport_outcome"], "delivered");
    assert_eq!(row["received"], false);
}

struct FailureRecord {
    result: Value,
    receipt: Value,
    revision: i64,
}

async fn assert_reply_failure_recorded(
    case: &Case,
    note: &Value,
    job: &Value,
    intent: &Value,
    failure: FailureRecord,
) {
    let FailureRecord {
        result,
        receipt,
        revision,
    } = failure;
    let reply_failure = json!({
        "stage":"native_reply_record_failed","failed_write":"native_reply_record",
        "attempts":3,"route_generation":"1"
    });
    assert_eq!(
        case.record(
            job,
            intent,
            json!({"kind":"uncertain","receipt":reply_failure})
        )
        .await
        .0,
        200
    );
    assert_eq!(case.record(job, intent, result).await.0, 200);
    let (after, details, _) = snapshot(case, note).await;
    assert_eq!(after, revision + 1);
    assert_eq!(details["transport_receipt"], reply_failure);
    assert_eq!(
        details["claude_observation_failures"]["delivery_host_status"],
        receipt
    );
    assert_eq!(
        details["claude_observation_failures"]["native_reply_record"],
        reply_failure
    );
}
