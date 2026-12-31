//! 4B backup capture, prune, object delta and incremental cases on the disposable PostgreSQL 19
//! and Garage 2.6 service gate, split from object_retention (CL-801).
#[path = "object_retention/capture_cases.rs"]
mod cases;
pub use checklist_difftest_support::identity as identity_fixture;
#[path = "media_decisions_terminal/opened_round.rs"]
mod opened_round;
#[path = "media_decisions/round_fixture.rs"]
mod round_fixture;
#[path = "media_decisions_terminal/round_worker.rs"]
mod round_worker;

use cases::serial;

#[checklist_test_pg::pg_test]
async fn restart_after_interrupted_dump() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_none() {
        return;
    }
    cases::restart_capture("dump").await;
}

#[checklist_test_pg::pg_test]
async fn restart_after_partial_manifest() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_none() {
        return;
    }
    cases::restart_capture("manifest").await;
}

#[checklist_test_pg::pg_test]
async fn restart_after_capture_dispatch_before_upload() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_none() {
        return;
    }
    cases::restart_capture("upload").await;
}

#[checklist_test_pg::pg_test]
async fn count_prune_reclaims_only_admitted_backup_files() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_none() {
        return;
    }
    cases::count_prune().await;
}

#[checklist_test_pg::pg_test]
async fn incomplete_prune_replays_without_catalog_count_or_manifest_file() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_none() {
        return;
    }
    cases::incomplete_prune().await;
}

#[checklist_test_pg::pg_test]
async fn pg_dump_and_isolated_restore_use_the_exported_snapshot() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_4B_PG_TOOLS").is_none() {
        return;
    }
    cases::real_pg_dump().await;
}

#[checklist_test_pg::pg_test]
async fn successful_and_aborted_private_worker_leave_no_plaintext_backup() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_4B_PG_TOOLS").is_some() {
        cases::private_worker_keeps_capture_ciphertext_only().await;
    }
}

#[checklist_test_pg::pg_test]
async fn exhausted_capture_worker_aborts_barrier_and_unblocks_next_backup() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_some() {
        cases::exhausted_capture_recovers_and_unblocks_next_backup().await;
    }
}

#[checklist_test_pg::pg_test]
async fn exhausted_capture_with_invalid_scratch_preserves_check_and_unblocks_worker() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_some() {
        cases::exhausted_capture_invalid_scratch_preserves_check_and_unblocks_worker().await;
    }
}

#[checklist_test_pg::pg_test]
async fn exhausted_capture_transient_unlink_retries_after_terminalization() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_some() {
        cases::exhausted_capture_transient_unlink_retries_after_terminalization().await;
    }
}

#[checklist_test_pg::pg_test]
async fn abandoned_failed_capture_worker_aborts_barrier_and_unblocks_next_backup() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_some() {
        cases::abandoned_failed_capture_recovers_and_unblocks_next_backup().await;
    }
}

#[checklist_test_pg::pg_test]
async fn complete_capture_aborts_barrier_when_store_removal_interrupts_finish() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_some() {
        cases::complete_capture_aborts_barrier_when_store_removal_interrupts_finish().await;
    }
}

#[checklist_test_pg::pg_test]
async fn seal_object_delta_covers_only_what_the_base_and_earlier_deltas_miss() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_none() {
        return;
    }
    cases::object_delta().await;
}

#[checklist_test_pg::pg_test]
async fn incremental_zero_delta_and_reflink_from_v1() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_some() {
        cases::incremental_async::incremental_zero_delta_and_reflink_from_v1().await;
    }
}

#[checklist_test_pg::pg_test]
async fn wal_snapshot_and_continuous_preseal() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_some() {
        cases::incremental_async::wal_snapshot_and_continuous_preseal().await;
    }
}

#[checklist_test_pg::pg_test]
async fn narrowed_barrier_and_resumable_retirement() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_some() {
        cases::incremental_async::narrowed_barrier_and_resumable_retirement().await;
    }
}

/// CL-844: from the agent's command to the end of the file cleanup.
#[checklist_test_pg::pg_test]
async fn a_deleted_round_moves_the_files_that_no_ticket_keeps() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_none() {
        return;
    }
    cases::deleted_round_moves_its_files().await;
}
