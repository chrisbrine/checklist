//! Isolation, `reported_conversation_uuid` continuity, collision rejection,
//! and missing-grant safety tests for CL-821.

use super::env::{Cl821Env, READONLY_CAPS, TRIAGE_ID};
use crate::suite_pass40_cl821::identity_fixture::PROJECT;
use checklist_client::commands::mcp::Mcp;
use checklist_domain::identity::BrokerBinding;
use serde_json::json;
use uuid::Uuid;

pub(super) async fn verify_unrelated_sessions_get_no_notice(env: &Cl821Env) {
    let (key, machine, binding) = env
        .enroll_machine(
            "iso",
            "claude",
            "claude_container",
            "t3code-claude",
            "conv-owner-1",
        )
        .await;
    let owner_creds = env.fixture.agent(&key, &machine, &binding).await;
    let mut owner_mcp = env.mcp(&owner_creds);
    env.start_triage(&mut owner_mcp).await;

    let diff_conv = BrokerBinding {
        conversation: "conv-completely-different".into(),
        ..binding.clone()
    };
    let diff_creds = env.fixture.agent(&key, &machine, &diff_conv).await;
    assert_no_notice(env, &mut env.mcp(&diff_creds), "different conversation").await;

    let sub_binding = BrokerBinding {
        subagent: Some("subagent-helper-1".into()),
        parent_session: Some(owner_creds.issuer_id.clone()),
        ..binding.clone()
    };
    let sub_creds = env.fixture.agent(&key, &machine, &sub_binding).await;
    assert_no_notice(
        env,
        &mut env.mcp(&sub_creds),
        "subagent of same conversation",
    )
    .await;

    let (other_key, other_machine, other_binding) = env
        .enroll_machine(
            "other-host",
            "claude",
            "claude_container",
            "t3code-claude-other-host",
            "conv-owner-1",
        )
        .await;
    let other_creds = env
        .fixture
        .agent(&other_key, &other_machine, &other_binding)
        .await;
    assert_no_notice(env, &mut env.mcp(&other_creds), "different machine").await;
    assert_owner_still_current(env, &mut owner_mcp).await;
}

async fn assert_owner_still_current(env: &Cl821Env, owner_mcp: &mut Mcp) {
    let list = env
        .ok(
            owner_mcp,
            "triage_list",
            json!({"project_id": PROJECT, "triage_id": TRIAGE_ID, "detail_level": "full"}),
        )
        .await;
    assert_eq!(
        list["groups"][0]["orchestration_connection"], "current",
        "{list}"
    );
    let overview = env
        .ok(
            owner_mcp,
            "triage_overview",
            json!({"project_id": PROJECT, "triage_id": TRIAGE_ID}),
        )
        .await;
    assert_eq!(
        overview["triage"]["orchestrator"]["connection_current"], true,
        "{overview}"
    );
    let info = env.ok(owner_mcp, "service_info", json!({})).await;
    assert_eq!(
        info["caller"]["orchestrated_triage"]["orchestration_connection"], "current",
        "{info}"
    );
}

pub(super) async fn verify_reported_uuid_continuity_and_collision(env: &Cl821Env) {
    let (key, machine, binding_old) = env
        .enroll_machine(
            "uuid",
            "claude",
            "claude_desktop",
            "claude-desktop",
            "desktop-proc-1",
        )
        .await;
    let old_creds = env.fixture.agent(&key, &machine, &binding_old).await;
    let mut old_mcp = env.mcp(&old_creds);
    env.start_triage(&mut old_mcp).await;

    let shared_uuid = Uuid::new_v4();
    end_session_with_uuid(env, &old_creds.issuer_id, shared_uuid).await;

    let binding_new = BrokerBinding {
        conversation: "desktop-proc-2".into(),
        ..binding_old
    };
    let new_creds = env.fixture.agent(&key, &machine, &binding_new).await;
    sqlx::query("UPDATE checklist.sessions SET reported_conversation_uuid=$1 WHERE id=$2")
        .bind(shared_uuid)
        .bind(&new_creds.issuer_id)
        .execute(&env.fixture.pool)
        .await
        .unwrap();

    let mut new_mcp = env.mcp(&new_creds);
    let takeover_args = assert_uuid_notice_and_collision(
        env,
        &mut new_mcp,
        &old_creds.issuer_id,
        &new_creds.issuer_id,
    )
    .await;
    let taken = env
        .ok(&mut new_mcp, "triage_orchestrate", takeover_args)
        .await;
    assert_eq!(
        taken["data"]["orchestration_connection"], "current",
        "{taken}"
    );
}

async fn end_session_with_uuid(env: &Cl821Env, session_id: &str, shared_uuid: Uuid) {
    sqlx::query(
        "UPDATE checklist.sessions
         SET reported_conversation_uuid=$1, ended_at=clock_timestamp(), state='ended'
         WHERE id=$2",
    )
    .bind(shared_uuid)
    .bind(session_id)
    .execute(&env.fixture.pool)
    .await
    .unwrap();
}

async fn assert_uuid_notice_and_collision(
    env: &Cl821Env,
    new_mcp: &mut Mcp,
    old_session_id: &str,
    new_session_id: &str,
) -> serde_json::Value {
    let info = env.ok(new_mcp, "service_info", json!({})).await;
    let ot = &info["caller"]["orchestrated_triage"];
    assert_eq!(ot["held_by_earlier_session"], true, "{info}");
    assert_eq!(ot["earlier_session_id"], old_session_id, "{ot}");
    assert_eq!(ot["takeover_available"], true, "{ot}");
    let takeover_args = ot["takeover_command"]["arguments"].clone();

    let mw = env.ok(new_mcp, "my_work", json!({})).await;
    assert_eq!(
        mw["coordination"][0]["held_by_earlier_session"], true,
        "{mw}"
    );

    sqlx::query(
        "UPDATE checklist.sessions SET reported_uuid_collision='[{\"reported_uuid\":\"collision\"}]'::jsonb
         WHERE id=$1",
    )
    .bind(new_session_id)
    .execute(&env.fixture.pool)
    .await
    .unwrap();
    assert_no_notice(env, new_mcp, "colliding reported UUID").await;

    sqlx::query("UPDATE checklist.sessions SET reported_uuid_collision=NULL WHERE id=$1")
        .bind(new_session_id)
        .execute(&env.fixture.pool)
        .await
        .unwrap();
    takeover_args
}

pub(super) async fn verify_missing_grant_omits_takeover(env: &Cl821Env) {
    let (key, machine, binding_v1) = env
        .enroll_machine(
            "grant",
            "codex",
            "codex_container",
            "t3code-codex-v1",
            "codex-thread-root",
        )
        .await;
    let old_creds = env.fixture.agent(&key, &machine, &binding_v1).await;
    let mut old_mcp = env.mcp(&old_creds);
    env.start_triage(&mut old_mcp).await;

    let binding_readonly = BrokerBinding {
        native_installation: "t3code-codex-v2".into(),
        roles: ["worker"].map(str::to_owned).into(),
        capabilities: READONLY_CAPS.iter().map(|s| (*s).to_owned()).collect(),
        ..binding_v1
    };
    let ro_creds = env.fixture.agent(&key, &machine, &binding_readonly).await;
    let mut ro_mcp = env.mcp(&ro_creds);
    assert_readonly_earlier_session(env, &mut ro_mcp, &old_creds.issuer_id).await;
}

async fn assert_readonly_earlier_session(env: &Cl821Env, ro_mcp: &mut Mcp, old_session_id: &str) {
    let info = env.ok(ro_mcp, "service_info", json!({})).await;
    let ot = &info["caller"]["orchestrated_triage"];
    assert_eq!(ot["held_by_earlier_session"], true, "{info}");
    assert_eq!(ot["earlier_session_id"], old_session_id, "{ot}");
    assert_eq!(ot["takeover_available"], false, "{ot}");
    assert!(ot["takeover_command"].is_null(), "{ot}");

    let mw = env.ok(ro_mcp, "my_work", json!({})).await;
    let coord = &mw["coordination"][0];
    assert_eq!(coord["held_by_earlier_session"], true, "{mw}");
    assert!(coord["takeover_command"].is_null(), "{coord}");
    assert!(coord["action_template"].is_null(), "{coord}");
    assert_ne!(
        coord["next_action"]["tool"], "triage_orchestrate",
        "{coord}"
    );
    assert_eq!(coord["next_action"]["kind"], "read", "{coord}");
}

async fn assert_no_notice(env: &Cl821Env, mcp: &mut Mcp, label: &str) {
    let info = env.ok(mcp, "service_info", json!({})).await;
    assert!(
        info["caller"]["orchestrated_triage"].is_null(),
        "{label} must not get orchestrated_triage notice: {info}"
    );
    assert_eq!(
        info["native_recovery"],
        json!([]),
        "{label} must not get native_recovery notice: {info}"
    );
    let mw = env.ok(mcp, "my_work", json!({})).await;
    assert_eq!(
        mw["coordination"],
        json!([]),
        "{label} must not get coordination notice: {mw}"
    );
}
