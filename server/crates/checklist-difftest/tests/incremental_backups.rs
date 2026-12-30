//! CL-704 pre-merge audit regressions (B1–B5, NB1–NB2) on disposable PG 19 + Garage.
#[path = "object_retention/backup_identity.rs"]
mod backup_identity;
#[path = "incremental_backups/gate_env.rs"]
mod gate_env;
#[path = "incremental_backups/gear.rs"]
mod gear;
pub use checklist_difftest_support::identity as identity_fixture;
#[path = "incremental_backups/pg19_grants.rs"]
mod pg19_grants;
#[path = "incremental_backups/pg19_wal.rs"]
mod pg19_wal;
#[path = "incremental_backups/preseal.rs"]
mod preseal;
#[path = "incremental_backups/retirement.rs"]
mod retirement;
#[path = "incremental_backups/staged_publish.rs"]
mod staged_publish;

#[checklist_test_pg::pg_test]
async fn b1_reseal_during_retirement_never_loses_object() {
    if gate_env::require_env(
        "b1_reseal_during_retirement_never_loses_object",
        gate_env::S3_VARS,
        &[],
    ) {
        retirement::b1_reseal_during_retirement().await;
    }
}

#[checklist_test_pg::pg_test]
async fn b2_retirement_crash_before_batch0_resumes_cleanly() {
    if gate_env::require_env(
        "b2_retirement_crash_before_batch0_resumes_cleanly",
        gate_env::S3_VARS,
        &[],
    ) {
        retirement::b2_crash_before_batch0_resumes().await;
    }
}

#[checklist_test_pg::pg_test]
async fn nb1_draining_barrier_and_nb2_preseal_orphan_sweep() {
    if gate_env::require_env(
        "nb1_draining_barrier_and_nb2_preseal_orphan_sweep",
        gate_env::S3_VARS,
        &[],
    ) {
        retirement::nb1_draining_and_nb2_orphan_sweep().await;
    }
}

#[checklist_test_pg::pg_test]
async fn b3_wal_snapshot_exact_under_concurrent_writes() {
    if gate_env::require_env(
        "b3_wal_snapshot_exact_under_concurrent_writes",
        gate_env::S3_VARS,
        &["pg_basebackup", "pg_ctl", "postgres"],
    ) {
        pg19_wal::b3_wal_snapshot_exact_under_concurrent_writes().await;
    }
}

#[checklist_test_pg::pg_test]
async fn b4_restore_preview_and_create_wal_vs_logical() {
    if gate_env::require_env(
        "b4_restore_preview_and_create_wal_vs_logical",
        gate_env::S3_VARS,
        &["pg_dump", "pg_restore"],
    ) {
        pg19_wal::b4_restore_preview_and_create_wal_vs_logical().await;
    }
}

#[checklist_test_pg::pg_test]
async fn b5_nalgrove_role_grants_allow_wal_checkpoint_and_block_api_writes() {
    if gate_env::require_env(
        "b5_nalgrove_role_grants_allow_wal_checkpoint_and_block_api_writes",
        &["CHECKLIST_TEST_DATABASE_URL"],
        &["psql"],
    ) {
        pg19_grants::b5_nalgrove_role_grants().await;
    }
}

#[tokio::test]
async fn staged_publish_proof_order_chunks_and_aborts_cleanly() {
    if gate_env::require_env(
        "staged_publish_proof_order_chunks_and_aborts_cleanly",
        gate_env::S3_VARS,
        &[],
    ) {
        staged_publish::staged_publish_and_abort_cleanup().await;
    }
}
