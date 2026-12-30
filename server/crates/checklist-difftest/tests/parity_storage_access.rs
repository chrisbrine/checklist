pub use checklist_difftest_support::assembly as assembly;
pub use checklist_difftest_support::identity as identity_fixture;

mod parity {
    #[path = "upload/operation_result.rs"]
    mod operation_result;
    mod storage {
        mod reauth;
        mod service;

        use super::{operation_result::operation_result, storage_cases::storage_cases};

        storage_cases! {
            service::rust_client_requires_the_configured_ca_and_certificate_name =>
                "requires the assembled TLS endpoint",
            service::bootstrap_service_identity_and_installation_backup_retention =>
                "requires assembled service metadata and owner routes",
            reauth::signed_owner_reauth_replaces_family_and_refuses_replay =>
                "requires assembled owner reauthentication",
        }
    }
    mod storage_cases;
}
