//! Pass 40 (CL-730): Verify packaged context-reuse skill docs and JSON examples
//! against supported MCP schemas, compare cold vs warm calls and serialized bytes,
//! and verify directions, approvals, findings, and evidence remain visible.

#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "pass39_cl719/server.rs"]
mod server;

#[path = "pass40_cl730/docs.rs"]
mod docs;
#[path = "pass40_cl730/live_deltas.rs"]
mod live_deltas;
#[path = "pass40_cl730/live_env.rs"]
mod live_env;
#[path = "pass40_cl730/live_metrics.rs"]
mod live_metrics;
#[path = "pass40_cl730/live_visibility.rs"]
mod live_visibility;
#[path = "pass40_cl730/offline_schema.rs"]
mod offline_schema;

#[test]
fn cl730_packaged_examples_validate_against_published_schemas_offline() {
    offline_schema::run();
}

#[tokio::test]
async fn cl730_live_mcp_packaged_examples_cold_vs_warm_and_visibility() {
    if std::env::var_os("CHECKLIST_TEST_DATABASE_URL").is_none() {
        assert!(
            std::env::var_os("CHECKLIST_GATE_RUN_DIR").is_none(),
            "pass40_cl730 PG test requires CHECKLIST_TEST_DATABASE_URL inside service gate"
        );
        eprintln!("pass40_cl730 PG test skipped: CHECKLIST_TEST_DATABASE_URL unset");
        return;
    }
    live_metrics::run().await;
}
