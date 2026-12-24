//! Pass 40 (CL-821): Tell a conversation when its active Triage is still held
//! under an earlier session, mark the earlier session's `orchestration_connection`
//! non-current once a newer live verified session exists, and preserve CL-780
//! rules (no authority moves without an explicit `triage_orchestrate` takeover).

#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "pass32/server.rs"]
mod server;

#[path = "pass40_cl821/continuity.rs"]
mod continuity;
#[path = "pass40_cl821/env.rs"]
mod env;
#[path = "pass40_cl821/isolation.rs"]
mod isolation;

#[tokio::test]
async fn cl821_same_conversation_new_session_gets_notice_and_explicit_takeover() {
    let Some(env) = env::Cl821Env::start().await else {
        return;
    };
    continuity::verify_same_conversation_notice_and_takeover(&env).await;
}

#[tokio::test]
async fn cl821_different_conversation_subagent_and_other_machine_get_no_notice() {
    let Some(env) = env::Cl821Env::start().await else {
        return;
    };
    isolation::verify_unrelated_sessions_get_no_notice(&env).await;
}

#[tokio::test]
async fn cl821_reported_conversation_uuid_continuity_and_collision_isolation() {
    let Some(env) = env::Cl821Env::start().await else {
        return;
    };
    isolation::verify_reported_uuid_continuity_and_collision(&env).await;
}

#[tokio::test]
async fn cl821_missing_orchestrate_grant_omits_takeover_command() {
    let Some(env) = env::Cl821Env::start().await else {
        return;
    };
    isolation::verify_missing_grant_omits_takeover(&env).await;
}
