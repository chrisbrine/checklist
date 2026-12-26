//! Disposable PostgreSQL 19 integration tests for `checklist-store-integrations` (`CL-744`).

mod integration_store {
    mod actions_purge;
    mod connections_links;
    mod fixture;
    mod intake_items;
    mod runs_restore;
}
