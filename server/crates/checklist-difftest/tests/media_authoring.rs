//! Package 3Ga: signed HTTP and PostgreSQL, plus the opt-in in-process Swift reference.
#![allow(dead_code)]

#[path = "identity/fixtures.rs"]
mod identity_fixture;
#[cfg(target_os = "macos")]
#[path = "media_authoring/reference.rs"]
mod reference;
#[path = "media_authoring/scenarios.rs"]
mod scenarios;

const SCOPED: &str = include_str!("../fixtures/3Ga/scoped-authoring.json");

#[tokio::test]
async fn scoped_authoring() {
    assert!(
        std::env::var_os("CHECKLIST_TEST_DATABASE_URL").is_some(),
        "use a disposable PostgreSQL 19 database"
    );
    let trace = scenarios::run(SCOPED).await;
    println!(
        "3Ga trace SHA-256 {}",
        checklist_domain::media_authoring::sha256(&serde_json::to_vec(&trace).unwrap())
    );
}

#[tokio::test]
async fn publication_head_storage() {
    assert!(
        std::env::var_os("CHECKLIST_TEST_DATABASE_URL").is_some(),
        "use a disposable PostgreSQL 19 database"
    );
    scenarios::manifest_and_authority().await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "requires the fixed Swift reference workspace and disposable PostgreSQL 19"]
async fn paired_3ga() {
    assert!(std::env::var_os("CHECKLIST_TEST_DATABASE_URL").is_some());
    let swift = reference::run(SCOPED);
    let start = std::time::Instant::now();
    let rust = scenarios::run(SCOPED).await;
    for (id, expected) in swift.as_object().expect("Swift trace") {
        assert_eq!(rust[id], *expected, "3Ga step {id}");
    }
    assert_eq!(
        rust.as_object().unwrap().len(),
        swift.as_object().unwrap().len()
    );
    println!(
        "3Ga PostgreSQL {:?}; paired Swift observations matched",
        start.elapsed()
    );
}
