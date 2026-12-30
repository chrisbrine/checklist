//! Disposable PostgreSQL 19 regression tests for CL-744 review rework:
//! - `Unlinked` short-circuits intake without allocating `regression_generation = 1`
//! - `link_existing_ticket` relinks `unlinked` / `skipped_*` rows in place while refusing live/purged rows
//! - Lazy `source:<provider>` creation advances `projects.taxonomy_revision`, writes `project_revisions`,
//!   and emits `tag_updated` (without redundant bumps on subsequent imports)
//! - Mixed-case hostnames normalize to ASCII lowercase at the store boundary

use checklist_integration_core::{
    ExternalVisibility, IntegrationRefusalCode, NormalizedExternalState,
};
use checklist_store_integrations::{
    ExternalItemDisposition, ExternalItemIdentity, IntakeOutcome, LinkExistingTicketInput,
    RecordSkippedItemInput,
};
use serde_json::Value;
use time::OffsetDateTime;

use super::fixture::{PgFixture, sample_connection_input, sample_intake_input, sample_link_input};

#[checklist_test_pg::integration_test]
async fn unlink_blocks_duplicate_intake_and_relink_reattaches_in_place() {
    let fx = PgFixture::open().await;
    let (_conn_id, link_id) = fx.seed_github_link("acme/relink-repo").await;
    let (task_1, item_id) = fx.import_created(&link_id, "601").await;

    let unlinked = fx
        .store
        .unlink_external_item("proj-a", &item_id)
        .await
        .unwrap();
    assert_eq!(
        (unlinked.disposition, unlinked.task_id),
        (ExternalItemDisposition::Unlinked, None)
    );

    // Subsequent check run on an Unlinked item MUST NOT create a duplicate Draft or generation 1.
    let retry = fx
        .store
        .import_item_atomic(&sample_intake_input(
            &link_id,
            fx.identity.incarnation,
            "601",
        ))
        .await
        .unwrap();
    assert!(matches!(
        retry,
        IntakeOutcome::AlreadySkipped(ref rec)
            if rec.id == item_id
                && rec.disposition == ExternalItemDisposition::Unlinked
                && rec.identity.regression_generation == 0
    ));
    let (tickets, items): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM checklist.tickets WHERE project_id = 'proj-a'),
                (SELECT count(*) FROM checklist.external_items WHERE project_id = 'proj-a')",
    )
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert_eq!((tickets, items), (1, 1));

    let (task_2, _) = fx.import_created(&link_id, "602").await;
    assert_relink_unlinked_and_live_refusal(&fx, &link_id, &item_id, (&task_1, &task_2)).await;
    assert_relink_skipped_and_purged_refusal(&fx, &link_id, &item_id, &task_1).await;
    fx.teardown().await;
}

async fn assert_relink_unlinked_and_live_refusal(
    fx: &PgFixture,
    link_id: &str,
    unlinked_item_id: &str,
    tasks: (&str, &str),
) {
    let (task_1, task_2) = tasks;
    let relinked = fx
        .store
        .link_existing_ticket(&make_link_input(link_id, "acme/relink-repo", "601", task_2))
        .await
        .unwrap();
    assert_eq!(
        (
            relinked.id.as_str(),
            relinked.disposition,
            relinked.task_id.as_deref(),
            relinked.identity.regression_generation,
        ),
        (
            unlinked_item_id,
            ExternalItemDisposition::Linked,
            Some(task_2),
            0,
        )
    );
    let dup = fx
        .store
        .link_existing_ticket(&make_link_input(link_id, "acme/relink-repo", "601", task_1))
        .await
        .unwrap_err();
    assert_eq!(
        dup.code(),
        IntegrationRefusalCode::IntegrationItemAlreadyLinked.as_str()
    );
}

async fn assert_relink_skipped_and_purged_refusal(
    fx: &PgFixture,
    link_id: &str,
    item_id: &str,
    task_1: &str,
) {
    for (ext_id, disp) in [
        ("603", ExternalItemDisposition::SkippedClosed),
        ("604", ExternalItemDisposition::SkippedOnlyNew),
    ] {
        let skipped = fx
            .store
            .record_skipped_item(&make_skipped_input(link_id, ext_id, disp))
            .await
            .unwrap();
        let attached = fx
            .store
            .link_existing_ticket(&make_link_input(
                link_id,
                "acme/relink-repo",
                ext_id,
                task_1,
            ))
            .await
            .unwrap();
        assert_eq!(
            (
                attached.id,
                attached.disposition,
                attached.task_id.as_deref()
            ),
            (skipped.id, ExternalItemDisposition::Linked, Some(task_1))
        );
    }
    sqlx::query(
        "UPDATE checklist.external_items
         SET disposition = 'tombstone_purged', task_id = NULL WHERE id = $1",
    )
    .bind(item_id)
    .execute(&fx.pool)
    .await
    .unwrap();
    let err = fx
        .store
        .link_existing_ticket(&make_link_input(link_id, "acme/relink-repo", "601", task_1))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "CONFLICT");
}

#[checklist_test_pg::integration_test]
async fn lazy_source_tag_advances_taxonomy_revision_snapshot_and_event() {
    let fx = PgFixture::open().await;
    let (_conn_id, link_id) = fx.seed_github_link("acme/taxonomy-repo").await;

    let before: (i64, i64, i64) = sqlx::query_as(
        "SELECT revision::bigint, settings_revision::bigint, taxonomy_revision::bigint
         FROM checklist.projects WHERE id = 'proj-a'",
    )
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert_eq!(before, (1, 1, 1));

    let _ = fx.import_created(&link_id, "701").await;
    assert_taxonomy_state(&fx, 2, 1, 1).await;

    // Second import reuses existing source:github tag without bumping taxonomy_revision again.
    let _ = fx.import_created(&link_id, "702").await;
    assert_taxonomy_state(&fx, 2, 1, 1).await;
    fx.teardown().await;
}

async fn assert_taxonomy_state(
    fx: &PgFixture,
    expected_tax_rev: i64,
    expected_snapshots: i64,
    expected_tag_events: i64,
) {
    let tax_rev: i64 = sqlx::query_scalar(
        "SELECT taxonomy_revision::bigint FROM checklist.projects WHERE id = 'proj-a'",
    )
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    let snap_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.project_revisions
         WHERE project_id = 'proj-a' AND family = 'taxonomy_revision'",
    )
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    let details: Value = sqlx::query_scalar(
        "SELECT details FROM checklist.project_revisions
         WHERE project_id = 'proj-a' AND family = 'taxonomy_revision' AND version = $1",
    )
    .bind(expected_tax_rev)
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    let has_source_tag = details["tags"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "source:github");
    let tag_events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.events
         WHERE project_id = 'proj-a' AND entity_kind = 'tag' AND kind = 'tag_updated'",
    )
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert_eq!(
        (tax_rev, snap_count, has_source_tag, tag_events),
        (
            expected_tax_rev,
            expected_snapshots,
            true,
            expected_tag_events
        )
    );
}

#[checklist_test_pg::integration_test]
async fn host_normalization_lowercases_connections_links_and_items() {
    let fx = PgFixture::open().await;
    let conn = fx
        .store
        .create_connection(&sample_connection_input("github", "  GitHub.COM  "))
        .await
        .unwrap();
    assert_eq!(conn.host, "github.com");

    let mut link_a = sample_link_input(&conn.id, "proj-a", "acme/case-repo", None);
    link_a.host = "  GITHUB.Com ".into();
    let created = fx.store.create_link(&link_a).await.unwrap();
    assert_eq!(created.host, "github.com");

    // Mixed-case host cannot bypass integration_links_active_scope_uidx.
    let mut link_b = sample_link_input(&conn.id, "proj-b", "acme/case-repo", None);
    link_b.host = "github.com".into();
    let err = fx.store.create_link(&link_b).await.unwrap_err();
    assert_eq!(
        err.code(),
        IntegrationRefusalCode::IntegrationScopeAlreadyLinked.as_str()
    );

    let (_, item_id) = fx.import_created(&created.id, "801").await;
    let found = fx
        .store
        .lookup_external_item(&ExternalItemIdentity {
            provider_id: "github".into(),
            host: "GitHub.COM".into(),
            external_scope: "acme/case-repo".into(),
            external_id: "801".into(),
            regression_generation: 0,
        })
        .await
        .unwrap()
        .expect("mixed-case lookup finds normalized host");
    assert_eq!(
        (found.id, found.identity.host),
        (item_id, "github.com".into())
    );
    fx.teardown().await;
}

pub(super) fn make_link_input(
    link_id: &str,
    scope: &str,
    ext_id: &str,
    task_id: &str,
) -> LinkExistingTicketInput {
    LinkExistingTicketInput {
        identity: ExternalItemIdentity {
            provider_id: "github".into(),
            host: "github.com".into(),
            external_scope: scope.into(),
            external_id: ext_id.into(),
            regression_generation: 0,
        },
        external_key: format!("#{ext_id}"),
        short_ref: format!("{scope}#{ext_id}"),
        url: format!("https://github.com/{scope}/issues/{ext_id}"),
        project_id: "proj-a".into(),
        link_id: Some(link_id.into()),
        task_id: task_id.into(),
        normalized_state: NormalizedExternalState::Open,
        state_label: "open".into(),
        visibility: ExternalVisibility::Private,
        counts: None,
        last_external_updated_at: None,
        observed_at: OffsetDateTime::now_utc(),
        content_sha256: [3u8; 32],
    }
}

fn make_skipped_input(
    link_id: &str,
    ext_id: &str,
    disposition: ExternalItemDisposition,
) -> RecordSkippedItemInput {
    RecordSkippedItemInput {
        identity: ExternalItemIdentity {
            provider_id: "github".into(),
            host: "github.com".into(),
            external_scope: "acme/relink-repo".into(),
            external_id: ext_id.into(),
            regression_generation: 0,
        },
        external_key: format!("#{ext_id}"),
        short_ref: format!("acme/relink-repo#{ext_id}"),
        url: format!("https://github.com/acme/relink-repo/issues/{ext_id}"),
        project_id: "proj-a".into(),
        link_id: Some(link_id.into()),
        disposition,
        normalized_state: NormalizedExternalState::Closed,
        state_label: "closed".into(),
        visibility: ExternalVisibility::Private,
        counts: None,
        last_external_updated_at: None,
        observed_at: OffsetDateTime::now_utc(),
        content_sha256: [4u8; 32],
    }
}
