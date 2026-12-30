//! Pass 40 (CL-821): Tell a conversation when its active Triage is still held
//! under an earlier session, mark the earlier session's `orchestration_connection`
//! non-current once a newer live verified session exists, and preserve CL-780
//! rules (no authority moves without an explicit `triage_orchestrate` takeover).

pub(crate) use checklist_difftest_support::identity as identity_fixture;
mod server {
    pub(crate) use checklist_difftest_support::https::start_minimal_https as start;
}

#[path = "continuity.rs"]
mod continuity;
#[path = "env.rs"]
mod env;
#[path = "isolation.rs"]
mod isolation;

#[checklist_test_pg::pg_test]
async fn cl821_same_conversation_new_session_gets_notice_and_explicit_takeover() {
    let Some(env) = env::Cl821Env::start().await else {
        return;
    };
    continuity::verify_same_conversation_notice_and_takeover(&env).await;
}

#[checklist_test_pg::pg_test]
async fn cl821_different_conversation_subagent_and_other_machine_get_no_notice() {
    let Some(env) = env::Cl821Env::start().await else {
        return;
    };
    isolation::verify_unrelated_sessions_get_no_notice(&env).await;
}

#[checklist_test_pg::pg_test]
async fn cl821_reported_conversation_uuid_continuity_and_collision_isolation() {
    let Some(env) = env::Cl821Env::start().await else {
        return;
    };
    isolation::verify_reported_uuid_continuity_and_collision(&env).await;
}

#[checklist_test_pg::pg_test]
async fn cl821_missing_orchestrate_grant_omits_takeover_command() {
    let Some(env) = env::Cl821Env::start().await else {
        return;
    };
    isolation::verify_missing_grant_omits_takeover(&env).await;
}
