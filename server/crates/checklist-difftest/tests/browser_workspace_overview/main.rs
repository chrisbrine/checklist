//! PostgreSQL 19 integration suite for CL-908 (`CL-865 2A`):
//! shared Overview counts, work-health ranking, summary search, Project Info,
//! independent per-slice grants, revocation, and the 2,048-project cap.

pub use checklist_difftest_support::identity as fixtures;
pub use checklist_difftest_support::browser::net as net;
pub use checklist_difftest_support::browser::reader as reader;
#[path = "../browser_support/shared_pages.rs"]
mod shared_pages;

mod helpers;
mod seed;
mod test_grants_and_scale;
mod test_overview_parity;
mod test_project_info;
mod test_project_rank;
mod test_summary_search;

#[checklist_test_pg::pg_test]
async fn native_owner_web_and_browser_overview_eligibility_and_cutoff_parity() {
    test_overview_parity::run_eligibility_and_cutoff_parity().await;
}

#[checklist_test_pg::pg_test]
async fn native_owner_web_and_browser_work_health_ranking_parity() {
    test_overview_parity::run_work_health_parity().await;
}

#[checklist_test_pg::pg_test]
async fn project_counts_rank_globally_before_preview_and_page_caps() {
    test_overview_parity::run_global_project_ranking().await;
}

#[checklist_test_pg::pg_test]
async fn parity_fixture_with_snoozed_hidden_archived_and_revoked_projects() {
    test_summary_search::run_parity_fixture().await;
}

#[checklist_test_pg::pg_test]
async fn summary_search_paging_no_hidden_text_and_slice_isolation() {
    test_summary_search::run_search_and_isolation().await;
}

#[checklist_test_pg::pg_test]
async fn project_info_view_mutual_exclusivity_audience_filtering_and_etags() {
    test_project_info::run().await;
}

#[checklist_test_pg::pg_test]
async fn the_mac_app_knows_every_name_of_its_overview_and_project_info() {
    test_project_info::run_page_names().await;
}

#[checklist_test_pg::pg_test]
async fn per_slice_grants_exclude_unauthorized_attempts_and_reviews() {
    test_grants_and_scale::run_per_slice_overview_gating().await;
}

#[checklist_test_pg::pg_test]
async fn project_cap_and_paging_cover_2048_active_projects() {
    test_grants_and_scale::run_2048_project_cap().await;
}
