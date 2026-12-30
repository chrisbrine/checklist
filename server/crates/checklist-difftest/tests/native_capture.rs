//! Package 6D. All repositories, host identities, credentials and data are fixtures.

use checklist_store_native::source_capture;

pub use checklist_difftest_support::identity as identity_fixture;
#[path = "native_capture/objects.rs"]
mod objects;
#[path = "native_capture/service.rs"]
mod service;

#[checklist_test_pg::pg_test]
async fn native_capture() {
    match (
        std::env::var_os("CHECKLIST_6D_SCRATCH"),
        std::env::var_os("CHECKLIST_TEST_DATABASE_URL"),
        std::env::var_os("CHECKLIST_TEST_S3_ADDR"),
    ) {
        (Some(root), Some(_), Some(_)) => {
            tokio::time::timeout(
                std::time::Duration::from_secs(90),
                service::exercise(std::path::Path::new(&root)),
            )
            .await
            .expect("bounded source qualification");
        }
        (None, None, None) => eprintln!("native_capture skipped: run the disposable service gate"),
        _ => panic!("source gate needs its CLI capture, PostgreSQL and Garage"),
    }
}

#[tokio::test]
async fn source_backed_submit_recaptures_after_takeover() {
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_none() {
        eprintln!(
            "source recovery skipped: run with the disposable PostgreSQL and Garage fixtures"
        );
        return;
    }
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        service::source_backed_submit_recaptures_after_takeover(),
    )
    .await
    .expect("bounded source recovery");
}

#[checklist_test_pg::pg_test]
async fn mixed_source_artifact_approval() {
    let Some(root) = std::env::var_os("CHECKLIST_6D_SCRATCH") else {
        eprintln!("mixed_source_artifact_approval skipped: run the disposable service gate");
        return;
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(90),
        service::exercise_mixed_approval(std::path::Path::new(&root)),
    )
    .await
    .expect("bounded mixed-evidence approval");
}

#[checklist_test_pg::pg_test]
async fn container_scope_source_capture() {
    let Some(root) = std::env::var_os("CHECKLIST_6D_SCRATCH") else {
        eprintln!("container_scope_source_capture skipped: run the disposable service gate");
        return;
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(90),
        service::exercise_container(std::path::Path::new(&root)),
    )
    .await
    .expect("bounded container source capture");
}
