#[path = "assembly/mod.rs"]
pub mod assembly;
#[path = "identity_support/core.rs"]
pub mod identity_fixture;

mod parity {
    mod media_records;
    #[path = "project_bulk.rs"]
    mod projects;
    mod protected_copy;
    mod storage;
    mod storage_cases;
    mod tickets;
    mod upload;
}
