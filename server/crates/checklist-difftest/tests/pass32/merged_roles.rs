use super::*;
use serde_json::Value;

#[checklist_test_pg::pg_test]
async fn orchestrator_inherits_holder_duty() {
    check_merge(true).await;
}

#[checklist_test_pg::pg_test]
async fn holder_inherits_orchestration_duty() {
    check_merge(false).await;
}

async fn check_merge(to_coord: bool) {
    let env = Pass32Env::new().await;
    let (mut a, mut b, mut c) = env.mcps();
    let (attempt, token) = setup_triage_and_claim(&env, &mut a, &mut b).await;
    let ask = env.ok(&mut c, "message_send", json!({
        "project_id":PROJECT,"task_id":TASK_A1,"body":"Please answer separately.","expects_reply":true,
    })).await;
    let mid = &ask["data"]["id"];
    let (actor, sid, remaining) = if to_coord {
        (&mut b, &env.worker_b.issuer_id, "handler")
    } else {
        (&mut a, &env.worker_a.issuer_id, "triage_orchestrator")
    };
    let del = ask["data"]["deliveries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["recipient_session_id"] == *sid)
        .unwrap();
    env.ok(
        actor,
        "message_ack",
        json!({"project_id":PROJECT,"delivery_id":del["id"]}),
    )
    .await;
    transfer(&env, actor, to_coord, &attempt, &token).await;
    for (body, pending) in [("First reply", true), ("Second reply", false)] {
        env.ok(
            actor,
            "message_send",
            json!({"project_id":PROJECT,"task_id":TASK_A1,"reply_to":mid,"body":body}),
        )
        .await;
        assert_obligation(&env, actor, mid, &del["id"], remaining, pending).await;
    }
}

async fn transfer(env: &Pass32Env, actor: &mut Mcp, to_coord: bool, attempt: &str, token: &str) {
    if to_coord {
        let mut previous = env.mcp(&env.worker_a);
        let offer = env
            .ok(
                &mut previous,
                "work_handoff_offer",
                json!({
                    "project_id":PROJECT,"attempt_id":attempt,"claim_token":token,
                    "target_session_id":env.worker_b.issuer_id,"summary":"Please take over"
                }),
            )
            .await;
        env.ok(
            actor,
            "work_handoff_accept",
            json!({"project_id":PROJECT,"offer_id":offer["data"]["id"]}),
        )
        .await;
    } else {
        let list = env
            .ok(
                actor,
                "triage_list",
                json!({"project_id":PROJECT,"triage_id":TRIAGE_A}),
            )
            .await;
        env.ok(actor,"triage_orchestrate",json!({"project_id":PROJECT,"triage_id":TRIAGE_A,
            "action":"takeover","expected_revision":list["groups"][0]["revision"],"reason":"Take over coordination"
        })).await;
    }
}

async fn assert_obligation(
    env: &Pass32Env,
    actor: &mut Mcp,
    mid: &Value,
    delivery: &Value,
    role: &str,
    pending: bool,
) {
    let exact = env
        .ok(
            actor,
            "session_inbox",
            json!({"project_id":PROJECT,"delivery_id":delivery}),
        )
        .await;
    let item = &exact["item"];
    assert_eq!(item["delivery_count"], 1);
    assert_eq!(item["deliveries"][0]["state"], "acknowledged");
    assert_eq!(
        item["message"]["expected_response"]["answered_count"],
        if pending { 1 } else { 2 }
    );
    assert_eq!(
        item["action_reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("expects_reply")),
        pending
    );
    if pending {
        let duty = if role == "handler" {
            "ticket holder"
        } else {
            "Triage orchestrator"
        };
        assert!(
            item["next_actions"][0]["reason"]
                .as_str()
                .unwrap()
                .contains(duty)
        );
    }
    assert_inbox_and_work(env, actor, mid, delivery, role, pending).await;
}

async fn assert_inbox_and_work(
    env: &Pass32Env,
    actor: &mut Mcp,
    mid: &Value,
    delivery: &Value,
    role: &str,
    pending: bool,
) {
    let inbox = env
        .ok(
            actor,
            "session_inbox",
            json!({"project_id":PROJECT,"view":"actionable","action_types":["expects_reply"]}),
        )
        .await;
    assert_eq!(
        inbox["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|it| &it["message_id"] == mid),
        pending
    );
    let work = env
        .ok(actor, "my_work", json!({"project_id":PROJECT}))
        .await;
    let duties: Vec<_> = work["attention"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|it| &it["message_id"] == mid && it["kind"] == "expected_reply")
        .collect();
    assert_eq!(duties.len(), usize::from(pending));
    if pending {
        assert_eq!(duties[0]["responsible_role"], role);
        assert_eq!(&duties[0]["delivery_id"], delivery);
    }
}

#[checklist_test_pg::pg_test]
async fn repeated_holder_reply_cannot_answer_for_an_active_child() {
    let env = Pass32Env::new().await;
    let (mut holder, mut child, mut sender) = env.mcps();
    let (attempt, token) = env.claim_ticket(&mut holder, PROJECT, TASK_A1).await;
    let offer = env
        .ok(
            &mut holder,
            "work_delegate",
            json!({
                "project_id":PROJECT,"attempt_id":attempt,"claim_token":token,
                "child_session_id":env.worker_b.issuer_id,"brief":"Answer independently"
            }),
        )
        .await;
    env.ok(
        &mut child,
        "work_child_accept",
        json!({
            "project_id":PROJECT,"delegation_id":offer["data"]["id"]
        }),
    )
    .await;
    let ask = env.ok(&mut sender,"message_send",json!({
        "project_id":PROJECT,"task_id":TASK_A1,"body":"Please both respond","expects_reply":true
    })).await;
    let mid = &ask["data"]["id"];
    assert_eq!(ask["data"]["expected_response"]["required_count"], 2);
    for body in ["Holder answer", "Additional context"] {
        env.ok(
            &mut holder,
            "message_send",
            json!({
                "project_id":PROJECT,"task_id":TASK_A1,"reply_to":mid,"body":body
            }),
        )
        .await;
    }
    for (actor, pending) in [(&mut holder, false), (&mut child, true)] {
        let read = env
            .ok(
                actor,
                "session_inbox",
                json!({
                    "project_id":PROJECT,"message_id":mid
                }),
            )
            .await;
        let item = &read["item"];
        assert_eq!(item["message"]["expected_response"]["answered_count"], 1);
        assert_eq!(
            item["action_reasons"]
                .as_array()
                .unwrap()
                .contains(&json!("expects_reply")),
            pending
        );
    }
}
