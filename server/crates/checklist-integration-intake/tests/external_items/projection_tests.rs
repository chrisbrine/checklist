//! Tests for `checklist-store-tickets` source projections, `sources` facet,
//! and `source_provider` / `external_state` filtering (`CL-755`).

use checklist_store_tickets::{
    ProjectionFields, SourceFilter, external_sources_facet, filter_tasks_by_source, project_many,
    raw,
};

use super::harness::{Cl755Fixture, PROJ};

#[tokio::test]
async fn ticket_projection_hydrates_source_facet_and_filters_by_provider_and_state() {
    let fx = Cl755Fixture::open().await;
    seed_projection_items(&fx).await;
    verify_projected_rows(&fx).await;
    verify_facets_and_filters(&fx).await;
    fx.teardown().await;
}

async fn seed_projection_items(fx: &Cl755Fixture) {
    fx.insert_ticket("task-gh-open", "EXT-10", "GitHub open")
        .await;
    fx.insert_ticket("task-sentry-res", "EXT-11", "Sentry resolved")
        .await;
    fx.insert_ticket("task-unlinked", "EXT-12", "Pure local ticket")
        .await;
    let gh_conn = fx.seed_connection("github", "github.com").await;
    let gh_link = fx
        .seed_link(&gh_conn, "github", "github.com", "acme/app")
        .await;
    let se_conn = fx.seed_connection("sentry", "sentry.io").await;
    let se_link = fx
        .seed_link(&se_conn, "sentry", "sentry.io", "acme/backend")
        .await;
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
          clock_timestamp(), decode(repeat('cc', 32), 'hex'), clock_timestamp(), clock_timestamp())",
    )
    .bind(PROJ).bind(&gh_link).bind(&se_link).execute(&fx.pool).await.unwrap();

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
    .bind(PROJ).bind(&gh_link).bind(&gh_conn).execute(&fx.pool).await.unwrap();
}

async fn verify_projected_rows(fx: &Cl755Fixture) {
    let mut conn = fx.pool.acquire().await.unwrap();
    let rows = vec![
        raw(&mut conn, PROJ, "task-gh-open").await.unwrap(),
        raw(&mut conn, PROJ, "task-sentry-res").await.unwrap(),
        raw(&mut conn, PROJ, "task-unlinked").await.unwrap(),
    ];
    let projected = project_many(&mut conn, PROJ, rows, ProjectionFields::ALL)
        .await
        .unwrap();
    let gh = &projected[0]["source"];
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
    let se = &projected[1]["source"];
    assert_eq!(
        (
            &se["provider_id"],
            &se["normalized_state"],
            &se["state_label"]
        ),
        (
            &serde_json::json!("sentry"),
            &serde_json::json!("closed"),
            &serde_json::json!("Resolved")
        )
    );
    assert_eq!(se["update_failed"], false);
    assert!(projected[2].get("source").is_none());
}

async fn verify_facets_and_filters(fx: &Cl755Fixture) {
    let mut conn = fx.pool.acquire().await.unwrap();
    let facets = external_sources_facet(&mut conn, &[PROJ]).await.unwrap();
    assert_eq!(facets.len(), 2);
    assert_eq!(
        (&facets[0]["id"], &facets[0]["count"]),
        (&serde_json::json!("github"), &serde_json::json!(1))
    );
    assert_eq!(
        (&facets[1]["id"], &facets[1]["count"]),
        (&serde_json::json!("sentry"), &serde_json::json!(1))
    );

    let cases: [(&str, Option<&str>, Option<&str>); 4] = [
        ("task-gh-open", Some("github"), None),
        ("task-sentry-res", None, Some("closed")),
        ("task-gh-open", None, Some("update_failed")),
        ("task-unlinked", Some("none"), None),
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
