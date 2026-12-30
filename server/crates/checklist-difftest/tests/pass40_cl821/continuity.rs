//! End-to-end verified same-conversation newer-session notice, non-current
//! `orchestration_connection`, CL-780 authority preservation, and explicit takeover.

use super::env::{Cl821Env, EPIC_ID, SEED_TASK_ID, TRIAGE_ID};
use crate::suite_pass40_cl821::identity_fixture::PROJECT;
use checklist_client::commands::mcp::Mcp;
use checklist_domain::identity::BrokerBinding;
use serde_json::{Value, json};

pub(super) async fn verify_same_conversation_notice_and_takeover(env: &Cl821Env) {
    let (key, machine, binding_v1) = env
        .enroll_machine(
            "cont",
            "claude",
            "claude_container",
            "t3code-claude-v1",
            "conv-verified-root-1",
        )
        .await;
    let old_creds = env.fixture.agent(&key, &machine, &binding_v1).await;
    let mut old_mcp = env.mcp(&old_creds);
    env.start_triage(&mut old_mcp).await;
    assert_initial_current(env, &mut old_mcp).await;

    let binding_v2 = BrokerBinding {
        native_installation: "t3code-claude-v2".into(),
        ..binding_v1
    };
    let new_creds = env.fixture.agent(&key, &machine, &binding_v2).await;
    assert_ne!(new_creds.issuer_id, old_creds.issuer_id);
    let mut new_mcp = env.mcp(&new_creds);

    assert_old_session_marked_superseded(env, &mut old_mcp).await;
    verify_new_session_flow(env, &mut new_mcp, &old_creds.issuer_id).await;
}

async fn assert_initial_current(env: &Cl821Env, old_mcp: &mut Mcp) {
    assert_triage_connection(env, old_mcp, "current", true, false).await;
    let info_before = env.ok(old_mcp, "service_info", json!({})).await;
    assert_eq!(
        info_before["caller"]["orchestrated_triage"]["orchestration_connection"], "current",
        "{info_before}"
    );
}

async fn verify_new_session_flow(env: &Cl821Env, new_mcp: &mut Mcp, old_session_id: &str) {
    let takeover_args = assert_new_session_service_info(env, new_mcp, old_session_id).await;
    assert_new_session_my_work(env, new_mcp, old_session_id, &takeover_args).await;
    assert_member_edits_refused(env, new_mcp).await;
    assert_resume_and_checkpoint_refused(env, new_mcp).await;
    assert_takeover_restores_reads(env, new_mcp, takeover_args).await;
    assert_post_takeover_edit_succeeds(env, new_mcp).await;
}

async fn assert_triage_connection(
    env: &Cl821Env,
    mcp: &mut Mcp,
    expected_list_conn: &str,
    expected_current: bool,
    expected_superseded: bool,
) {
    let list = env
        .ok(
            mcp,
            "triage_list",
            json!({"project_id": PROJECT, "triage_id": TRIAGE_ID, "detail_level": "full"}),
        )
        .await;
    let group = &list["groups"][0];
    assert_eq!(
        group["orchestration_connection"], expected_list_conn,
        "{group}"
    );
    let list_sup = group["orchestration"].get("superseded_by_newer_session");
    if expected_superseded {
        assert_eq!(list_sup, Some(&json!(true)), "{group}");
    } else {
        assert!(list_sup.is_none(), "{group}");
    }

    let overview = env
        .ok(
            mcp,
            "triage_overview",
            json!({"project_id": PROJECT, "triage_id": TRIAGE_ID}),
        )
        .await;
    let orch = &overview["triage"]["orchestrator"];
    assert_eq!(orch["connection_current"], expected_current, "{orch}");
    let ov_sup = orch.get("superseded_by_newer_session");
    if expected_superseded {
        assert_eq!(ov_sup, Some(&json!(true)), "{orch}");
    } else {
        assert!(ov_sup.is_none(), "{orch}");
    }
}

async fn assert_old_session_marked_superseded(env: &Cl821Env, old_mcp: &mut Mcp) {
    assert_triage_connection(env, old_mcp, "recovery_required", false, true).await;

    let info = env.ok(old_mcp, "service_info", json!({})).await;
    let ot = &info["caller"]["orchestrated_triage"];
    assert_eq!(ot["orchestration_connection"], "recovery_required", "{ot}");
    assert_eq!(ot["superseded_by_newer_session"], true, "{ot}");
    assert_eq!(ot["resume_available"], false, "{ot}");
    assert!(ot["resume_command"].is_null(), "{ot}");

    let mw = env.ok(old_mcp, "my_work", json!({})).await;
    let coord = &mw["coordination"][0];
    assert_eq!(coord["superseded_by_newer_session"], true, "{coord}");
    assert_eq!(coord["recovery_required"], true, "{coord}");
    assert!(coord["action_template"].is_null(), "{coord}");
}

async fn assert_new_session_service_info(
    env: &Cl821Env,
    new_mcp: &mut Mcp,
    earlier_session_id: &str,
) -> Value {
    let rev = env.triage_revision().await;
    let info = env.ok(new_mcp, "service_info", json!({})).await;
    let ot = &info["caller"]["orchestrated_triage"];
    assert_eq!(ot["held_by_earlier_session"], true, "{info}");
    assert_eq!(ot["earlier_session_id"], earlier_session_id, "{ot}");
    assert_eq!(ot["orchestration_connection"], "earlier_session", "{ot}");
    assert_eq!(ot["resume_available"], false, "{ot}");
    assert_eq!(ot["takeover_available"], true, "{ot}");
    assert_eq!(
        ot["takeover_command"]["method"], "triage_orchestrate",
        "{ot}"
    );
    let args = ot["takeover_command"]["arguments"].clone();
    assert_eq!(args["project_id"], PROJECT, "{args}");
    assert_eq!(args["triage_id"], TRIAGE_ID, "{args}");
    assert_eq!(args["expected_revision"], rev, "{args}");
    assert_eq!(args["action"], "takeover", "{args}");
    assert!(
        args["reason"]
            .as_str()
            .is_some_and(|r| r.contains(earlier_session_id)),
        "{args}"
    );
    assert!(
        ot["notice"]
            .as_str()
            .is_some_and(|n| n.contains("CL821-T1") && n.contains(earlier_session_id)),
        "{ot}"
    );
    assert_earlier_recovery_entry(&info["native_recovery"], &args);
    args
}

fn assert_earlier_recovery_entry(native_recovery: &Value, expected_args: &Value) {
    let entries = native_recovery.as_array().expect("native_recovery array");
    let entry = entries
        .iter()
        .find(|r| {
            r["earlier_session_orchestrations"]
                .as_array()
                .is_some_and(|a| !a.is_empty())
        })
        .expect("earlier_session_orchestrations in service_info.native_recovery");
    assert_eq!(entry["authority_moved"], false, "{entry}");
    assert_eq!(
        entry["earlier_session_orchestrations"][0]["takeover_command"]["arguments"], *expected_args,
        "{entry}"
    );
}

async fn assert_new_session_my_work(
    env: &Cl821Env,
    new_mcp: &mut Mcp,
    earlier_session_id: &str,
    expected_args: &Value,
) {
    let mw = env.ok(new_mcp, "my_work", json!({})).await;
    let coord = &mw["coordination"][0];
    assert_eq!(coord["held_by_earlier_session"], true, "{mw}");
    assert_eq!(coord["earlier_session_id"], earlier_session_id, "{coord}");
    assert_eq!(
        coord["orchestration_connection"], "earlier_session",
        "{coord}"
    );
    assert_eq!(
        coord["takeover_command"]["arguments"], *expected_args,
        "{coord}"
    );
    assert_eq!(
        coord["action_template"]["tool"], "triage_orchestrate",
        "{coord}"
    );
    assert_eq!(
        coord["next_action"]["tool"], "triage_orchestrate",
        "{coord}"
    );
    assert_eq!(
        coord["next_action"]["arguments"]["action"], "takeover",
        "{coord}"
    );
    assert_eq!(
        mw["recommended_next_step"]["next_action"]["tool"], "triage_orchestrate",
        "{mw}"
    );
    assert_eq!(
        mw["recommended_next_step"]["next_action"]["arguments"]["action"], "takeover",
        "{mw}"
    );
}

async fn assert_member_edits_refused(env: &Cl821Env, new_mcp: &mut Mcp) {
    let rev = env.triage_revision().await;
    let created = env
        .err(
            new_mcp,
            "task_create",
            json!({
                "project_id": PROJECT,
                "title": "Blocked without takeover",
                "brief": "Must fail until explicit takeover",
                "readiness": "ready",
                "epic_id": EPIC_ID,
                "triage_id": TRIAGE_ID,
            }),
        )
        .await;
    assert_eq!(created["error"]["code"], "TRIAGE_ORCHESTRATED", "{created}");

    let member = env
        .err(
            new_mcp,
            "group_membership",
            json!({
                "project_id": PROJECT,
                "group_id": TRIAGE_ID,
                "task_id": SEED_TASK_ID,
                "expected_revision": rev,
                "action": "add",
            }),
        )
        .await;
    assert_eq!(member["error"]["code"], "TRIAGE_ORCHESTRATED", "{member}");
    assert_eq!(env.triage_revision().await, rev, "no member mutation");
}

async fn assert_resume_and_checkpoint_refused(env: &Cl821Env, new_mcp: &mut Mcp) {
    let rev = env.triage_revision().await;
    let resumed = env
        .err(
            new_mcp,
            "triage_orchestrate",
            json!({
                "project_id": PROJECT,
                "triage_id": TRIAGE_ID,
                "expected_revision": rev,
                "action": "resume",
                "reason": "Must still refuse resume under CL-780",
            }),
        )
        .await;
    assert_eq!(resumed["error"]["code"], "TRIAGE_ORCHESTRATED", "{resumed}");
    assert_eq!(
        resumed["recovery"]["next_action"]["arguments"]["action"], "takeover",
        "{resumed}"
    );

    let cp = env
        .err(
            new_mcp,
            "triage_orchestrate",
            json!({
                "project_id": PROJECT,
                "triage_id": TRIAGE_ID,
                "expected_revision": rev,
                "action": "checkpoint",
                "progress": "Must refuse before takeover",
            }),
        )
        .await;
    assert!(
        matches!(
            cp["error"]["code"].as_str(),
            Some("FORBIDDEN" | "TRIAGE_ORCHESTRATED")
        ),
        "{cp}"
    );
    assert_eq!(
        env.triage_revision().await,
        rev,
        "no mutation before takeover"
    );
}

async fn assert_takeover_restores_reads(env: &Cl821Env, new_mcp: &mut Mcp, takeover_args: Value) {
    let taken = env.ok(new_mcp, "triage_orchestrate", takeover_args).await;
    assert_eq!(
        taken["data"]["orchestration_connection"], "current",
        "{taken}"
    );
    assert_triage_connection(env, new_mcp, "current", true, false).await;

    let info = env.ok(new_mcp, "service_info", json!({})).await;
    let ot = &info["caller"]["orchestrated_triage"];
    assert_eq!(ot["orchestration_connection"], "current", "{info}");
    assert!(ot.get("held_by_earlier_session").is_none(), "{info}");
    assert!(
        !info["native_recovery"].as_array().unwrap().iter().any(|r| {
            r["earlier_session_orchestrations"]
                .as_array()
                .is_some_and(|a| !a.is_empty())
        }),
        "{info}"
    );
}

async fn assert_post_takeover_edit_succeeds(env: &Cl821Env, new_mcp: &mut Mcp) {
    let rev = env.triage_revision().await;
    let added = env
        .ok(
            new_mcp,
            "group_membership",
            json!({
                "project_id": PROJECT,
                "group_id": TRIAGE_ID,
                "task_id": SEED_TASK_ID,
                "expected_revision": rev,
                "action": "add",
            }),
        )
        .await;
    assert!(
        added["data"]["task_ids"]
            .as_array()
            .unwrap()
            .contains(&json!(SEED_TASK_ID)),
        "{added}"
    );
}
