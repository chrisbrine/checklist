//! Pure unit tests for public-safe `external_note` validation, comment building,
//! idempotency markers and `WriteBackConfig` parsing (`CL-749`, §6.1–§6.2).

use checklist_integration_core::{
    ExternalActionKind, ExternalItemRelation, ExternalVisibility, IntegrationProviderRegistry,
    NormalizedExternalState, ProviderCategory, ResolvePreference,
};
use checklist_integration_writeback::{
    CommentStyle, ExternalNoteError, WriteBackConfig, build_outbound_comment,
    derive_idempotency_marker, extract_commit_sha, fixed_fallback_comment, parse_external_note_arg,
    project_external_item_cards, validate_external_note, validate_optional_external_note,
};
use checklist_store_integrations::{
    ActionTriggerEvent, ExternalItemDisposition, ExternalItemIdentity, ExternalItemRecord,
};
use serde_json::json;
use std::collections::BTreeMap;
use time::OffsetDateTime;
use uuid::Uuid;

#[test]
fn external_note_accepts_clean_public_text() {
    let clean = "Fixed crash when parsing empty puzzle rows on startup.";
    assert_eq!(validate_external_note(clean).unwrap(), clean);
    assert_eq!(
        validate_optional_external_note(Some("  Fixed in release 1.4.  ")).unwrap(),
        Some("Fixed in release 1.4.".to_owned())
    );
    assert_eq!(validate_optional_external_note(None).unwrap(), None);
}

#[test]
fn external_note_rejects_empty_oversized_and_nul() {
    assert_eq!(
        validate_external_note("   \n\t "),
        Err(ExternalNoteError::Empty)
    );
    let oversized = "a".repeat(4_001);
    assert!(matches!(
        validate_external_note(&oversized),
        Err(ExternalNoteError::TooLong {
            bytes: 4_001,
            max_bytes: 4_000
        })
    ));
    assert_eq!(
        validate_external_note("Fixed\0here"),
        Err(ExternalNoteError::ContainsNulByte)
    );
}

#[test]
fn external_note_rejects_internal_ticket_epic_and_triage_keys() {
    for sample in [
        "Fixed in CL-749 after review.",
        "See SH-198 for details.",
        "Tracked under PROJ-42.",
        "Part of CL-E14 rollout.",
        "Queued via CL-T167.",
    ] {
        assert!(
            matches!(
                validate_external_note(sample),
                Err(ExternalNoteError::InternalTicketKey(_))
            ),
            "expected ticket key rejection for: {sample}"
        );
    }
}

#[test]
fn external_note_rejects_internal_urls_hosts_paths_and_credentials() {
    let internal_cases = [
        "See https://checklist.nalgrove.home.arpa/tickets/1",
        "Tested on http://localhost:8080/health",
        "Check localhost for details",
        "Reachable at 127.0.0.1:9000",
        "Reachable at https://box.tail123.ts.net/api",
        "Edited /workspaces/checklist/server/src/lib.rs",
        "Saved to /Users/chris/Desktop/log.txt",
        "Model at /srv/ai/weights.bin",
        "Config in /home/agent/.config/app",
        "Opened file:///tmp/debug.json",
    ];
    for sample in internal_cases {
        assert!(
            matches!(
                validate_external_note(sample),
                Err(ExternalNoteError::InternalHostOrPath(_))
            ),
            "expected internal host/path rejection for: {sample}"
        );
    }

    let secret_cases = [
        "Token ghp_1234567890abcdefghijklmnopqrstuvwxyz",
        "Token github_pat_11ABCDEF0123456789_secret",
        "Token sntrys_eyJpYXQiOjE3MDAwMDAwMDB9",
        "Authorization: Bearer super-secret-value",
        "Gitea token 0123456789abcdef0123456789abcdef01234567",
        "Key -----BEGIN RSA PRIVATE KEY-----\nabc\n-----END RSA PRIVATE KEY-----",
    ];
    for sample in secret_cases {
        assert_eq!(
            validate_external_note(sample),
            Err(ExternalNoteError::RawCredentialDetected),
            "expected raw credential rejection for: {sample}"
        );
    }
}

#[test]
fn comment_builder_honors_comment_style() {
    let agent_cfg = WriteBackConfig::default();
    let mut fixed_cfg = WriteBackConfig::default();
    fixed_cfg.comment_style = CommentStyle::FixedOnly;

    let custom = build_outbound_comment(
        &agent_cfg,
        ActionTriggerEvent::Done,
        ExternalActionKind::CloseCompleted,
        Some("Fixed null-pointer panic when opening an empty file."),
        Some("abcdef1234567890"),
    )
    .unwrap();
    assert_eq!(
        custom,
        "Fixed null-pointer panic when opening an empty file."
    );

    let fallback_sha = build_outbound_comment(
        &agent_cfg,
        ActionTriggerEvent::Done,
        ExternalActionKind::CloseCompleted,
        None,
        Some("ABCDEF1234567890"),
    )
    .unwrap();
    assert_eq!(fallback_sha, "Fixed in abcdef1.");

    let fixed_ignores_note = build_outbound_comment(
        &fixed_cfg,
        ActionTriggerEvent::Done,
        ExternalActionKind::Resolve,
        Some("Custom note should be ignored in fixed_only mode."),
        None,
    )
    .unwrap();
    assert_eq!(fixed_ignores_note, "Resolved.");
}

#[test]
fn fixed_fallbacks_leak_zero_internal_data() {
    let cases = [
        (
            ActionTriggerEvent::Done,
            ExternalActionKind::CloseCompleted,
            "Closed.",
        ),
        (
            ActionTriggerEvent::Done,
            ExternalActionKind::Resolve,
            "Resolved.",
        ),
        (
            ActionTriggerEvent::Cancel,
            ExternalActionKind::CloseNotPlanned,
            "Closed.",
        ),
        (
            ActionTriggerEvent::Cancel,
            ExternalActionKind::Comment,
            "Canceled.",
        ),
        (
            ActionTriggerEvent::Reopen,
            ExternalActionKind::Reopen,
            "Reopened.",
        ),
    ];
    for (trigger, kind, expected) in cases {
        let text = fixed_fallback_comment(trigger, kind, None);
        assert_eq!(text, expected);
        assert!(validate_external_note(&text).is_ok());
        assert!(!text.contains("CL-"));
        assert!(!text.contains("home.arpa"));
        assert!(!text.contains("/workspaces/"));
    }
}

#[test]
fn write_back_config_parses_github_and_sentry_aliases() {
    let sentry = WriteBackConfig::from_link_value(&json!({
        "resolve_on_done": false,
        "comment_on_cancel": true,
        "unresolve_on_reopen": false,
        "comment_style": "fixed_only",
        "resolve_preference": "in_commit"
    }));
    assert!(!sentry.close_on_done);
    assert!(sentry.comment_on_cancel);
    assert!(!sentry.allows_reopen());
    assert_eq!(sentry.comment_style, CommentStyle::FixedOnly);
    assert_eq!(sentry.resolve_preference, Some(ResolvePreference::InCommit));

    let github = WriteBackConfig::from_link_value(&json!({
        "close_on_done": true,
        "close_on_cancel": true
    }));
    assert!(github.close_on_done);
    assert!(github.close_on_cancel);
    assert!(github.allows_reopen());
}

#[test]
fn idempotency_marker_is_deterministic_opaque_and_scoped() {
    let inc_a = Uuid::new_v4();
    let inc_b = Uuid::new_v4();
    let m1 = derive_idempotency_marker(inc_a, "task-1", "item-1", ActionTriggerEvent::Done, 7);
    let m2 = derive_idempotency_marker(inc_a, "task-1", "item-1", ActionTriggerEvent::Done, 7);
    let m3 = derive_idempotency_marker(inc_a, "task-1", "item-1", ActionTriggerEvent::Done, 8);
    let m4 = derive_idempotency_marker(inc_b, "task-1", "item-1", ActionTriggerEvent::Done, 7);
    assert_eq!(m1, m2);
    assert_eq!(m1.len(), 48);
    assert!(m1.bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(!m1.contains("task-1"));
    assert_ne!(m1, m3);
    assert_ne!(m1, m4);
}

#[test]
fn parse_external_note_arg_and_commit_sha_extraction() {
    assert_eq!(parse_external_note_arg(&json!({})).unwrap(), None);
    assert_eq!(
        parse_external_note_arg(&json!({"external_note": null})).unwrap(),
        None
    );
    assert_eq!(
        parse_external_note_arg(&json!({"external_note": "Fixed startup race."})).unwrap(),
        Some("Fixed startup race.".to_owned())
    );
    assert!(parse_external_note_arg(&json!({"external_note": "See CL-749"})).is_err());
    assert!(parse_external_note_arg(&json!({"external_note": 42})).is_err());

    let manifest = json!({"evidence": {"source_capture": {"head_sha": "ABCDEF123456"}}});
    assert_eq!(
        extract_commit_sha(&manifest).as_deref(),
        Some("abcdef123456")
    );
    let native_manifest = json!({
        "evidence": {
            "source_capture": {
                "base_revision": "0123456789ABCDEF0123456789abcdef01234567",
                "head_sha": "fedcba9876543210fedcba9876543210fedcba98"
            }
        }
    });
    assert_eq!(
        extract_commit_sha(&native_manifest).as_deref(),
        Some("0123456789abcdef0123456789abcdef01234567")
    );
    assert_eq!(
        extract_commit_sha(&json!({"evidence": {"source_capture": {"base_revision": null}}})),
        None
    );
    assert_eq!(
        extract_commit_sha(&json!({"evidence": {"source_capture": {"head_sha": "not-a-sha"}}})),
        None
    );
}

#[test]
fn external_note_allows_standard_technical_acronyms_and_still_rejects_keys() {
    for sample in [
        "Fixed UTF-8 decoding panic on malformed byte sequences.",
        "Switched digest verification from SHA-1 to SHA-256 and SHA-512.",
        "Handled HTTP-2 and HTTP-3 stream resets over TLS-1.3.",
        "Formatted timestamps per ISO-8601 and RFC-9110.",
        "Patched CVE-2026-1234 affecting AES-256 and ED-25519 key parsing.",
        "Updated HTML-5, CSS-3, SQL-92, and BCP-47 locale validation.",
        "Aligned X-509, PKCS-12, POSIX-2008, and IEEE-754 edge cases.",
    ] {
        assert_eq!(
            validate_external_note(sample).unwrap(),
            sample,
            "expected technical acronym note to pass: {sample}"
        );
    }

    for sample in [
        "Fixed UTF-8 parsing in CL-749.",
        "Mitigated CVE-2026-1234 under PROJ-42.",
        "Tracked in CL-E14 and CL-T167.",
        "Internal RFC-E1 epic key must still be blocked.",
    ] {
        assert!(
            matches!(
                validate_external_note(sample),
                Err(ExternalNoteError::InternalTicketKey(_))
            ),
            "expected internal key rejection for: {sample}"
        );
    }
}

fn acme_error_monitor_manifest() -> checklist_integration_core::IntegrationProviderManifest {
    use checklist_integration_core::{
        ApiVersionPin, CredentialKind, DisplayNoun, HostMode, IntegrationProviderManifest,
        ProviderActionDescriptor, ProviderCapabilities, ProviderHostConfig, ProviderPermission,
        REGISTRY_VERSION, RateLimitHints, SetupMethodDescriptor, SetupMethodKind,
    };
    IntegrationProviderManifest {
        id: "acme_errors".into(), registry_version: REGISTRY_VERSION, adapter_version: "1.0.0".into(),
        enabled: true, display_name: "Acme Errors".into(), summary: "Acme error monitoring".into(),
        category: ProviderCategory::ErrorMonitor,
        item_noun: DisplayNoun { singular: "crash".into(), plural: "crashes".into() },
        scope_noun: DisplayNoun { singular: "service".into(), plural: "services".into() },
        scope_placeholder: "org/service".into(), default_triage_name: "Acme crashes".into(),
        host: ProviderHostConfig { mode: HostMode::Fixed, default_host: Some("errors.acme.test".into()) },
        host_allowlist_templates: vec!["errors.acme.test".into()],
        api_version_pin: ApiVersionPin { header_name: None, version_value: "v1".into() },
        credential_kinds: vec![CredentialKind::FineGrainedPat],
        capabilities: ProviderCapabilities {
            intake: true, full_fetch: true, attachments: false, comment: true, close: false,
            close_not_planned: false, reopen: false, resolve: true, resolve_in_commit: true,
            resolve_in_next_release: false, unresolve: false, counts: true, visibility: false,
            webhook_nudge: false, conditional_etag: false, cross_source_refs: true,
        },
        setup_methods: vec![SetupMethodDescriptor {
            kind: SetupMethodKind::Token, label: "Token".into(),
            attribution: "Comments post as Acme bot.".into(), inputs: vec![],
            steps: vec!["Enter token.".into()], settings_page: None,
            permissions: vec![ProviderPermission {
                name: "Issues".into(), level: "write".into(),
                reason: "Resolve crashes".into(), required: true,
            }],
            expiry_note: None,
        }],
        actions: vec![ProviderActionDescriptor {
            id: "resolve_on_done".into(), label: "Resolve on Done".into(),
            help: "Resolves crash when ticket is Done.".into(), default_enabled: true,
        }],
        state_labels: BTreeMap::from([
            (NormalizedExternalState::Open, "Unresolved".into()),
            (NormalizedExternalState::Closed, "Resolved".into()),
            (NormalizedExternalState::Resolved, "Resolved".into()),
            (NormalizedExternalState::Ignored, "Ignored".into()),
            (NormalizedExternalState::Unknown, "Unknown".into()),
        ]),
        rate_limit_hints: RateLimitHints {
            max_concurrent_requests: 2, default_page_size: 25,
            supports_etag: false, respects_retry_after: true, reset_header: None,
        },
    }
}

#[test]
fn fourth_error_monitor_provider_cards_project_error_monitor_and_resolve_action() {
    let registry = IntegrationProviderRegistry::builder()
        .register_manifest(acme_error_monitor_manifest())
        .unwrap()
        .build();
    let now = OffsetDateTime::now_utc();
    let item = ExternalItemRecord {
        id: "ext-acme-2".into(), project_id: "proj-1".into(), link_id: None,
        task_id: Some("task-2".into()), external_key: "WEB-7".into(), short_ref: "WEB-7".into(),
        url: "https://errors.acme.test/acme/web/7".into(),
        identity: ExternalItemIdentity {
            provider_id: "acme_errors".into(), host: "errors.acme.test".into(),
            external_scope: "acme/web".into(), external_id: "CRASH-7".into(),
            regression_generation: 0,
        },
        relation_kind: ExternalItemRelation::Imported,
        disposition: ExternalItemDisposition::Imported,
        normalized_state: NormalizedExternalState::Open, state_label: "Unresolved".into(),
        visibility: ExternalVisibility::Private, counts: None, first_retrieved_at: now,
        last_external_updated_at: None, observed_at: now, content_sha256: [0xbb; 32],
        snapshot_attachment_id: None, checklist_resolved_at: None,
        checklist_closed_by_action_id: None, latest_activity_summary: None,
        last_error_code: None, created_at: now, updated_at: now,
    };
    let cards = project_external_item_cards(&registry, &[item], &BTreeMap::new(), &[], true);
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].item.category, ProviderCategory::ErrorMonitor);
    let planned = cards[0].item.planned.as_ref().unwrap();
    assert_eq!(planned.on_done_text, "Resolve crash with a note");
    assert_eq!(planned.on_cancel_text, "Post a comment");
}
