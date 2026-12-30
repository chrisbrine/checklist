//! Rework proofs for `CL-748` review findings `f-2`, `f-3` (plus snapshot schema
//! unification for `CL-750`/`CL-755`) and `f-4`.

use std::collections::BTreeMap;
use std::sync::Arc;

use checklist_integration_core::{
    CredentialKind, ExternalActor, ExternalComment, ExternalItem, ExternalItemCounts,
    ExternalScope, ExternalVisibility, FakeIssueSource, FakeItemRecord,
    IntegrationProviderManifest, IntegrationProviderRegistryBuilder, LinkMappingConfig,
    ResolvedCredential, StartMode, TicketKind, TicketPriority,
};
use checklist_integration_intake::{
    FetchLinkContext, PreparedIntakeItem, StagedObjectRef, build_snapshot_json,
    commit_prepared_atomic, map_item_for_intake,
};
use checklist_store_integrations::IntakeOutcome;
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::builders::{fake_edge_credential, fake_manifest, make_github_item, valid_fake_config};
use super::driver::{IntakeLinkRequest, IntakeTestService};
use super::fixture::IntakeFixture;

#[checklist_test_pg::integration_test]
async fn repeat_check_with_new_extra_tags_does_not_bump_taxonomy_revision() {
    let fx = IntakeFixture::open().await;
    let item = make_github_item(
        "acme/tax",
        "77",
        "Taxonomy stability check",
        "Body content",
        OffsetDateTime::now_utc() - Duration::minutes(10),
    );
    let (conn_id, link_id, service, manifest) = setup_single_item(&fx, "acme/tax", &item).await;

    let mut first_req = IntakeLinkRequest::new(&link_id, "tax-1");
    first_req.mapping_config.extra_tags = vec!["first:tag".into()];
    assert_eq!(service.intake_link(&first_req).await.unwrap().new, 1);

    let rev_before = fetch_taxonomy_revision(&fx).await;
    let second_map = LinkMappingConfig {
        extra_tags: vec!["never:created".into()],
        ..Default::default()
    };
    let prepared = prepare_for_scope(
        &fx,
        &service,
        &manifest,
        (&conn_id, &link_id, "acme/tax", "tax-2"),
        (&item, &second_map),
    )
    .await;
    let (outcome, attachments) = commit_prepared_atomic(&fx.primary, &prepared)
        .await
        .unwrap();
    assert!(matches!(outcome, IntakeOutcome::AlreadyImported { .. }));
    assert_eq!(attachments, 0);

    assert_eq!(rev_before, fetch_taxonomy_revision(&fx).await);
    assert_eq!(
        fx.count_table(
            "SELECT count(*) FROM checklist.tags WHERE project_id = 'proj-intake' AND name = 'never:created'"
        )
        .await,
        0
    );
    fx.teardown().await;
}

#[checklist_test_pg::integration_test]
async fn snapshot_schema_inline_summary_and_backing_object_rows_commit_atomically() {
    let fx = IntakeFixture::open().await;
    let item = build_commented_item();
    assert_unified_snapshot_json(&item);
    let (conn_id, link_id, service, manifest) = setup_single_item(&fx, "acme/snap", &item).await;
    let mut prepared = prepare_for_scope(
        &fx,
        &service,
        &manifest,
        (&conn_id, &link_id, "acme/snap", "snap-1"),
        (&item, &LinkMappingConfig::default()),
    )
    .await;

    let obj_id = Uuid::new_v4();
    let series_id = Uuid::new_v4();
    let key = format!("projects/proj-intake/objects/{obj_id}/external-snapshot.json");
    prepared.staged_attachments[0].object_ref = Some(StagedObjectRef {
        object_id: obj_id,
        series_id,
        bucket: "managed".into(),
        object_key: key.clone(),
    });
    let attachment_id = prepared.staged_attachments[0].attachment_id.clone();

    let (outcome, persisted) = commit_prepared_atomic(&fx.primary, &prepared)
        .await
        .unwrap();
    let IntakeOutcome::Created { task_id, .. } = outcome else {
        panic!("expected Created outcome");
    };
    assert_eq!(persisted, 1);
    assert_inline_summary_and_objects(&fx, &task_id, &attachment_id, obj_id, &key).await;
    fx.teardown().await;
}

async fn setup_single_item(
    fx: &IntakeFixture,
    scope_name: &str,
    item: &ExternalItem,
) -> (
    String,
    String,
    IntakeTestService,
    IntegrationProviderManifest,
) {
    let conn_id = fx
        .seed_connection("github", "github.com", CredentialKind::FineGrainedPat)
        .await;
    let link_id = fx
        .seed_link(
            &conn_id,
            ("github", "github.com", scope_name),
            StartMode::AllOpen,
            25,
        )
        .await;
    let manifest = fake_manifest(
        "github",
        "GitHub",
        "GitHub issues",
        "github.com",
        &["github.com"],
    );
    let record = FakeItemRecord {
        item: item.clone(),
        is_pull_request: false,
        deleted_or_transferred: false,
    };
    let source = Arc::new(FakeIssueSource::new(
        manifest.clone(),
        valid_fake_config(
            "tok-rework",
            "github.com",
            scope_name,
            vec![record],
            BTreeMap::new(),
        ),
    ));
    let cred = ResolvedCredential::new(CredentialKind::FineGrainedPat, "tok-rework", "github.com");
    let (service, _) = fx.build_service(vec![source], BTreeMap::from([(conn_id.clone(), cred)]));
    (conn_id, link_id, service, manifest)
}

async fn prepare_for_scope(
    fx: &IntakeFixture,
    service: &IntakeTestService,
    manifest: &IntegrationProviderManifest,
    target: (&str, &str, &str, &str),
    payload: (&ExternalItem, &LinkMappingConfig),
) -> PreparedIntakeItem {
    let (conn_id, link_id, scope_name, corr_id) = target;
    let (item, mapping) = payload;
    let link = fx.store.get_link(link_id).await.unwrap();
    let scope = ExternalScope {
        canonical_id: scope_name.into(),
        display_name: scope_name.into(),
        visibility: ExternalVisibility::Private,
        host: "github.com".into(),
        metadata: BTreeMap::new(),
    };
    let cred = fake_edge_credential(conn_id);
    service
        .prepare_item(
            &link,
            manifest,
            FetchLinkContext {
                provider_id: "github",
                scope: &scope,
                credential: &cred,
                correlation_id: corr_id,
                observed_at: OffsetDateTime::now_utc(),
            },
            item,
            mapping,
        )
        .await
        .unwrap()
}

async fn fetch_taxonomy_revision(fx: &IntakeFixture) -> i64 {
    sqlx::query_scalar("SELECT taxonomy_revision::bigint FROM checklist.projects WHERE id = $1")
        .bind("proj-intake")
        .fetch_one(&fx.pool)
        .await
        .unwrap()
}

fn build_commented_item() -> ExternalItem {
    let now = OffsetDateTime::now_utc();
    let mut item = make_github_item(
        "acme/snap",
        "303",
        "Snapshot schema proof",
        "Detailed issue body for inline excerpt.",
        now - Duration::minutes(20),
    );
    item.labels = vec!["bug".into(), "p1".into()];
    item.counts = Some(ExternalItemCounts {
        events: Some(4),
        users: Some(2),
        last_seen_at: Some(now),
        reactions: Some(7),
        comments: Some(1),
    });
    item.comments = vec![ExternalComment {
        external_comment_id: "c-42".into(),
        author: ExternalActor {
            handle: "alice".into(),
            display_name: Some("Alice".into()),
            is_bot: false,
        },
        body_markdown: "Confirmed on macOS".into(),
        created_at: now - Duration::minutes(5),
        updated_at: None,
        checklist_marker: None,
    }];
    item
}

fn assert_unified_snapshot_json(item: &ExternalItem) {
    let bytes = build_snapshot_json(item, &[]).unwrap();
    let doc: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(doc["schema_version"], json!(1));
    assert_eq!(doc["provider_id"], json!("github"));
    assert_eq!(doc["title"], json!("Snapshot schema proof"));
    assert_eq!(doc["state"], json!("open"));
    assert_eq!(doc["labels"], json!(["bug", "p1"]));
    assert_eq!(doc["comments"][0]["external_comment_id"], json!("c-42"));
    assert_eq!(doc["counts"]["reactions"], json!(7));
    assert_eq!(doc["external_url"], doc["url"]);
    assert!(doc["updated_at"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(doc["raw_payloads"].is_object());
    assert!(doc["skipped_attachments"].is_array());
}

async fn assert_inline_summary_and_objects(
    fx: &IntakeFixture,
    task_id: &str,
    attachment_id: &str,
    obj_id: Uuid,
    expected_key: &str,
) {
    let details: Value = sqlx::query_scalar(
        "SELECT details FROM checklist.attachments WHERE project_id = 'proj-intake' AND id = $1",
    )
    .bind(attachment_id)
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    let summary = &details["inline_snapshot_summary"];
    assert_eq!(summary["labels"], json!(["bug", "p1"]));
    assert_eq!(summary["comment_ids"], json!(["c-42"]));
    assert!(
        summary["excerpt"]
            .as_str()
            .is_some_and(|s| s.contains("inline excerpt"))
    );
    assert!(serde_json::to_vec(summary).unwrap().len() <= 8_192);

    let (state, role, key, ticket): (String, String, String, String) = sqlx::query_as(
        "SELECT state, bucket_role, object_key, ticket_id FROM checklist.objects WHERE id = $1",
    )
    .bind(obj_id)
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert_eq!((state.as_str(), role.as_str()), ("available", "managed"));
    assert_eq!((key.as_str(), ticket.as_str()), (expected_key, task_id));

    let (ref_kind, ref_id, repr, active): (String, String, String, bool) = sqlx::query_as(
        "SELECT ref_kind, ref_id, representation, active
         FROM checklist.object_references WHERE object_id = $1",
    )
    .bind(obj_id)
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert_eq!(
        (ref_kind.as_str(), ref_id.as_str(), repr.as_str(), active),
        ("attachment", attachment_id, "original", true)
    );
}

#[test]
fn manifest_only_sentry_fallback_maps_priority_title_and_starter_fields() {
    let registry = IntegrationProviderRegistryBuilder::default()
        .register_manifest(fake_manifest(
            "sentry",
            "Sentry",
            "Sentry errors",
            "sentry.io",
            &["sentry.io"],
        ))
        .unwrap()
        .build();

    let fatal = make_sentry_fallback_item("fatal", 150, 12, "TypeError", "src/app.ts");
    let mapped_fatal = map_item_for_intake(&registry, &fatal, &LinkMappingConfig::default());
    assert_eq!(mapped_fatal.kind, TicketKind::Bug);
    assert_eq!(mapped_fatal.priority, TicketPriority::Urgent);
    assert_eq!(mapped_fatal.title, "TypeError: src/app.ts");
    assert_eq!(
        mapped_fatal.starter_fields.platform.as_deref(),
        Some("javascript")
    );
    assert_eq!(
        mapped_fatal.starter_fields.build.as_deref(),
        Some("web@2.4.0")
    );
    assert_eq!(
        mapped_fatal.starter_fields.actual.as_deref(),
        Some("TypeError: undefined is not a function")
    );

    let err_high = make_sentry_fallback_item("error", 60, 4, "RangeError", "src/calc.ts");
    assert_eq!(
        map_item_for_intake(&registry, &err_high, &LinkMappingConfig::default()).priority,
        TicketPriority::High
    );

    let info_low = make_sentry_fallback_item("info", 2, 1, "Notice", "src/log.ts");
    assert_eq!(
        map_item_for_intake(&registry, &info_low, &LinkMappingConfig::default()).priority,
        TicketPriority::Low
    );

    let mut overridden = info_low;
    overridden.labels = vec!["p0".into()];
    let mut mapping = LinkMappingConfig::default();
    mapping
        .label_priority_overrides
        .insert("p0".into(), TicketPriority::Urgent);
    assert_eq!(
        map_item_for_intake(&registry, &overridden, &mapping).priority,
        TicketPriority::Urgent
    );
}

fn make_sentry_fallback_item(
    level: &str,
    events: u64,
    users: u64,
    exc_type: &str,
    culprit: &str,
) -> ExternalItem {
    let now = OffsetDateTime::now_utc();
    let mut item = make_github_item("org/web", "9991", "Fallback raw title", "", now);
    item.provider_id = "sentry".into();
    item.host = "sentry.io".into();
    item.url = "https://sentry.io/organizations/org/issues/9991/".into();
    item.counts = Some(ExternalItemCounts {
        events: Some(events),
        users: Some(users),
        last_seen_at: Some(now),
        reactions: None,
        comments: None,
    });
    item.raw_payloads.insert(
        "issue".into(),
        json!({
            "level": level,
            "culprit": culprit,
            "platform": "javascript",
            "release": { "version": "web@2.4.0" },
            "metadata": { "type": exc_type, "value": "undefined is not a function" }
        }),
    );
    item
}
