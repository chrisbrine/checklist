//! Pass 36 (CL-662): Check the installed skill, app prompts, generated provider prompts,
//! and live MCP catalog together against an isolated server, plus negative-fixture checks.

pub use checklist_difftest_support::identity as identity_fixture;
pub(crate) use checklist_difftest_support::https as pass36_https;
pub(crate) use checklist_difftest_support::s3_stub as s3_stub;

mod pass36_skill_catalog {
    pub(super) mod catalog;
    pub(super) mod catalog_offline;
    pub(super) mod examples_bulk;
    pub(super) mod examples_core;
    pub(super) mod examples_lifecycle;
    pub(super) mod examples_review;
    pub(super) mod fixtures;
    pub(super) mod harness;
    pub(super) mod harness_bootstrap;
    pub(super) mod prompt_audit;
    pub(super) mod schema_walk;
    pub(super) mod skill_audit;
    pub(super) mod skill_examples;
    pub(super) mod skill_tokens;
}

use pass36_skill_catalog::{
    examples_core, examples_lifecycle, fixtures, harness, prompt_audit, skill_audit,
};

/// Standalone packaged-skill, app-prompt, and negative-fixture verification.
/// Always runs even when `CHECKLIST_TEST_DATABASE_URL` is unset (no PG 19 needed).
#[checklist_test_pg::pg_test]
fn cl662_packaged_skill_app_prompts_and_negative_fixtures_offline() {
    fixtures::run_standalone_clean_audit();
}

/// Live isolated PostgreSQL 19 + HTTPS + ObjectStack check auditing:
/// - packaged installed skill (`install_skill.py --apply` for Claude, Codex, Gemini),
/// - Mac & web app prompts,
/// - live server `initialize` + per-role `tools/list` catalogs,
/// - negative fixtures against the live catalog,
/// - all 8 workflow example areas + expected refusal guidance + `review_prepare` prompts.
#[tokio::test]
async fn cl662_installed_skill_prompts_and_live_catalog_end_to_end() {
    let Some(env) = harness::SkillCatalogEnv::try_start().await else {
        return;
    };
    let live_catalog = env.fetch_live_catalog().await;

    let installed = skill_audit::InstalledSkillHome::install_from_repo();
    for root in [&installed.claude, &installed.codex, &installed.gemini] {
        let findings = skill_audit::audit_skill_package(root, &live_catalog);
        assert!(
            findings.is_empty(),
            "installed skill drift against live catalog ({}): {findings:#?}",
            root.display()
        );
    }

    let app_findings = prompt_audit::audit_repo_app_prompts(&live_catalog);
    assert!(
        app_findings.is_empty(),
        "app prompt drift against live catalog: {app_findings:#?}"
    );

    fixtures::run_negative_fixtures(&live_catalog);
    examples_core::run(&env).await;
    examples_lifecycle::run(&env, &live_catalog).await;
}
