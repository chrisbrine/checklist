//! Shared disposable PostgreSQL 19 bootstrap and template cloning for workspace tests.

#[cfg(feature = "difftest-fixture")]
pub mod integration;
#[cfg(feature = "difftest-fixture")]
pub mod pg;

#[cfg(feature = "difftest-fixture")]
pub use checklist_test_pg_macros::{integration_test, pg_test};
#[cfg(feature = "difftest-fixture")]
pub use integration::IntegrationTempDb;
#[cfg(feature = "difftest-fixture")]
pub use pg::{
    clone_from_template, clone_migrated_database, connect_control, counted_pool,
    create_disposable_database, disposable_endpoint, disposable_pool, drop_disposable_database,
    exec_ddl, has_disposable_db, has_integration_db, try_disposable_endpoint,
    try_integration_endpoint, wait_for_zero_sessions,
};
