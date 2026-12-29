//! Disposable PostgreSQL 19 integration tests for `checklist-store-integrations` (`CL-744`).

mod integration_store {
    mod actions_purge;
    mod batching;
    mod cl997_regressions;
    mod connections_links;
    mod fixture;
    mod intake_items;
    mod oauth_rotation;
    mod on_access;
    mod rework_guards;
    mod runs_restore;
}
