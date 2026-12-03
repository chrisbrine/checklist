//! Package 3Gc against signed owner commands, enrolled workers and disposable PostgreSQL.
#[path = "media_decisions/bulk.rs"]
mod bulk;
#[path = "media_decisions/captures.rs"]
mod captures;
#[path = "media_decisions/continued.rs"]
mod continued;
#[path = "media_decisions/harness.rs"]
mod harness;
#[path = "media_decisions/history.rs"]
mod history;
#[expect(
    dead_code,
    reason = "the approved shared fixture also covers unrelated identity endpoints"
)]
#[path = "identity/fixtures.rs"]
mod identity_fixture;
#[path = "media_decisions/ordering.rs"]
mod ordering;
#[path = "media_decisions/owner_context.rs"]
mod owner_context;
#[path = "media_decisions/scenarios.rs"]
mod scenarios;
#[path = "media_decisions/successor.rs"]
mod successor;

#[tokio::test]
async fn media_decision_and_round_retirement_cases() {
    let input: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/3Gc/scenarios.json")).unwrap();
    let actual = scenarios::run(&input).await;
    assert_eq!(input["trace"], actual);
    println!("3Gc {actual}");
}

#[tokio::test]
async fn deletion_continues_and_history_stays_scoped() {
    continued::resumes_from_the_committed_graph().await;
    history::scoped_retirement().await;
}

#[tokio::test]
#[ignore = "100,000-record writer timing requires an explicit performance run"]
async fn maximum_deletion_writer_hold() {
    continued::measure_writer_at_admission_limit().await;
}

#[tokio::test]
async fn successor_carries_exact_predecessor() {
    successor::run().await;
}

#[tokio::test]
async fn round_bound_owner_context_requires_a_new_confirmed_publication() {
    owner_context::check().await;
}

#[tokio::test]
async fn explicit_owner_publication_binds_the_ready_set() {
    owner_context::ready_set(false).await;
}

#[tokio::test]
async fn staged_owner_publication_binds_the_ready_set() {
    owner_context::ready_set(true).await;
}

#[tokio::test]
async fn inline_text_is_inspectable_on_both_sides_of_publication() {
    owner_context::inline_evidence().await;
}
