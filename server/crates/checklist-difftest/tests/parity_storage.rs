pub use checklist_difftest_support::assembly as assembly;
pub use checklist_difftest_support::identity as identity_fixture;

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
