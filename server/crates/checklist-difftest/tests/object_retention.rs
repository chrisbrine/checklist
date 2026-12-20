//! 4B on the disposable PostgreSQL 19 and Garage 2.6 service gate.
#[path = "object_retention/cases.rs"]
mod cases;
#[path = "identity/fixtures.rs"]
pub mod identity_fixture;

/// Every test in this target runs alone. In parallel, the tests' concurrent
/// template database copies, bulk inserts and Garage writes saturate the gate
/// PostgreSQL's WAL writer for 30-60 s, so 30 s worker leases expire (LeaseLost)
/// and lock waits time out (55P03), and timing measurements lose meaning (CL-774).
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn serial() -> tokio::sync::MutexGuard<'static, ()> {
    SERIAL.lock().await
}

#[tokio::test]
async fn schedule_capture_trash_and_typed_exports() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_none() {
        assert!(std::env::var_os("CHECKLIST_TEST_DATABASE_URL").is_none());
        eprintln!("object_retention skipped: disposable PostgreSQL and Garage are unset");
        return;
    }
    cases::exercise().await;
}

#[tokio::test]
async fn schedule_20000_objects_bounded_pages() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_none() {
        assert!(std::env::var_os("CHECKLIST_TEST_DATABASE_URL").is_none());
        return;
    }
    cases::large_schedule().await;
}

#[tokio::test]
async fn schedule_reasons_match_clear_object_reason_v2() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_none() {
        return;
    }
    cases::reason_parity().await;
}

#[tokio::test]
async fn automatic_candidate_5000_held_objects_within_lane_budget() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_none() {
        return;
    }
    cases::held_candidates().await;
}

#[tokio::test]
async fn restart_before_protected_copy() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_none() {
        return;
    }
    cases::restart_before_protected_copy().await;
}

#[tokio::test]
async fn clear_schedule_revocation_before_copy_refuses_new_effect() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_some() {
        cases::clear_revoked(cases::RevokeAt::BeforeCopy).await;
    }
}

#[tokio::test]
async fn clear_schedule_revocation_during_copy_refuses_removal() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_some() {
        cases::clear_revoked(cases::RevokeAt::DuringCopy).await;
    }
}

#[tokio::test]
async fn clear_schedule_revocation_after_admission_reconciles_removal() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_some() {
        cases::clear_revoked(cases::RevokeAt::AfterAdmission).await;
    }
}

#[tokio::test]
async fn restart_after_interrupted_dump() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_none() {
        return;
    }
    cases::restart_capture("dump").await;
}

#[tokio::test]
async fn restart_after_partial_manifest() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_none() {
        return;
    }
    cases::restart_capture("manifest").await;
}

#[tokio::test]
async fn restart_after_capture_dispatch_before_upload() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_none() {
        return;
    }
    cases::restart_capture("upload").await;
}

#[tokio::test]
async fn count_prune_reclaims_only_admitted_backup_files() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_none() {
        return;
    }
    cases::count_prune().await;
}

#[tokio::test]
async fn incomplete_prune_replays_without_catalog_count_or_manifest_file() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_none() {
        return;
    }
    cases::incomplete_prune().await;
}

#[tokio::test]
async fn schedule_pages_fit_the_byte_budget() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_none() {
        return;
    }
    cases::schedule_page_bytes().await;
}

#[tokio::test]
async fn pg_dump_and_isolated_restore_use_the_exported_snapshot() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_4B_PG_TOOLS").is_none() {
        return;
    }
    cases::real_pg_dump().await;
}

#[tokio::test]
async fn successful_and_aborted_private_worker_leave_no_plaintext_backup() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_4B_PG_TOOLS").is_some() {
        cases::private_worker_keeps_capture_ciphertext_only().await;
    }
}

#[tokio::test]
async fn exhausted_capture_worker_aborts_barrier_and_unblocks_next_backup() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_some() {
        cases::exhausted_capture_recovers_and_unblocks_next_backup().await;
    }
}

#[tokio::test]
async fn exhausted_capture_with_invalid_scratch_preserves_check_and_unblocks_worker() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_some() {
        cases::exhausted_capture_invalid_scratch_preserves_check_and_unblocks_worker().await;
    }
}

#[tokio::test]
async fn exhausted_capture_transient_unlink_retries_after_terminalization() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_some() {
        cases::exhausted_capture_transient_unlink_retries_after_terminalization().await;
    }
}

#[tokio::test]
async fn seal_object_delta_covers_only_what_the_base_and_earlier_deltas_miss() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_none() {
        return;
    }
    cases::object_delta().await;
}

#[tokio::test]
async fn incremental_zero_delta_and_reflink_from_v1() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_some() {
        cases::incremental_async::incremental_zero_delta_and_reflink_from_v1().await;
    }
}

#[tokio::test]
async fn wal_snapshot_and_continuous_preseal() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_some() {
        cases::incremental_async::wal_snapshot_and_continuous_preseal().await;
    }
}

#[tokio::test]
async fn narrowed_barrier_and_resumable_retirement() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_some() {
        cases::incremental_async::narrowed_barrier_and_resumable_retirement().await;
    }
}
