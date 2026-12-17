//! CL-704 pre-merge audit regressions (B1–B5, NB1–NB2) on disposable PG 19 + Garage.
#[path = "object_retention/backup_identity.rs"]
mod backup_identity;
#[path = "incremental_backups/gear.rs"]
mod gear;
#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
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

#[tokio::test]
async fn b1_reseal_during_retirement_never_loses_object() {
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_some() {
        retirement::b1_reseal_during_retirement().await;
    }
}

#[tokio::test]
async fn b2_retirement_crash_before_batch0_resumes_cleanly() {
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_some() {
        retirement::b2_crash_before_batch0_resumes().await;
    }
}

#[tokio::test]
async fn nb1_draining_barrier_and_nb2_preseal_orphan_sweep() {
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_some() {
        retirement::nb1_draining_and_nb2_orphan_sweep().await;
    }
}

#[tokio::test]
async fn b3_wal_snapshot_exact_under_concurrent_writes() {
    if std::env::var_os("CHECKLIST_4B_PG_TOOLS").is_some() {
        pg19_wal::b3_wal_snapshot_exact_under_concurrent_writes().await;
    }
}

#[tokio::test]
async fn b4_restore_preview_and_create_wal_vs_logical() {
    if std::env::var_os("CHECKLIST_4B_PG_TOOLS").is_some() {
        pg19_wal::b4_restore_preview_and_create_wal_vs_logical().await;
    }
}

#[tokio::test]
async fn b5_nalgrove_role_grants_allow_wal_checkpoint_and_block_api_writes() {
    if std::env::var_os("CHECKLIST_4B_PG_TOOLS").is_some() {
        pg19_grants::b5_nalgrove_role_grants().await;
    }
}

#[tokio::test]
async fn staged_publish_proof_order_chunks_and_aborts_cleanly() {
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_some() {
        staged_publish::staged_publish_and_abort_cleanup().await;
    }
}
