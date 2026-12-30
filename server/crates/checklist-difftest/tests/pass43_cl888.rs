//! Pass 43 (CL-888): Prove zero-migration multi-ticket indexed `PurgeReceiptScan`
//! and `RetentionSweep` achieve 100% deletion equivalence across all 21 reference
//! kinds, detect any omitted reference kind via a negative check, share scans
//! across 24 h trickle-purge lookahead, preserve progress across `57014`
//! timeouts with bounded backoff/pass, reuse finished scans on `55P03` with
//! bounded pass, and scan 0 `commands` rows on `CLAIM_CONFLICT`-blocked tickets.

pub use checklist_difftest_support::identity as identity_fixture;

#[path = "retention_records/table_gate.rs"]
mod table_gate;

#[path = "pass43_cl888/benchmark.rs"]
mod benchmark;
#[path = "pass43_cl888/benchmark_seed.rs"]
mod benchmark_seed;
#[path = "pass43_cl888/equivalence.rs"]
mod equivalence;
#[path = "pass43_cl888/equivalence_seed.rs"]
mod equivalence_seed;
#[path = "pass43_cl888/equivalence_seed_refs.rs"]
mod equivalence_seed_refs;
#[path = "pass43_cl888/fixture.rs"]
mod fixture;
#[path = "pass43_cl888/oracle.rs"]
mod oracle;
#[path = "pass43_cl888/oracle_observe.rs"]
mod oracle_observe;
#[path = "pass43_cl888/resilience.rs"]
mod resilience;
#[path = "pass43_cl888/resilience_rework.rs"]
mod resilience_rework;

#[checklist_test_pg::pg_test]
async fn multi_ticket_sweep_matches_single_statement_oracle_across_all_21_reference_kinds() {
    equivalence::multi_ticket_sweep_matches_oracle_and_negative_checks().await;
}

#[checklist_test_pg::pg_test]
async fn trickle_purge_24h_lookahead_reuses_one_scan_with_zero_full_rescans() {
    resilience::trickle_purge_24h_lookahead_reuses_one_scan().await;
}

#[checklist_test_pg::pg_test]
async fn mid_scan_57014_preserves_progress_shrinks_unit_and_resumes_without_rereading_pages() {
    resilience::mid_scan_57014_preserves_progress_and_resumes().await;
}

#[checklist_test_pg::pg_test]
async fn persistent_57014_at_min_unit_passes_stuck_ticket_after_bounded_retries() {
    resilience::persistent_57014_passes_stuck_ticket().await;
}

#[checklist_test_pg::pg_test]
async fn lock_timeout_55p03_reuses_finished_scan_and_passes_after_bounded_retries() {
    resilience::lock_timeout_55p03_reuses_scan_and_passes().await;
}

#[checklist_test_pg::pg_test]
async fn claim_conflict_blocked_tickets_scan_zero_commands_and_record_keep_pass() {
    resilience::claim_conflict_blocked_tickets_scan_zero_commands().await;
}

#[checklist_test_pg::pg_test]
async fn narrow_overflow_timeout_settles_ticket_and_preserves_wave_scan() {
    resilience_rework::narrow_overflow_timeout_settles_ticket_and_preserves_wave_scan().await;
}

#[checklist_test_pg::pg_test]
async fn leading_blocked_and_done_evidence_tickets_are_not_starved() {
    resilience_rework::leading_blocked_and_done_evidence_tickets_are_not_starved().await;
}

#[checklist_test_pg::pg_test]
async fn step_unit_lock_timeout_55p03_passes_after_bounded_retries() {
    resilience_rework::step_unit_lock_timeout_55p03_passes_after_bounded_retries().await;
}

#[checklist_test_pg::pg_test]
async fn prescan_shared_previews_errors_settle_and_advance() {
    resilience_rework::prescan_shared_previews_errors_settle_and_advance().await;
}

#[checklist_test_pg::pg_test]
#[ignore = "production-size 145k commands / 320 MB payload before/after benchmark on capped disposable PG 19"]
async fn production_size_before_after_benchmark() {
    benchmark::run_production_size_before_after().await;
}

#[path = "pass40_cl821/mod.rs"]
mod suite_pass40_cl821;
#[path = "pass40_cl834/mod.rs"]
mod suite_pass40_cl834;
