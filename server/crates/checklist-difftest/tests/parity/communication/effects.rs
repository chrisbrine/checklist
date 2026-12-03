use super::*;
use crate::identity_fixture::Key;
use checklist_store::identity::Credentials;
use reqwest::RequestBuilder;

pub(super) async fn run() {
    let baseline = crate::assembly::reference::fixture(
        "3E",
        include_str!("../../../fixtures/3E/scenarios.json"),
    );
    let server = Assembly::start().await;
    seed_project(&server).await;
    let ticket = queued_ticket(&server, "Desktop delivery outcomes").await;
    let (key, machine) = server
        .approve_machine_with_scope("3i-desktop-machine", None, CAPS, Some("codex_desktop"))
        .await;

    for (kind, outcome, push_state) in [
        ("refused", "definitively_refused", "unavailable"),
        ("uncertain", "unknown", "uncertain"),
        ("provider_accepted", "delivered", "provider_accepted"),
    ] {
        check_effect(
            &server,
            &key,
            &machine,
            &ticket,
            &baseline,
            (kind, outcome, push_state),
        )
        .await;
    }
}

const LEASE_ROUTE: &str = "/v1/host/deliveries/lease";

struct Effect {
    delivery: String,
    intent: String,
    intent_id: Uuid,
    lease: Value,
}

async fn check_effect(
    server: &Assembly,
    key: &Key,
    machine: &Credentials,
    ticket: &str,
    baseline: &Value,
    (kind, outcome, push_state): (&str, &str, &str),
) {
    let conversation = Uuid::new_v4().to_string();
    let mut attestation = binding("worker", &conversation, CAPS);
    attestation.binding_scope = "codex_desktop".to_owned();
    let worker = server.enroll(machine, key, &attestation).await;
    let target = json!({"project_id":PROJECT,"session_id":worker.issuer_id,
            "recipient_generation":worker.issuer_generation.parse::<i64>().unwrap(),
            "installation":attestation.native_installation,"conversation":conversation,"provider":"codex"});
    let post = |route: &str, value: Value| {
        server
            .request(Method::POST, route)
            .bearer_auth(&machine.access_token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(value.to_string())
    };
    let effect = admit_effect(server, post, &target, &worker, ticket, kind).await;
    let claim = || claim(post, &target);
    let admitted = effect.read(server).await;
    assert_eq!(
        admitted,
        (
            "queued".into(),
            "unknown".into(),
            "unknown".into(),
            false,
            1
        )
    );
    let (_, busy) = json_response(claim(), StatusCode::OK).await;
    assert_eq!(busy.get("data"), Some(&Value::Null));
    effect.report(post, &target, kind, push_state).await;
    assert_effect_outcome(server, &worker, baseline, &effect, kind, outcome).await;
    let (_, no_duplicate) = json_response(claim(), StatusCode::OK).await;
    assert_eq!(no_duplicate.get("data"), Some(&Value::Null));
    assert_eq!(effect.read(server).await.4, 1);
}

async fn assert_effect_outcome(
    server: &Assembly,
    worker: &Credentials,
    baseline: &Value,
    effect: &Effect,
    kind: &str,
    outcome: &str,
) {
    let stored = effect.read(server).await;
    assert_eq!(
        stored,
        ("queued".into(), outcome.into(), outcome.into(), false, 1)
    );
    assert_eq!(
        json!(stored.0 == "queued"),
        baseline["receipts"]["unknown_still_queued"]
    );
    if kind == "provider_accepted" {
        assert_eq!(
            json!(stored.0 == "queued"),
            baseline["receipts"]["accepted_still_queued"]
        );
        assert_acknowledged(server, baseline, worker, effect).await;
    }
}

fn claim(post: impl Fn(&str, Value) -> RequestBuilder, target: &Value) -> RequestBuilder {
    post(
        LEASE_ROUTE,
        json!({"target":target,"lease":{"action":"claim"}}),
    )
}

async fn admit_effect(
    server: &Assembly,
    post: impl Fn(&str, Value) -> RequestBuilder + Copy,
    target: &Value,
    worker: &Credentials,
    ticket: &str,
    kind: &str,
) -> Effect {
    let (_, empty) = json_response(claim(post, target), StatusCode::OK).await;
    assert_eq!(empty.get("data"), Some(&Value::Null));
    let note = owner_project_json(
        server,
        "message_send",
        &json!({
            "task_id":ticket,"body":format!("Synthetic desktop outcome {kind}"),
            "recipient":{"kind":"session","session_id":worker.issuer_id},
        }),
        StatusCode::OK,
    )
    .await;
    let message = note["data"]["id"].as_str().unwrap();
    let [delivery] = note["data"]["deliveries"].as_array().unwrap().as_slice() else {
        panic!("explicit desktop note must create one copy");
    };
    let delivery = delivery["id"].as_str().unwrap();
    super::super::delivery::assert_deliveries(server, message, "queued", &[(worker, "recipient")])
        .await;
    let (_, job) = json_response(claim(post, target), StatusCode::OK).await;
    let job = &job["data"];
    assert_eq!(job["delivery_id"], delivery);
    assert_eq!(job["message_id"], message);
    let admit = || {
        post(
            LEASE_ROUTE,
            json!({"target":target,"lease":{
                "action":"admit","delivery_id":delivery,"lease":job["lease"],
            }}),
        )
    };
    let (_, admitted) = json_response(admit(), StatusCode::OK).await;
    let intent = admitted["data"]["intent"]
        .as_str()
        .expect("durable effect intent");
    Effect {
        delivery: delivery.to_owned(),
        intent: intent.to_owned(),
        intent_id: Uuid::parse_str(intent).unwrap(),
        lease: job["lease"].clone(),
    }
}

impl Effect {
    async fn read(&self, server: &Assembly) -> (String, String, String, bool, i64) {
        sqlx::query_as::<_, (String, String, String, bool, i64)>(
            "SELECT d.state,d.external_outcome,a.outcome,d.acknowledged_at IS NOT NULL,
                    (SELECT count(*) FROM checklist.delivery_effect_attempts
                     WHERE project_id=$1 AND delivery_id=$2)
                 FROM checklist.deliveries d JOIN checklist.delivery_effect_attempts a
                  ON a.project_id=d.project_id AND a.delivery_id=d.id AND a.intent_id=$3
                 WHERE d.project_id=$1 AND d.id=$2",
        )
        .bind(PROJECT)
        .bind(&self.delivery)
        .bind(self.intent_id)
        .fetch_one(&server.db.pool)
        .await
        .unwrap()
    }

    async fn report(
        &self,
        post: impl Fn(&str, Value) -> RequestBuilder,
        target: &Value,
        kind: &str,
        push_state: &str,
    ) {
        let endpoint = format!("/v1/host/deliveries/{}/result", self.delivery);
        let result = match kind {
            "provider_accepted" => json!({"kind":kind,"item_id":"synthetic-test-effect"}),
            _ => json!({"kind":kind}),
        };
        let report = || {
            post(
                &endpoint,
                json!({"target":target,"effect":{
                    "lease":self.lease,"intent":self.intent,"result":result,
                }}),
            )
        };
        for _ in 0..2 {
            let (_, receipt) = json_response(report(), StatusCode::OK).await;
            assert_eq!(
                receipt["data"],
                json!({"recorded":true,"push_state":push_state})
            );
        }
    }
}

async fn assert_acknowledged(
    server: &Assembly,
    baseline: &Value,
    worker: &Credentials,
    effect: &Effect,
) {
    let mut mcp = Mcp::new(server.session(worker));
    let ack = mcp
        .exchange(call(
            9,
            "message_ack",
            json!({"project_id":PROJECT,"delivery_id":effect.delivery}),
            json!({}),
        ))
        .await;
    tool_data(&ack);
    let stored = effect.read(server).await;
    assert_eq!(json!(stored.0), baseline["receipts"]["acknowledged"]);
    assert!(stored.3);
}
