use super::transfer_notices::{
    ORCHESTRATOR, add_triage_member, assert_observer_text, check_single_copy, cmd, message_body,
    seed_orchestration_for,
};
use super::*;

pub(crate) async fn same_holder_recovery_deduplicates_and_informs_orchestrator() {
    let c = Case::new().await;
    for task in ["rec-a", "rec-b", "rec-c"] {
        c.ticket(PROJECT, task, false, false).await;
    }
    seed_orchestration_for(&c, "rec-a", "mem-a").await;
    add_triage_member(&c, "rec-b", "mem-b").await;
    add_triage_member(&c, "rec-c", "mem-c").await;
    for (agent, task) in [(0, "rec-a"), (0, "rec-b"), (1, "rec-c")] {
        claim_and_recover_twice(&c, agent, task).await;
    }
    let inbox = actionable_inbox(&c, ORCHESTRATOR).await;
    assert_recovery_inbox(&c, &inbox).await;
    verify_post_ack_and_cross_session(&c, &inbox).await;
}

async fn claim_and_recover_twice(c: &Case, agent: usize, task: &str) {
    c.claim(agent, PROJECT, task, None).await.unwrap();
    let r1 = takeover_cmd(c, agent, task, 2, "Context loss #1").await;
    let r2 = takeover_cmd(c, agent, task, 3, "Context loss #2").await;
    let (n1, n2) = (&r1["takeover_notices"][0], &r2["takeover_notices"][0]);
    assert_eq!(n1["delivery_status"], "queued");
    assert_eq!(n2["delivery_status"], "deduplicated");
    assert_eq!(n2["deduplicated"], true);
    assert_eq!(n2["message_id"], n1["message_id"]);
}

async fn assert_recovery_inbox(c: &Case, inbox: &Value) {
    assert_eq!(inbox["pending_counts"]["unread_messages"], 3);
    for it in inbox["items"].as_array().unwrap() {
        let m = &it["message"];
        assert_observer_text(
            m["body"].as_str().unwrap(),
            "recovered its own implementation claim",
        );
        assert_eq!(m["takeover_kind"], "same_holder_recovery");
        assert_eq!(m["work_role_change"], false);
        assert_eq!(it["deliveries"][0]["recipient_role"], "triage_orchestrator");
    }
    assert_eq!(
        actionable_inbox(c, 0).await["pending_counts"]["unread_messages"],
        0
    );
    assert_eq!(
        actionable_inbox(c, 1).await["pending_counts"]["unread_messages"],
        0
    );
}

async fn verify_post_ack_and_cross_session(c: &Case, inbox: &Value) {
    let items = inbox["items"].as_array().unwrap();
    let rec_a = items
        .iter()
        .find(|it| it["message"]["task_id"] == "rec-a")
        .unwrap();
    ack_delivery(
        c,
        ORCHESTRATOR,
        rec_a["deliveries"][0]["id"].as_str().unwrap(),
    )
    .await;
    let after_ack = takeover_cmd(c, 0, "rec-a", 4, "Context loss #3").await;
    assert_eq!(
        after_ack["takeover_notices"][0]["delivery_status"],
        "queued"
    );

    let cross = takeover_cmd(c, 2, "rec-b", 4, "Reassigned").await;
    assert_eq!(cross["takeover_notices"].as_array().unwrap().len(), 2);
    let disp = actionable_inbox(c, 0).await;
    assert_eq!(disp["pending_counts"]["unread_messages"], 1);
    let d_item = &disp["items"][0];
    assert_eq!(d_item["deliveries"][0]["recipient_role"], "holder");
    let h_body = d_item["message"]["body"].as_str().unwrap();
    assert!(h_body.contains("Your claim ended. Stop changing its files"));
    let orch = actionable_inbox(c, ORCHESTRATOR).await;
    let oid = &cross["takeover_notices"][1]["message_id"];
    let obs = orch["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|it| &it["message"]["id"] == oid);
    let o_body = obs.unwrap()["message"]["body"].as_str().unwrap();
    assert_observer_text(o_body, "reassigned to a new holder session");
}

pub(crate) async fn takeover_displacing_orchestrator_or_child_uses_exact_role_notices() {
    let c = Case::new().await;
    c.ticket(PROJECT, "orch-held", false, false).await;
    c.ticket(PROJECT, "child-held", false, false).await;
    seed_orchestration_for(&c, "orch-held", "mem-orch").await;
    add_triage_member(&c, "child-held", "mem-child").await;
    verify_orchestrator_displaced_takeover(&c).await;
    verify_child_displacing_self_recovery(&c).await;
}

async fn verify_orchestrator_displaced_takeover(c: &Case) {
    c.claim(ORCHESTRATOR, PROJECT, "orch-held", None)
        .await
        .unwrap();
    let taken = takeover_cmd(c, 1, "orch-held", 2, "Stepping in").await;
    let notices = taken["takeover_notices"].as_array().unwrap();
    assert_eq!(notices.len(), 1);
    let msg = notices[0]["message_id"].as_str().unwrap();
    check_single_copy(c, msg, (ORCHESTRATOR, "holder"), "takeover").await;
    assert!(
        message_body(c, msg)
            .await
            .contains("Your claim ended. Stop changing its files")
    );
}

async fn verify_child_displacing_self_recovery(c: &Case) {
    let claim = json!({"task_id":"child-held","expected_revision":1,"lane_scopes":[{"lane_id":"worker","units":2}]});
    let root = cmd(c, 0, "work_claim", claim).await;
    let mut del = holder(&root);
    del["child_session_id"] = json!(c.session(1));
    del["lane_scopes"] = json!([{"lane_id":"worker","units":1}]);
    let offer = cmd(c, 0, "work_delegate", del).await;
    let acc = json!({"delegation_id":id(&offer)});
    cmd(c, 1, "work_child_accept", acc).await;
    let rec = takeover_cmd(c, 0, "child-held", 2, "Recover root claim").await;
    let notices = rec["takeover_notices"].as_array().unwrap();
    assert_eq!(notices.len(), 2);
    let c_msg = notices[0]["message_id"].as_str().unwrap();
    let o_msg = notices[1]["message_id"].as_str().unwrap();
    check_single_copy(c, c_msg, (1, "holder"), "takeover").await;
    check_single_copy(c, o_msg, (ORCHESTRATOR, "triage_orchestrator"), "takeover").await;
    assert!(
        message_body(c, c_msg)
            .await
            .contains("Your claim ended. Stop changing its files")
    );
    let o_body = message_body(c, o_msg).await;
    assert_observer_text(&o_body, "displaced child holders were notified separately");
}

async fn takeover_cmd(c: &Case, agent: usize, task: &str, rev: i64, reason: &str) -> Value {
    cmd(
        c,
        agent,
        "work_takeover",
        json!({"task_id":task,"expected_revision":rev,"reason":reason}),
    )
    .await
}

async fn actionable_inbox(c: &Case, agent: usize) -> Value {
    use checklist_store_runtime::{
        communication::{InboxBudget, InboxQuery},
        identity::{CommunicationProjection, CommunicationRead},
    };
    let args = json!({"view":"actionable"});
    let q = InboxQuery::from_args(&args).unwrap();
    let tok = &c.agents[agent].session.access_token;
    let opts = Some((InboxBudget::default(), q));
    let read = CommunicationRead::Inbox(Some(PROJECT));
    let svc = &c.fixture.service;
    let proj = svc
        .communication_read_bounded(tok, read, opts)
        .await
        .unwrap();
    let CommunicationProjection::Raw(raw) = proj else {
        panic!("expected raw inbox")
    };
    serde_json::from_str(raw.get()).unwrap()
}

async fn ack_delivery(c: &Case, agent: usize, delivery_id: &str) {
    use checklist_store_admission::{CommandOutcome, Terminal};
    use checklist_store_runtime::communication::{Author, apply};
    let mut db = c.fixture.pool.begin().await.unwrap();
    let args = json!({"delivery_id": delivery_id});
    let who = Author::Worker(c.session(agent));
    let acked = apply(&mut db, "message_ack", PROJECT, &args, who)
        .await
        .unwrap();
    db.commit().await.unwrap();
    assert!(matches!(
        acked.outcome,
        CommandOutcome::Complete(Terminal::Success(_))
    ));
}
