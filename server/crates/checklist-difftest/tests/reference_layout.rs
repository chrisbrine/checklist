//! CL-712 / CL-769 / CL-782 / CL-803: compact L3 reference index layout proved against the
//! independent flat shadow oracle on a disposable PostgreSQL 19 store. Covers edge cases,
//! random churn, event identity immutability, L3-only importer proofs & val_digest fast path,
//! Phase C retirement gate refusals & drop, online L0 rollback rebuild & consumer parity,
//! and orphan dictionary/shape garbage collection.
#[path = "reference_layout/consumers.rs"]
mod consumers;
#[path = "reference_layout/cutover.rs"]
mod cutover;
#[path = "reference_layout/fixture.rs"]
mod fixture;
#[path = "reference_layout/gates.rs"]
mod gates;
#[path = "reference_layout/gc.rs"]
mod gc;
#[path = "reference_layout/identity.rs"]
mod identity;
pub use checklist_difftest_support::identity as identity_fixture;
#[path = "reference_layout/live.rs"]
mod live;
#[path = "reference_layout/oracle.rs"]
mod oracle;
#[path = "reference_layout/shape_key_guards.rs"]
mod shape_key_guards;

#[checklist_test_pg::pg_test]
async fn compact_layouts_match_oracle_edge_cases() {
    fixture::edge_cases().await;
}

#[checklist_test_pg::pg_test]
async fn compact_layouts_match_oracle_random_documents() {
    fixture::random_documents().await;
}

#[checklist_test_pg::pg_test]
async fn production_l3_matches_oracle_through_importer_and_l0_rollback_rebuild() {
    live::importer_backfill_and_validation().await;
}

#[checklist_test_pg::pg_test]
async fn event_identity_changes_refuse_and_layouts_stay_exact() {
    identity::event_identity_is_immutable().await;
}

#[checklist_test_pg::pg_test]
async fn readers_work_on_l3_only_and_match_rebuilt_l0_on_rollback() {
    cutover::readers_cut_over_and_roll_back().await;
}

#[checklist_test_pg::pg_test]
async fn reader_switch_and_l0_retirement_refuse_without_recorded_parity() {
    gates::reader_and_retirement_gates().await;
}

#[checklist_test_pg::pg_test]
async fn phase_c_guards_and_review_fixes_hold() {
    gc::phase_c_guards_and_fixes().await;
}

#[checklist_test_pg::pg_test]
async fn orphan_gc_reclaims_unused_shapes_and_targets() {
    gc::orphan_gc_reclaims_shapes_and_targets().await;
}

#[checklist_test_pg::pg_test]
async fn schedule_and_objects_shape_keys_enforce_exclusions_and_l0_gate() {
    shape_key_guards::shape_keys_enforce_record_exclusions_and_l0_gate().await;
}
