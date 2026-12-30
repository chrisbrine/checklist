//! Runs the real object crate, edge and Garage against the disposable 2F stack.

#[path = "object_lifecycle/admission.rs"]
mod admission;
#[path = "object_lifecycle/gate.rs"]
mod gate;
pub use checklist_difftest_support::identity as identity_fixture;

pub(crate) fn has_4a_services() -> bool {
    match (
        std::env::var_os("CHECKLIST_TEST_DATABASE_URL"),
        std::env::var_os("CHECKLIST_TEST_S3_ADDR"),
    ) {
        (Some(_), Some(_)) => true,
        (None, None) if std::env::var_os("CHECKLIST_REQUIRE_4A_SERVICES").is_none() => {
            eprintln!("object_lifecycle skipped: disposable PostgreSQL and Garage are unset");
            false
        }
        _ => panic!("set both disposable PostgreSQL and Garage service-gate endpoints"),
    }
}

pub(crate) fn http_client_builder() -> reqwest::ClientBuilder {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
}
