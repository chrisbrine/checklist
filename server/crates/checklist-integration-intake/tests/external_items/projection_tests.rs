//! Tests for `checklist-store-tickets` source projections, `sources` facet,
//! `source_provider` / `external_state` filtering, and registry-driven metadata
//! for a 4th registered provider (`CL-755`, `CL-757` Finding #4).

use checklist_domain::protocol::dto::{DetailProviderDto, registered_provider_meta};
use checklist_integration_core::{DisplayNoun, IntegrationProviderRegistry, ProviderCategory};
use checklist_integration_intake::external_items::sync_provider_meta_registry;
use checklist_store_tickets::{
    ProjectionFields, SourceFilter, external_sources_facet, filter_tasks_by_source, project_many,
    raw,
};

use super::harness::{Cl755Fixture, PROJ, github_manifest};
use crate::common::fake_manifest;

#[checklist_test_pg::integration_test]
async fn ticket_projection_hydrates_source_facet_and_filters_by_provider_and_state() {
    let fx = Cl755Fixture::open().await;
    register_test_providers();
    seed_projection_items(&fx).await;
    verify_projected_rows(&fx).await;
    verify_facets_and_filters(&fx).await;
    verify_fourth_provider_detail_dto();
    fx.teardown().await;
}

fn register_test_providers() {
    let sentry = fake_manifest(
        "sentry",
        "Sentry",
        "Sentry errors",
        "sentry.io",
        &["sentry.io", "*.sentry.io"],
    );
    let mut example = fake_manifest(
        "example_tracker",
        "Example Tracker",
        "Example Tracker bugs",
        "tracker.example.test",
        &["tracker.example.test", "api.tracker.example.test"],
    );
    example.category = ProviderCategory::IssueTracker;
    example.item_noun = DisplayNoun {
        singular: "bug".into(),
        plural: "bugs".into(),
    };
    example.scope_noun = DisplayNoun {
        singular: "board".into(),
        plural: "boards".into(),
    };
    let mut acme_errors = fake_manifest(
        "acme_errors",
        "Acme Errors",
        "Acme crashes",
        "errors.acme.test",
        &["errors.acme.test"],
    );
    acme_errors.category = ProviderCategory::ErrorMonitor;
    acme_errors.item_noun = DisplayNoun {
        singular: "crash".into(),
        plural: "crashes".into(),
    };
    acme_errors.capabilities.resolve = true;
    acme_errors.capabilities.close = false;
    acme_errors.capabilities.comment = true;
    acme_errors.capabilities.reopen = false;
    let registry = IntegrationProviderRegistry::builder()
        .register_manifest(github_manifest())
        .unwrap()
        .register_manifest(sentry)
        .unwrap()
        .register_manifest(example)
        .unwrap()
        .register_manifest(acme_errors)
        .unwrap()
        .build();
    sync_provider_meta_registry(&registry);
}

async fn seed_projection_items(fx: &Cl755Fixture) {
    for (id, key, title) in [
        ("task-gh-open", "EXT-10", "GitHub open"),
        ("task-sentry-res", "EXT-11", "Sentry resolved"),
        ("task-unlinked", "EXT-12", "Pure local ticket"),
        ("task-example", "EXT-13", "Fourth provider bug"),
    ] {
        fx.insert_ticket(id, key, title).await;
    }
    let gh_conn = fx.seed_connection("github", "github.com").await;
    let gh_link = fx
        .seed_link(&gh_conn, "github", "github.com", "acme/app")
        .await;
    let se_conn = fx.seed_connection("sentry", "sentry.io").await;
    let se_link = fx
        .seed_link(&se_conn, "sentry", "sentry.io", "acme/backend")
        .await;
    let ex_conn = fx
        .seed_connection("example_tracker", "tracker.example.test")
        .await;
    let ex_link = fx
        .seed_link(
            &ex_conn,
            "example_tracker",
            "tracker.example.test",
            "core/board",
        )
        .await;
    insert_projection_external_rows(fx, &gh_link, &se_link, &ex_link).await;
    insert_failed_action(fx, &gh_link, &gh_conn).await;
}

async fn insert_projection_external_rows(
    fx: &Cl755Fixture,
    gh_link: &str,
    se_link: &str,
    ex_link: &str,
) {
    sqlx::query(
        "INSERT INTO checklist.external_items (
             id, provider_id, host, external_scope, external_id, regression_generation,
             external_key, short_ref, url, project_id, link_id, task_id, relation_kind,
             disposition, normalized_state, state_label, visibility, first_retrieved_at,
             observed_at, content_sha256, created_at, updated_at
         ) VALUES
         ('ext-gh-1', 'github', 'github.com', 'acme/app', '10', 0,
          'acme/app#10', '#10', 'https://github.com/acme/app/issues/10', $1, $2, 'task-gh-open',
          'imported', 'imported', 'open', 'Open', 'public', clock_timestamp(),
          clock_timestamp(), decode(repeat('aa', 32), 'hex'), clock_timestamp(), clock_timestamp()),
         ('ext-gh-2', 'github', 'github.com', 'acme/app', '11', 0,
          'acme/app#11', '#11', 'https://github.com/acme/app/issues/11', $1, $2, 'task-gh-open',
          'linked', 'linked', 'open', 'Open', 'public', clock_timestamp(),
          clock_timestamp(), decode(repeat('bb', 32), 'hex'), clock_timestamp(), clock_timestamp()),
         ('ext-se-1', 'sentry', 'sentry.io', 'acme/backend', '900', 0,
          'APP-900', 'APP-900', 'https://sentry.io/issues/900/', $1, $3, 'task-sentry-res',
          'imported', 'imported', 'resolved', 'Resolved', 'private', clock_timestamp(),
          clock_timestamp(), decode(repeat('cc', 32), 'hex'), clock_timestamp(), clock_timestamp()),
         ('ext-ex-1', 'example_tracker', 'tracker.example.test', 'core/board', 'EX-42', 0,
          'BOARD-42', 'BOARD-42', 'https://tracker.example.test/bugs/42', $1, $4, 'task-example',
          'imported', 'imported', 'open', 'Open', 'private', clock_timestamp(),
          clock_timestamp(), decode(repeat('dd', 32), 'hex'), clock_timestamp(), clock_timestamp())",
    )
    .bind(PROJ)
    .bind(gh_link)
    .bind(se_link)
    .bind(ex_link)
    .execute(&fx.pool)
    .await
    .unwrap();
}

async fn insert_failed_action(fx: &Cl755Fixture, gh_link: &str, gh_conn: &str) {
    sqlx::query(
        "INSERT INTO checklist.integration_actions (
             id, project_id, task_id, external_item_id, link_id, connection_id,
             trigger_event, action_kind, idempotency_marker, comment_body,
             state, attempts, max_attempts, due_at, completed_at, created_at, updated_at
         ) VALUES (
             'act-fail-1', $1, 'task-gh-open', 'ext-gh-1', $2, $3,
             'done', 'close_completed', 'marker-fail-1', 'Fixed.',
             'failed', 3, 10, clock_timestamp(), clock_timestamp(), clock_timestamp(), clock_timestamp()
         )",
    )
    .bind(PROJ)
    .bind(gh_link)
    .bind(gh_conn)
    .execute(&fx.pool)
    .await
    .unwrap();
}

async fn verify_projected_rows(fx: &Cl755Fixture) {
    let mut conn = fx.pool.acquire().await.unwrap();
    let rows = vec![
        raw(&mut conn, PROJ, "task-gh-open").await.unwrap(),
        raw(&mut conn, PROJ, "task-sentry-res").await.unwrap(),
        raw(&mut conn, PROJ, "task-unlinked").await.unwrap(),
        raw(&mut conn, PROJ, "task-example").await.unwrap(),
    ];
    let projected = project_many(&mut conn, PROJ, rows, ProjectionFields::ALL)
        .await
        .unwrap();
    assert_github_source(&projected[0]["source"]);
    assert_sentry_and_fourth_sources(
        &projected[1]["source"],
        &projected[2],
        &projected[3]["source"],
    );
}

fn assert_github_source(gh: &serde_json::Value) {
    assert_eq!(
        (&gh["provider_id"], &gh["provider_name"], &gh["category"]),
        (
            &serde_json::json!("github"),
            &serde_json::json!("GitHub"),
            &serde_json::json!("code_host")
        )
    );
    assert_eq!(
        (
            &gh["external_key"],
            &gh["normalized_state"],
            &gh["visibility"]
        ),
        (
            &serde_json::json!("acme/app#10"),
            &serde_json::json!("open"),
            &serde_json::json!("public")
        )
    );
    assert_eq!(
        (&gh["url"], &gh["more_count"], &gh["update_failed"]),
        (
            &serde_json::json!("https://github.com/acme/app/issues/10"),
            &serde_json::json!(1),
            &serde_json::json!(true)
        )
    );
}

fn assert_sentry_and_fourth_sources(
    se: &serde_json::Value,
    unlinked: &serde_json::Value,
    ex: &serde_json::Value,
) {
    assert_eq!(
        (
            &se["provider_id"],
            &se["provider_name"],
            &se["category"],
            &se["normalized_state"]
        ),
        (
            &serde_json::json!("sentry"),
            &serde_json::json!("Sentry"),
            &serde_json::json!("error_monitor"),
            &serde_json::json!("closed")
        )
    );
    assert_eq!(se["update_failed"], false);
    assert!(unlinked.get("source").is_none());
    assert_eq!(
        (&ex["provider_id"], &ex["provider_name"], &ex["category"]),
        (
            &serde_json::json!("example_tracker"),
            &serde_json::json!("Example Tracker"),
            &serde_json::json!("issue_tracker")
        )
    );
}

async fn verify_facets_and_filters(fx: &Cl755Fixture) {
    let mut conn = fx.pool.acquire().await.unwrap();
    let facets = external_sources_facet(&mut conn, &[PROJ]).await.unwrap();
    assert_eq!(facets.len(), 3);
    assert_eq!(
        (&facets[0]["id"], &facets[0]["name"], &facets[0]["count"]),
        (
            &serde_json::json!("example_tracker"),
            &serde_json::json!("Example Tracker"),
            &serde_json::json!(1)
        )
    );
    assert_eq!(
        (&facets[1]["id"], &facets[1]["name"], &facets[1]["count"]),
        (
            &serde_json::json!("github"),
            &serde_json::json!("GitHub"),
            &serde_json::json!(1)
        )
    );
    assert_eq!(
        (&facets[2]["id"], &facets[2]["name"], &facets[2]["count"]),
        (
            &serde_json::json!("sentry"),
            &serde_json::json!("Sentry"),
            &serde_json::json!(1)
        )
    );

    let cases: [(&str, Option<&str>, Option<&str>); 5] = [
        ("task-gh-open", Some("github"), None),
        ("task-sentry-res", None, Some("closed")),
        ("task-gh-open", None, Some("update_failed")),
        ("task-unlinked", Some("none"), None),
        ("task-example", Some("example_tracker"), Some("open")),
    ];
    for (expected, provider, state) in cases {
        let filter = SourceFilter {
            source_provider: provider.map(str::to_owned),
            external_state: state.map(str::to_owned),
        };
        let found = filter_tasks_by_source(&mut conn, &[PROJ], &filter)
            .await
            .unwrap();
        assert_eq!(found.len(), 1, "expected 1 row for {provider:?}/{state:?}");
        assert!(found.contains(&(PROJ.into(), expected.into())));
    }
}

fn verify_fourth_provider_detail_dto() {
    let map = registered_provider_meta();
    let meta = map
        .get("example_tracker")
        .expect("4th provider registered from IntegrationProviderRegistry");
    let dto = DetailProviderDto::from_projection_meta(meta);
    assert_eq!(dto.id, "example_tracker");
    assert_eq!(dto.display_name, "Example Tracker");
    assert_eq!(dto.category, "issue_tracker");
    assert_eq!(
        dto.host_allowlist_templates,
        vec![
            "tracker.example.test".to_owned(),
            "api.tracker.example.test".to_owned()
        ]
    );
    assert_eq!(dto.item_noun.as_ref().unwrap().singular, "bug");
    assert_eq!(dto.scope_noun.as_ref().unwrap().plural, "boards");
    let err_meta = map
        .get("acme_errors")
        .expect("4th error_monitor provider registered from IntegrationProviderRegistry");
    assert_eq!(err_meta.category, "error_monitor");
    assert!(err_meta.supports_resolve);
    assert!(!err_meta.supports_close);
    assert!(err_meta.supports_comment);
    assert!(!err_meta.supports_reopen);
    let err_dto = DetailProviderDto::from_projection_meta(err_meta);
    assert_eq!(err_dto.category, "error_monitor");
    assert_eq!(err_dto.item_noun.as_ref().unwrap().singular, "crash");
}
