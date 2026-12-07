//! Package 3B's service and differential gates.
#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[cfg(target_os = "macos")]
#[path = "triages/reference.rs"]
mod reference;
#[path = "triages/scenarios.rs"]
mod scenarios;
#[cfg(target_os = "macos")]
#[path = "scenario_support/swift_reference.rs"]
mod swift_reference;

const EXPECTED: &str = include_str!("../fixtures/3B/scenarios.json");

#[tokio::test]
async fn membership_and_work() {
    run("membership", scenarios::membership().await);
}

#[tokio::test]
async fn orchestration_and_rebind() {
    run("orchestration", scenarios::orchestration().await);
}

#[tokio::test]
async fn native_orchestration_fences_scope_policy_and_execution_domain() {
    scenarios::native_scope().await;
}

#[tokio::test]
async fn atomic_done_rechecks_direction_readiness_for_every_member() {
    scenarios::atomic_direction().await;
}

#[tokio::test]
async fn atomic_transition_and_discovery_race() {
    run("transition", scenarios::transition().await);
}

#[tokio::test]
async fn projection_and_membership_batch() {
    scenarios::projection_and_membership_batch().await;
}

#[tokio::test]
async fn wrong_completion_cursor_keys_leave_a_failure_receipt() {
    scenarios::wrong_completion_cursor_keys().await;
}

#[tokio::test]
async fn membership_replacement_archives_only_empty_final_plans() {
    scenarios::membership_replacement().await;
}

#[tokio::test]
async fn issuer_revocation_archives_a_now_empty_triage() {
    scenarios::issuer_revocation().await;
}

#[tokio::test]
async fn last_member_exit_serializes_with_issuer_revocation() {
    scenarios::last_member_exit_and_revocation().await;
}

#[tokio::test]
async fn reenrollment_keeps_only_the_proven_binding() {
    scenarios::reenrollment_authority().await;
}

#[tokio::test]
async fn plan_restart_links_the_finished_orchestration() {
    scenarios::plan_restart().await;
}

#[tokio::test]
async fn exit_timestamp_is_written_once() {
    scenarios::exit_timestamp().await;
}

fn run(case: &str, observations: serde_json::Value) {
    let expected: serde_json::Value = serde_json::from_str(EXPECTED).unwrap();
    assert_eq!(observations, expected[case], "{case}");
    println!("3B {case} trace {observations}");
}

#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "requires the fixed incremental Swift reference lane and disposable PostgreSQL 19"]
async fn paired_3b() {
    let swift = reference::run();
    let selected = std::env::var("CHECKLIST_3B_CASE").ok();
    for case in ["membership", "orchestration", "transition"] {
        if selected.as_deref().is_some_and(|selected| selected != case) {
            continue;
        }
        let start = std::time::Instant::now();
        let rust = match case {
            "membership" => scenarios::membership().await,
            "orchestration" => scenarios::orchestration().await,
            _ => scenarios::transition().await,
        };
        run(case, rust.clone());
        assert_eq!(rust, swift[case], "{case} Rust and Swift observations");
        println!(
            "3B paired {case}: Rust {:?}, matched Swift",
            start.elapsed()
        );
    }
}
