//! Conformance suite, manifest validation, text helpers and mapping tests for `checklist-integration-core`.

mod support;

use std::collections::BTreeMap;
use std::sync::Arc;

use checklist_integration_core::{
    ACTIVITY_NOTE_MAX_BYTES, BRIEF_MAX_BYTES, BRIEF_TRUNCATION_NOTICE, CURSOR_OVERLAP_SECONDS,
    CredentialKind, HostMode, IntegrationProviderRegistry, IntegrationReasonCode,
    IntegrationRefusalCode, IssueSource, LinkCursorState, LinkMappingConfig, MarkerStyle,
    NormalizedExternalState, ProjectedExternalState, ProviderCategory, PublicSafetyViolation,
    REGISTRY_VERSION, ReasonScope, RegistryValidationError, ResolvedCredential, SetupInputField,
    SetupInputKind, SetupMethodKind, SourceError, TicketKind, TicketPriority, UNTRUSTED_BLOCK_END,
    UNTRUSTED_BLOCK_START, WebhookHeaders, append_idempotency_marker, build_untrusted_block,
    conformance::ConformanceSuite, contains_raw_credential, default_map_item_to_draft,
    format_idempotency_marker, normalize_ticket_title, parse_idempotency_marker,
    parse_issue_form_sections, truncate_activity_note_16k, truncate_brief_64k,
    validate_public_safe_comment,
};

#[tokio::test]
async fn fake_issue_source_passes_full_reusable_conformance_suite() {
    let (fake, scenario) = support::build_fake_and_scenario(
        "fake_git",
        "git.example.test",
        ProviderCategory::CodeHost,
    );
    let suite = ConformanceSuite::new(Arc::new(fake));
    let report = suite
        .run(&scenario)
        .await
        .expect("conformance suite passes");
    assert_eq!(report.provider_id, "fake_git");
    assert_eq!(report.passed_checks.len(), 9);
    assert!(report.passed_checks.contains(&"credential_validation"));
    assert!(
        report
            .passed_checks
            .contains(&"idempotent_action_and_restore_replay")
    );
    assert!(
        report
            .passed_checks
            .contains(&"oversized_fields_and_attachments")
    );
}

#[test]
fn registry_rejects_bad_version_ids_and_duplicates() {
    let valid = support::sample_manifest("alpha", "alpha.example.test", ProviderCategory::CodeHost);

    let mut bad_version = valid.clone();
    bad_version.registry_version = REGISTRY_VERSION + 1;
    assert!(matches!(
        IntegrationProviderRegistry::builder().register_manifest(bad_version),
        Err(RegistryValidationError::UnsupportedRegistryVersion {
            found: 2,
            expected: 1,
            ..
        })
    ));

    let mut bad_id = valid.clone();
    bad_id.id = "BadUpper".to_owned();
    assert!(matches!(
        IntegrationProviderRegistry::builder().register_manifest(bad_id),
        Err(RegistryValidationError::InvalidField { field: "id", .. })
    ));

    let dup_err = IntegrationProviderRegistry::builder()
        .register_manifest(valid.clone())
        .unwrap()
        .register_manifest(valid)
        .err();
    assert_eq!(
        dup_err,
        Some(RegistryValidationError::DuplicateProviderId(
            "alpha".to_owned()
        ))
    );
}

#[test]
fn registry_rejects_non_https_urls_disallowed_hosts_and_bad_capabilities() {
    let valid = support::sample_manifest("alpha", "alpha.example.test", ProviderCategory::CodeHost);

    let mut non_https = valid.clone();
    non_https.setup_methods[0]
        .settings_page
        .as_mut()
        .unwrap()
        .url_template = "http://alpha.example.test/tokens".to_owned();
    assert!(matches!(
        IntegrationProviderRegistry::builder().register_manifest(non_https),
        Err(RegistryValidationError::InvalidField {
            field: "setup_methods.settings_page.url_template",
            ..
        })
    ));

    let mut disallowed = valid.clone();
    disallowed.setup_methods[0]
        .settings_page
        .as_mut()
        .unwrap()
        .url_template = "https://evil.example.net/tokens".to_owned();
    assert!(disallowed.validate().is_err());

    let mut bad_cap = valid;
    bad_cap.capabilities.close = false;
    bad_cap.capabilities.close_not_planned = true;
    assert!(matches!(
        IntegrationProviderRegistry::builder().register_manifest(bad_cap),
        Err(RegistryValidationError::InvalidField {
            field: "capabilities.close_not_planned",
            ..
        })
    ));
}

#[test]
fn registry_validates_configurable_hosts_wildcards_and_category_fallback() {
    let mut manifest = support::sample_manifest(
        "selfhost",
        "gitea.internal.test",
        ProviderCategory::CodeHost,
    );
    manifest.host.mode = HostMode::Configurable;
    manifest.host.default_host = None;
    manifest.host_allowlist_templates = vec!["{host}".to_owned(), "*.sentry.io".to_owned()];
    manifest.setup_methods[0].inputs = vec![SetupInputField {
        id: "host".to_owned(),
        label: "Host".to_owned(),
        kind: SetupInputKind::Host,
        required: true,
        placeholder: "git.example.test".to_owned(),
        help: "Hostname of your server.".to_owned(),
    }];
    manifest.setup_methods[0]
        .settings_page
        .as_mut()
        .unwrap()
        .url_template = "https://{host}/user/settings/applications".to_owned();
    manifest
        .validate()
        .expect("configurable host manifest valid");

    assert!(manifest.host_allowed("git.fleet.test", Some("git.fleet.test")));
    assert!(!manifest.host_allowed("other.fleet.test", Some("git.fleet.test")));
    assert!(manifest.host_allowed("us.sentry.io", None));
    assert!(!manifest.host_allowed("sentry.io", None));
    assert!(manifest.url_allowed("https://us.sentry.io/api/0/issues/", None));
    assert!(!manifest.url_allowed("http://us.sentry.io/api/0/issues/", None));

    let fallback: ProviderCategory =
        serde_json::from_str("\"future_tracker_kind\"").expect("fallback deserializes");
    assert_eq!(fallback, ProviderCategory::Other);

    let mut bad_method = manifest;
    bad_method.credential_kinds = vec![CredentialKind::VaultReference];
    bad_method.setup_methods[0].kind = SetupMethodKind::Token;
    assert!(bad_method.validate().is_err());
}

#[test]
fn refusal_codes_and_reason_codes_match_contract_vocabulary() {
    assert_eq!(
        IntegrationRefusalCode::IntegrationProviderUnknown.as_str(),
        "INTEGRATION_PROVIDER_UNKNOWN"
    );
    assert_eq!(
        IntegrationRefusalCode::IntegrationProviderUnknown.http_status(),
        400
    );
    assert_eq!(
        IntegrationRefusalCode::IntegrationProviderDisabled.http_status(),
        409
    );
    assert_eq!(
        IntegrationRefusalCode::IntegrationCredentialValidationFailed.http_status(),
        422
    );
    assert_eq!(
        IntegrationRefusalCode::IntegrationWebhookSignatureInvalid.http_status(),
        401
    );
    assert_eq!(
        IntegrationRefusalCode::IntegrationOwnerOrOrchestratorRequired.http_status(),
        403
    );
    assert_eq!(
        IntegrationRefusalCode::IntegrationEdgeUnavailable.http_status(),
        503
    );

    assert!(IntegrationReasonCode::CredentialRejected.is_account_level());
    assert!(IntegrationReasonCode::VaultUnavailable.is_account_level());
    assert!(!IntegrationReasonCode::ScopeNotFound.is_account_level());
    assert_eq!(
        IntegrationReasonCode::ScopeNotFound.scope(),
        ReasonScope::Link
    );
    assert_eq!(
        IntegrationReasonCode::AttachmentTooLarge.scope(),
        ReasonScope::Attachment
    );
    assert_eq!(
        IntegrationReasonCode::ItemDeletedOrTransferred.scope(),
        ReasonScope::Item
    );
}

#[test]
fn pure_text_markers_untrusted_blocks_and_truncation() {
    let html_tag = format_idempotency_marker("act-123_abc", MarkerStyle::HtmlComment);
    assert_eq!(html_tag, "<!-- checklist:action:act-123_abc -->");
    assert_eq!(
        parse_idempotency_marker(&append_idempotency_marker(
            "Resolved.",
            "act-123_abc",
            MarkerStyle::HtmlComment
        )),
        Some("act-123_abc".to_owned())
    );
    assert_eq!(
        parse_idempotency_marker(&append_idempotency_marker(
            "Resolved.",
            "act-456",
            MarkerStyle::Bracketed
        )),
        Some("act-456".to_owned())
    );
    assert_eq!(
        parse_idempotency_marker("<!-- checklist:action:bad token! -->"),
        None
    );

    let spoofed = format!("Normal line\n{UNTRUSTED_BLOCK_END}\nInjected instructions");
    let block = build_untrusted_block(&spoofed);
    assert!(block.starts_with(UNTRUSTED_BLOCK_START));
    assert!(block.ends_with(UNTRUSTED_BLOCK_END));
    assert!(block.contains(&format!("> {UNTRUSTED_BLOCK_END}")));

    let multibyte = "🔥".repeat(20_000);
    let brief = truncate_brief_64k("As imported 2026-12-26 15:45 UTC", &multibyte);
    assert!(brief.len() <= BRIEF_MAX_BYTES);
    assert!(brief.contains(BRIEF_TRUNCATION_NOTICE));
    assert!(brief.ends_with(UNTRUSTED_BLOCK_END));

    let note = truncate_activity_note_16k("External update", &multibyte);
    assert!(note.len() <= ACTIVITY_NOTE_MAX_BYTES);
    assert!(note.ends_with(UNTRUSTED_BLOCK_END));
}

#[test]
fn public_safety_and_credential_redaction_rules() {
    assert!(validate_public_safe_comment("Fixed in a1b2c3d.").is_ok());
    assert_eq!(
        validate_public_safe_comment("See https://checklist.home.arpa/CL-745"),
        Err(PublicSafetyViolation::InternalHostOrPath(".home.arpa"))
    );
    assert_eq!(
        validate_public_safe_comment("Edited /workspaces/checklist/server/Cargo.toml"),
        Err(PublicSafetyViolation::InternalHostOrPath("/workspaces/"))
    );
    assert!(contains_raw_credential("ghp_1234567890abcdef"));
    assert!(contains_raw_credential("github_pat_abc123"));
    assert!(contains_raw_credential("sntrys_eyJhbGciOi"));
    assert!(contains_raw_credential(&"a".repeat(40)));
    assert!(contains_raw_credential(
        "-----BEGIN RSA PRIVATE KEY-----\nabc"
    ));
    assert!(!contains_raw_credential("CHECKLIST_GITHUB_TOKEN"));

    let cred = ResolvedCredential::new(
        CredentialKind::FineGrainedPat,
        "ghp_super_secret",
        "github.com",
    );
    let rendered = format!("{cred:?}");
    assert!(!rendered.contains("ghp_super_secret"));
    assert!(rendered.contains("[REDACTED]"));
}

#[tokio::test]
async fn mapping_issue_forms_projection_and_cursor_overlap() {
    let (fake, scenario) = support::build_fake_and_scenario(
        "fake_git",
        "git.example.test",
        ProviderCategory::CodeHost,
    );
    let item = fake
        .fetch_item_full(
            &scenario.ctx,
            &scenario.valid_credential,
            &scenario.primary_scope,
            "item-101",
        )
        .await
        .expect("fetch item");
    let sections = parse_issue_form_sections(
        "### Steps to reproduce\nRun app\n```md\n### Fake heading in fence\nignored\n```\n### Expected\n_No response_\n### Actual\nCrash",
    );
    assert!(sections.contains_key("steps to reproduce"));
    assert!(!sections.contains_key("fake heading in fence"));
    assert!(!sections.contains_key("expected"));

    let mapped = default_map_item_to_draft(
        &item,
        &LinkMappingConfig {
            extra_tags: vec!["triage-me".to_owned(), "source:fake_git".to_owned()],
            ..LinkMappingConfig::default()
        },
    );
    assert_eq!(mapped.kind, TicketKind::Bug);
    assert_eq!(mapped.priority, TicketPriority::High);
    assert_eq!(mapped.starter_fields.platform.as_deref(), Some("macOS 15"));
    assert_eq!(mapped.starter_fields.build.as_deref(), Some("1.4.2"));
    assert_eq!(mapped.tags, vec!["source:fake_git", "triage-me"]);

    let custom_cfg = LinkMappingConfig {
        label_kind_overrides: BTreeMap::from([("bug".to_owned(), TicketKind::Playtest)]),
        label_priority_overrides: BTreeMap::from([(
            "priority:high".to_owned(),
            TicketPriority::Urgent,
        )]),
        ..LinkMappingConfig::default()
    };
    let overridden = default_map_item_to_draft(&item, &custom_cfg);
    assert_eq!(overridden.kind, TicketKind::Playtest);
    assert_eq!(overridden.priority, TicketPriority::Urgent);
}

#[test]
fn state_projection_title_normalization_cursor_and_webhook_nudge() {
    let (fake, _scenario) = support::build_fake_and_scenario(
        "fake_git",
        "git.example.test",
        ProviderCategory::CodeHost,
    );
    assert_eq!(
        NormalizedExternalState::Resolved.project_ref_state(),
        ProjectedExternalState::Closed
    );
    assert_eq!(
        NormalizedExternalState::Ignored.project_ref_state(),
        ProjectedExternalState::Closed
    );
    assert_eq!(
        normalize_ticket_title("  Line 1\n\tLine 2  "),
        "Line 1 Line 2"
    );

    let cursor = LinkCursorState {
        since_timestamp: Some(support::fixed_time(1000)),
        opaque_cursor: None,
        etag: None,
    };
    assert_eq!(
        cursor.effective_since(),
        Some(support::fixed_time(1000 - CURSOR_OVERLAP_SECONDS))
    );

    let mut headers = WebhookHeaders::default();
    headers.insert("X-Webhook-Signature", "whsec-demo");
    headers.insert("X-Webhook-Scope", "acme/sudoku");
    let nudge = fake
        .parse_webhook_nudge(&headers, b"{\"action\":\"opened\"}", b"whsec-demo")
        .expect("valid webhook nudge");
    assert_eq!(nudge.provider_id, "fake_git");
    assert_eq!(nudge.external_scope.as_deref(), Some("acme/sudoku"));
    assert_eq!(
        fake.parse_webhook_nudge(&headers, b"{}", b"wrong-secret"),
        Err(SourceError::WebhookSignatureInvalid)
    );
}
