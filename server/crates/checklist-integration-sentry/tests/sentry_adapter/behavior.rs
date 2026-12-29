//! Dedicated Sentry behavior tests: manifest, regional discovery, intake filtering,
//! full event fetch, 403 attachment skip, and starter-field/priority mapping.

use std::sync::{Arc, Mutex};

use serde_json::json;

use checklist_integration_core::{
    AttachmentDownloadRequest, BoundedMemorySink, ChangedItemsPage, ChangedItemsRequest,
    IntegrationProviderRegistry, IntegrationReasonCode, IssueSource, LinkCursorState,
    LinkFilterConfig, LinkMappingConfig, ProviderCategory, SetupMethodKind, SourceError,
    TicketKind, TicketPriority,
};
use checklist_integration_sentry::{SentryConfig, SentryIssueSource, sentry_manifest};

use crate::fixtures::{base_ctx, primary_scope, valid_cred};
use crate::server::{FakeSentryState, SharedState, spawn_fake_sentry};

#[tokio::test]
async fn nullable_event_data_and_numeric_attachment_ids_preserve_the_snapshot() {
    let (source, _, region) = spawn_split_region_adapter("us.sentry.io").await;
    {
        let mut state = region.lock().unwrap();
        let event = state
            .events
            .get_mut(&("1001".into(), "latest".into()))
            .unwrap();
        event["tags"] = json!([{"key":"optional","value":null},{"key":"attempt","value":2}]);
        event["contexts"] = json!(null);
        event["entries"] = json!(null);
        state.attachments_list.get_mut("evt-rec-1001").unwrap()[0]["id"] = json!(123);
    }
    let item = source
        .fetch_item_full(
            &base_ctx("us.sentry.io"),
            &valid_cred(),
            &primary_scope("us.sentry.io"),
            "1001",
        )
        .await
        .unwrap();
    let raw = &item.raw_payloads["latest_event"];
    assert!(raw["contexts"].is_null());
    assert_eq!(raw["tags"][1]["value"], 2);
    assert_eq!(
        item.raw_payloads["attachments"][0]["attachments"][0]["id"],
        123
    );
    assert!(
        item.attachments
            .iter()
            .any(|a| a.download_url.contains("/123/"))
    );
}

pub(crate) async fn spawn_split_region_adapter(
    region_host: &str,
) -> (SentryIssueSource, SharedState, SharedState) {
    let region_url = format!("https://{region_host}");
    let control_state = Arc::new(Mutex::new(FakeSentryState::new(&region_url)));
    let regional_state = Arc::new(Mutex::new(FakeSentryState::new(&region_url)));
    let control_url = spawn_fake_sentry(Arc::clone(&control_state)).await;
    let regional_url = spawn_fake_sentry(Arc::clone(&regional_state)).await;
    let mut config = SentryConfig {
        api_base_url: Some(control_url),
        ..SentryConfig::default()
    };
    config
        .regional_base_urls
        .insert(region_host.to_owned(), regional_url);
    (
        SentryIssueSource::with_config(config).expect("sentry source"),
        control_state,
        regional_state,
    )
}

async fn list_primary_issues(
    source: &SentryIssueSource,
    filters: &LinkFilterConfig,
) -> ChangedItemsPage {
    source
        .list_changed_items(
            &base_ctx("us.sentry.io"),
            &valid_cred(),
            ChangedItemsRequest {
                scope: &primary_scope("us.sentry.io"),
                cursor: &LinkCursorState::default(),
                filters,
                limit: 10,
            },
        )
        .await
        .expect("list_changed_items")
}

#[test]
fn manifest_matches_specification() {
    let manifest = sentry_manifest();
    assert_eq!(manifest.id, "sentry");
    assert_eq!(manifest.category, ProviderCategory::ErrorMonitor);
    assert_eq!(manifest.default_triage_name, "Sentry errors");
    assert!(manifest.host_allowed("sentry.io", None));
    assert!(manifest.host_allowed("us.sentry.io", None));
    assert!(manifest.host_allowed("de.sentry.io", None));
    assert!(!manifest.host_allowed("evil.example.com", None));
    assert!(manifest.capabilities.resolve_in_commit);
    assert!(manifest.capabilities.resolve_in_next_release);
    assert!(manifest.capabilities.unresolve);
    assert!(!manifest.capabilities.close);
}

#[test]
fn manifest_setup_methods_and_registry_registration() {
    let manifest = sentry_manifest();
    assert_eq!(manifest.setup_methods[0].kind, SetupMethodKind::Token);
    assert_eq!(
        manifest.setup_methods[1].kind,
        SetupMethodKind::VaultReference
    );
    let page = manifest.setup_methods[0]
        .settings_page
        .as_ref()
        .expect("settings page");
    assert!(manifest.setup_methods[0].inputs.is_empty());
    assert_eq!(page.url_template, "https://sentry.io/settings/");
    let source = Arc::new(SentryIssueSource::new().expect("sentry source"));
    let registry = IntegrationProviderRegistry::builder()
        .register_source(source)
        .expect("register sentry")
        .build();
    assert!(registry.operational_source("sentry").is_ok());
}

#[tokio::test]
async fn discovers_regional_host_and_routes_all_subsequent_calls_there() {
    let (source, control_state, regional_state) = spawn_split_region_adapter("de.sentry.io").await;
    let ctx = base_ctx("sentry.io");
    let cred = valid_cred();
    let account = source
        .validate_credential(&ctx, &cred)
        .await
        .expect("validate_credential");
    assert!(account.resolved_api_host.is_none());
    assert_eq!(account.account_display, "Sentry account");
    let scopes = source
        .list_scopes(&ctx, &cred, None, None, 10)
        .await
        .expect("list_scopes");
    assert_eq!(scopes.scopes.len(), 2);
    assert_eq!(scopes.scopes[0].host, "de.sentry.io");
    let control_hits = control_state.lock().expect("lock").hit_paths.clone();
    let regional_hits = regional_state.lock().expect("lock").hit_paths.clone();
    assert!(control_hits.iter().all(|p| !p.contains("/projects/")));
    assert!(regional_hits.iter().any(|p| p.contains("/projects/")));
}

#[tokio::test]
async fn rejects_unallowlisted_regional_api_url() {
    let state = Arc::new(Mutex::new(FakeSentryState::new("https://evil.example.com")));
    let base_url = spawn_fake_sentry(state).await;
    let source = SentryIssueSource::with_config(SentryConfig {
        api_base_url: Some(base_url),
        ..SentryConfig::default()
    })
    .expect("sentry source");
    let err = source
        .validate_credential(&base_ctx("sentry.io"), &valid_cred())
        .await
        .expect_err("must reject unallowlisted regionUrl");
    assert!(matches!(
        err,
        SourceError::InvalidInput {
            field: "region_url",
            ..
        }
    ));
}

#[tokio::test]
async fn intake_applies_environment_and_level_filters() {
    let (source, _, regional_state) = spawn_split_region_adapter("us.sentry.io").await;
    let filters = LinkFilterConfig {
        environments: vec!["production".to_owned()],
        levels: vec!["fatal".to_owned()],
        ..LinkFilterConfig::default()
    };
    let page = list_primary_issues(&source, &filters).await;
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].external_id, "1001");
    let queries = regional_state
        .lock()
        .expect("lock")
        .recorded_queries
        .clone();
    assert!(queries[0].contains("is:unresolved"));
    assert!(queries[0].contains("level:fatal"));
    assert!(queries[0].contains("environment=production"));
}

#[tokio::test]
async fn intake_include_closed_omits_unresolved_and_returns_resolved_issues() {
    let (source, _, regional_state) = spawn_split_region_adapter("us.sentry.io").await;
    {
        let mut guard = regional_state.lock().expect("lock");
        let mut resolved = guard.issues[1].clone();
        resolved["id"] = json!("4001");
        resolved["shortId"] = json!("SUDOKU-4001");
        resolved["status"] = json!("resolved");
        guard.issues.push(resolved);
    }
    let filters = LinkFilterConfig {
        include_closed: true,
        ..LinkFilterConfig::default()
    };
    let page = list_primary_issues(&source, &filters).await;
    let resolved = page
        .items
        .iter()
        .find(|i| i.external_id == "4001")
        .expect("resolved issue returned when include_closed=true");
    assert_eq!(
        resolved.normalized_state,
        checklist_integration_core::NormalizedExternalState::Resolved
    );
    let queries = regional_state
        .lock()
        .expect("lock")
        .recorded_queries
        .clone();
    assert!(
        !queries[0].contains("is:unresolved"),
        "include_closed must drop is:unresolved: {}",
        queries[0]
    );
    assert!(
        queries[0].contains("query="),
        "include_closed must send explicit query= to override Sentry default: {}",
        queries[0]
    );
}

#[tokio::test]
async fn intake_skips_retrieved_items_without_dropping_subsequent_issues_and_flags_regressions() {
    let (source, _, _) = spawn_split_region_adapter("us.sentry.io").await;
    let mut filters = LinkFilterConfig::default();
    filters
        .extra
        .insert("retrieved_ids".to_owned(), json!(["2001"]));
    filters
        .extra
        .insert("checklist_resolved_ids".to_owned(), json!(["3001"]));
    let page = list_primary_issues(&source, &filters).await;
    let ids: Vec<&str> = page.items.iter().map(|i| i.external_id.as_str()).collect();
    assert_eq!(ids, vec!["3001", "1001", "1002"]);
    assert!(page.items[0].regression_of_resolved);
    assert!(!page.items[1].regression_of_resolved);
    assert!(!page.has_more);
}

#[tokio::test]
async fn fetch_item_full_captures_events_and_maps_starter_fields() {
    let (source, _, _) = spawn_split_region_adapter("us.sentry.io").await;
    let item = source
        .fetch_item_full(
            &base_ctx("us.sentry.io"),
            &valid_cred(),
            &primary_scope("us.sentry.io"),
            "1001",
        )
        .await
        .expect("fetch 1001");
    assert!(item.raw_payloads.contains_key("issue"));
    assert!(item.raw_payloads.contains_key("latest_event"));
    assert!(item.raw_payloads.contains_key("recommended_event"));
    assert!(item.body_markdown.contains("PuzzleLoader.loadDaily"));
    assert!(item.body_markdown.contains("Opened Daily Challenge screen"));
    assert!(item.body_markdown.contains("iPhone 16 Pro"));
    assert!(item.body_markdown.contains("WebKit"));
    let mapped = source.map_item_to_draft(&item, &LinkMappingConfig::default());
    assert_eq!(mapped.kind, TicketKind::Bug);
    assert_eq!(mapped.priority, TicketPriority::Urgent);
    assert_eq!(
        mapped.title,
        "NullPointerException: com.acme.sudoku.PuzzleLoader.loadDaily"
    );
    assert!(
        mapped
            .starter_fields
            .actual
            .as_deref()
            .is_some_and(|s| s.contains("Attempt to unwrap nil daily board payload"))
    );
    assert!(
        mapped
            .starter_fields
            .reproduction
            .as_deref()
            .is_some_and(|s| s.contains("Opened Daily Challenge screen") && s.contains("[in-app]"))
    );
    assert!(
        mapped
            .starter_fields
            .platform
            .as_deref()
            .is_some_and(|s| s.contains("iOS 18.2") && s.contains("Swift 6.0"))
    );
    assert_eq!(
        mapped.starter_fields.build.as_deref(),
        Some("com.acme.sudoku@2.4.0+112 (production)")
    );
}

#[tokio::test]
async fn attachment_listing_403_records_skip_reason_without_failing_intake() {
    let (source, _, regional_state) = spawn_split_region_adapter("us.sentry.io").await;
    regional_state
        .lock()
        .expect("lock")
        .attachment_list_forbidden = true;
    let ctx = base_ctx("us.sentry.io");
    let cred = valid_cred();
    let scope = primary_scope("us.sentry.io");
    let denied_item = source
        .fetch_item_full(&ctx, &cred, &scope, "1001")
        .await
        .expect("403 attachments listing stays non-fatal");
    assert!(denied_item.raw_payloads.contains_key("attachments_skipped"));
    assert_eq!(
        denied_item.attachments[0].skip_reason,
        Some(IntegrationReasonCode::AttachmentAccessDenied)
    );
    let mut sink = BoundedMemorySink::new(&denied_item.attachments[0].filename, 4096);
    let dl_err = source
        .download_attachment(
            &ctx,
            &cred,
            AttachmentDownloadRequest {
                scope: &scope,
                attachment: &denied_item.attachments[0],
                max_bytes: 4096,
            },
            &mut sink,
        )
        .await
        .expect_err("skipped attachment returns access denied");
    assert_eq!(
        dl_err.reason_code(),
        Some(IntegrationReasonCode::AttachmentAccessDenied)
    );
}

#[tokio::test]
async fn priority_mapping_scales_with_level_and_frequency() {
    let (source, _, _) = spawn_split_region_adapter("us.sentry.io").await;
    let ctx = base_ctx("us.sentry.io");
    let cred = valid_cred();
    let scope = primary_scope("us.sentry.io");
    let cfg = LinkMappingConfig::default();
    let high_error = source
        .fetch_item_full(&ctx, &cred, &scope, "2001")
        .await
        .expect("fetch error issue");
    assert_eq!(
        source.map_item_to_draft(&high_error, &cfg).priority,
        TicketPriority::High
    );
    let warning = source
        .fetch_item_full(&ctx, &cred, &scope, "1002")
        .await
        .expect("fetch warning issue");
    assert_eq!(
        source.map_item_to_draft(&warning, &cfg).priority,
        TicketPriority::Normal
    );
}
