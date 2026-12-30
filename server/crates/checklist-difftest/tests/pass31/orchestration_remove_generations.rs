//! CL-780: orchestrated Triage removal guard and Triage view generation fields.
//! Covers Codex and Claude/T3 fixtures across current orchestrator, re-enrolled orchestrator,
//! stranger/other session, owner proof route, plan removal, triage_list and triage_overview.

use super::harness::{Pass31Env, TRIAGE_A};
use super::orchestration_recovery::{
    add_args, assert_orchestrated_refusal, assert_resume_action, new_ticket, owner_command,
    start_claude_triage, triage_revision,
};
use crate::identity_fixture::PROJECT;
use checklist_client::commands::mcp::Mcp;
use checklist_domain::identity::BrokerBinding;
use serde_json::{Value, json};

#[checklist_test_pg::pg_test]
async fn cl_780_codex_orchestrated_remove_guard_and_generation_views() {
    let env = Pass31Env::new().await;
    let mut lead = env.mcp(&env.worker_a);
    let mut stranger = env.mcp(&env.worker_b);

    assert_plan_remove_open(&env, &mut stranger).await;
    let rev = triage_revision(&env).await;
    let start = json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "action": "start",
        "expected_revision": rev});
    env.ok(&mut lead, "triage_orchestrate", start).await;
    assert_generations(&env, &mut lead, (1, 1, 1), true).await;

    let own = create_and_add(&env, &mut lead, "Codex own remove").await;
    assert_remove_ok(&env, &mut lead, &own).await;
    let guarded = create_and_add(&env, &mut lead, "Codex guarded remove").await;
    let owner_task = create_and_add(&env, &mut lead, "Codex owner remove").await;
    assert_stranger_remove_refused(&env, &mut stranger, &guarded).await;

    let reenrolled = env.reenroll_worker_a().await;
    let mut lead = env.mcp(&reenrolled);
    assert_generations(&env, &mut lead, (1, 2, 2), false).await;
    let resume = assert_recovery_remove_refused(&env, &mut lead, &guarded).await;
    assert_stranger_remove_refused(&env, &mut stranger, &guarded).await;

    env.ok(&mut lead, "triage_orchestrate", resume).await;
    assert_generations(&env, &mut lead, (2, 2, 2), true).await;
    assert_remove_ok(&env, &mut lead, &guarded).await;
    assert_owner_remove_ok(&env, &owner_task).await;
}

#[checklist_test_pg::pg_test]
async fn cl_780_claude_t3_orchestrated_remove_guard_and_generation_views() {
    let env = Pass31Env::new().await;
    let (key, machine, binding, _first, mut lead) = start_claude_triage(&env).await;
    assert_generations(&env, &mut lead, (1, 1, 1), true).await;
    let guarded = create_and_add(&env, &mut lead, "Claude guarded remove").await;

    let reenrolled = env.fixture.agent(&key, &machine, &binding).await;
    let mut lead = env.mcp(&reenrolled);
    assert_generations(&env, &mut lead, (1, 2, 2), false).await;
    let resume = assert_recovery_remove_refused(&env, &mut lead, &guarded).await;
    env.ok(&mut lead, "triage_orchestrate", resume).await;
    assert_generations(&env, &mut lead, (2, 2, 2), true).await;
    assert_remove_ok(&env, &mut lead, &guarded).await;

    let handoff_task = create_and_add(&env, &mut lead, "Claude takeover remove").await;
    let next_process = BrokerBinding {
        conversation: "t3-thread-cl780-next".into(),
        ..binding
    };
    let successor = env.fixture.agent(&key, &machine, &next_process).await;
    let mut successor = env.mcp(&successor);
    assert_stranger_remove_refused(&env, &mut successor, &handoff_task).await;

    let rev = triage_revision(&env).await;
    let takeover = json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "expected_revision": rev,
        "action": "takeover", "reason": "Same T3 thread, new provider process"});
    env.ok(&mut successor, "triage_orchestrate", takeover).await;
    assert_generations(&env, &mut successor, (1, 1, 1), true).await;
    assert_remove_ok(&env, &mut successor, &handoff_task).await;
}

async fn assert_plan_remove_open(env: &Pass31Env, mcp: &mut Mcp) {
    let task = create_and_add(env, mcp, "Plan member").await;
    assert_remove_ok(env, mcp, &task).await;
    // Removing the last member of an unorchestrated plan auto-archives it; unarchive for tests.
    let rev = triage_revision(env).await;
    env.ok(
        mcp,
        "triage_edit",
        json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "expected_revision": rev, "archived": false}),
    )
    .await;
}

async fn create_and_add(env: &Pass31Env, mcp: &mut Mcp, title: &str) -> String {
    let created = new_ticket(env, mcp, title, false).await;
    let task = created["structuredContent"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let rev = triage_revision(env).await;
    let added = env
        .ok(mcp, "group_membership", add_args(&task, rev, "add"))
        .await;
    assert!(
        added["data"]["task_ids"]
            .as_array()
            .unwrap()
            .contains(&json!(task)),
        "{added}"
    );
    task
}

async fn assert_remove_ok(env: &Pass31Env, mcp: &mut Mcp, task: &str) {
    let rev = triage_revision(env).await;
    let removed = env
        .ok(mcp, "group_membership", add_args(task, rev, "remove"))
        .await;
    assert!(
        !removed["data"]["task_ids"]
            .as_array()
            .unwrap()
            .contains(&json!(task)),
        "{removed}"
    );
}

async fn assert_stranger_remove_refused(env: &Pass31Env, mcp: &mut Mcp, task: &str) {
    let rev = triage_revision(env).await;
    let refused = env
        .err(mcp, "group_membership", add_args(task, rev, "remove"))
        .await;
    assert_orchestrated_refusal(&refused);
    assert_eq!(triage_revision(env).await, rev, "refusal changes nothing");
    assert_member_present(env, mcp, task).await;
}

async fn assert_recovery_remove_refused(env: &Pass31Env, mcp: &mut Mcp, task: &str) -> Value {
    let rev = triage_revision(env).await;
    let refused = env
        .err(mcp, "group_membership", add_args(task, rev, "remove"))
        .await;
    let expected = json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "expected_revision": rev,
        "action": "resume", "reason": "Resume the same verified native conversation"});
    assert_resume_action(&refused, &expected);
    assert_eq!(triage_revision(env).await, rev, "refusal changes nothing");
    assert_member_present(env, mcp, task).await;
    expected
}

async fn assert_owner_remove_ok(env: &Pass31Env, task: &str) {
    let rev = triage_revision(env).await;
    let mut args = add_args(task, rev, "remove");
    args.as_object_mut().unwrap().remove("project_id");
    let removed = owner_command(env, "group_membership", args).await;
    assert!(
        !removed["data"]["task_ids"]
            .as_array()
            .unwrap()
            .contains(&json!(task)),
        "{removed}"
    );
}

async fn assert_member_present(env: &Pass31Env, mcp: &mut Mcp, task: &str) {
    let list = env
        .ok(
            mcp,
            "triage_list",
            json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "detail_level": "full"}),
        )
        .await;
    assert!(
        list["groups"][0]["task_ids"]
            .as_array()
            .unwrap()
            .contains(&json!(task)),
        "{list}"
    );
}

async fn assert_generations(
    env: &Pass31Env,
    mcp: &mut Mcp,
    (binding, auth, session): (i64, i64, i64),
    current: bool,
) {
    let list = env
        .ok(
            mcp,
            "triage_list",
            json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "detail_level": "full"}),
        )
        .await;
    let group = &list["groups"][0];
    let orch = &group["orchestration"];
    let expected_conn = if current {
        "current"
    } else {
        "recovery_required"
    };
    assert_eq!(group["orchestration_connection"], expected_conn, "{group}");
    assert_eq!(orch["binding_generation"], binding, "{orch}");
    assert_eq!(orch["authorization_generation"], auth, "{orch}");
    assert_eq!(
        orch["session_current_authorization_generation"], session,
        "{orch}"
    );
    assert_eq!(
        orch["session_authorization_generation"],
        binding.to_string(),
        "legacy compatibility alias stays binding_generation string: {orch}"
    );

    let overview = env
        .ok(
            mcp,
            "triage_overview",
            json!({"project_id": PROJECT, "triage_id": TRIAGE_A}),
        )
        .await;
    let header = &overview["triage"]["orchestrator"];
    assert_eq!(header["binding_generation"], binding, "{header}");
    assert_eq!(header["authorization_generation"], auth, "{header}");
    assert_eq!(
        header["session_current_authorization_generation"], session,
        "{header}"
    );
    assert_eq!(header["connection_current"], current, "{header}");
}
