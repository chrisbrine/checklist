//! 4B on the disposable PostgreSQL 19 and Garage 2.6 service gate.
#[path = "object_retention/cases.rs"]
mod cases;
pub use checklist_difftest_support::identity as identity_fixture;

use cases::serial;

#[checklist_test_pg::pg_test]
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

#[checklist_test_pg::pg_test]
async fn automatic_candidate_5000_held_objects_within_lane_budget() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_none() {
        return;
    }
    cases::held_candidates().await;
}

#[checklist_test_pg::pg_test]
async fn restart_before_protected_copy() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_none() {
        return;
    }
    cases::restart_before_protected_copy().await;
}

#[checklist_test_pg::pg_test]
async fn clear_schedule_revocation_before_copy_refuses_new_effect() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_some() {
        cases::clear_revoked(cases::RevokeAt::BeforeCopy).await;
    }
}

#[checklist_test_pg::pg_test]
async fn clear_schedule_revocation_during_copy_refuses_removal() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_some() {
        cases::clear_revoked(cases::RevokeAt::DuringCopy).await;
    }
}

#[checklist_test_pg::pg_test]
async fn clear_schedule_revocation_after_admission_reconciles_removal() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_some() {
        cases::clear_revoked(cases::RevokeAt::AfterAdmission).await;
    }
}

#[checklist_test_pg::pg_test]
async fn schedule_pages_fit_the_byte_budget() {
    let _serial = serial().await;
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_none() {
        return;
    }
    cases::schedule_page_bytes().await;
}

#[path = "pass40_cl845/mod.rs"]
mod suite_pass40_cl845;
