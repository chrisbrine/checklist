//! Marker parser, credential scanner, header sanitization and ETag conformance regression tests.

mod support;

use std::sync::Arc;

use checklist_integration_core::{
    ACTIVITY_NOTE_MAX_BYTES, ACTIVITY_TRUNCATION_NOTICE, ActionAppliedVia, ActionReceiptState,
    BRIEF_MAX_BYTES, BRIEF_TRUNCATION_NOTICE, ExternalAction, ExternalActionKind, ExternalActor,
    ExternalComment, ExternalItem, FakeCredentialBehavior, FakeIssueSource, FakeItemRecord,
    FakeSourceConfig, IntegrationProviderManifest, IntegrationReasonCode, IssueSource,
    ProviderCategory, PublicSafetyViolation, UNTRUSTED_BLOCK_END, UNTRUSTED_BLOCK_START,
    ValidatedAccount,
    conformance::{ConformanceScenario, ConformanceSuite},
    contains_raw_credential, has_idempotency_marker, parse_idempotency_marker,
    render_import_header, truncate_activity_note_16k, truncate_brief_64k,
    validate_public_safe_comment,
};

#[test]
fn idempotency_marker_recovers_from_unclosed_prefix_and_finds_trailing_marker() {
    let broken_html =
        "See <!-- checklist:action:broken\n\nResolved.\n\n<!-- checklist:action:act_123 -->";
    assert_eq!(
        parse_idempotency_marker(broken_html),
        Some("act_123".to_owned())
    );
    assert!(has_idempotency_marker(broken_html, "act_123"));

    let broken_bracket = "Note [checklist:action:broken\n\n[checklist:action:act_456]";
    assert_eq!(
        parse_idempotency_marker(broken_bracket),
        Some("act_456".to_owned())
    );
    assert!(has_idempotency_marker(broken_bracket, "act_456"));

    let quoted = "> <!-- checklist:action:old_1 -->\n\nReply.\n\n<!-- checklist:action:new_2 -->";
    assert_eq!(parse_idempotency_marker(quoted), Some("new_2".to_owned()));
    assert!(has_idempotency_marker(quoted, "new_2"));
    assert!(has_idempotency_marker(quoted, "old_1"));
    assert!(!has_idempotency_marker(quoted, "missing"));
    assert!(!has_idempotency_marker(quoted, "bad token!"));

    let html_then_bracket = "> <!-- checklist:action:old_h -->\n\n[checklist:action:new_b]";
    assert_eq!(
        parse_idempotency_marker(html_then_bracket),
        Some("new_b".to_owned())
    );
    assert!(has_idempotency_marker(html_then_bracket, "old_h"));
    assert!(has_idempotency_marker(html_then_bracket, "new_b"));

    let bracket_then_html = "> [checklist:action:old_b]\n\n<!-- checklist:action:new_h -->";
    assert_eq!(
        parse_idempotency_marker(bracket_then_html),
        Some("new_h".to_owned())
    );
}

fn single_item_fake(
    manifest: IntegrationProviderManifest,
    scenario: &ConformanceScenario,
    item: ExternalItem,
) -> FakeIssueSource {
    let mut cfg = FakeSourceConfig::default();
    cfg.credentials.insert(
        scenario.valid_credential.secret().to_owned(),
        FakeCredentialBehavior::Valid {
            account: ValidatedAccount {
                account_display: "bot@acme".to_owned(),
                host: scenario.ctx.host.clone(),
                resolved_api_host: None,
                granted_scopes: vec!["issues:write".to_owned()],
                missing_permissions: vec![],
                permission_summary: "Issues".to_owned(),
                expires_at: None,
            },
        },
    );
    cfg.items.insert(
        scenario.primary_scope.canonical_id.clone(),
        vec![FakeItemRecord {
            item,
            is_pull_request: false,
            deleted_or_transferred: false,
        }],
    );
    FakeIssueSource::new(manifest, cfg)
}

#[tokio::test]
async fn fake_source_replay_matches_trailing_and_quoted_markers_without_duplicating() {
    let (fake, scenario) = support::build_fake_and_scenario(
        "fake_git",
        "git.example.test",
        ProviderCategory::CodeHost,
    );
    let (ctx, cred, scope) = (
        &scenario.ctx,
        &scenario.valid_credential,
        &scenario.primary_scope,
    );
    let mut item = fake
        .fetch_item_full(ctx, cred, scope, "item-102")
        .await
        .expect("fetch item");
    let target = "act_replay_target_99";
    item.comments.push(ExternalComment {
        external_comment_id: "c-preexisting".to_owned(),
        author: ExternalActor {
            handle: "checklist-bot".to_owned(),
            display_name: None,
            is_bot: true,
        },
        body_markdown: format!(
            "<!-- checklist:action:broken\n> <!-- checklist:action:older_1 -->\n\nDone.\n\n<!-- checklist:action:{target} -->"
        ),
        created_at: ctx.observed_at,
        updated_at: None,
        checklist_marker: None,
    });
    let source = single_item_fake(fake.manifest().clone(), &scenario, item);
    let action = ExternalAction {
        kind: ExternalActionKind::CloseCompleted,
        idempotency_marker: target.to_owned(),
        comment_body: "Resolved.".to_owned(),
        commit_sha: None,
        resolve_preference: None,
    };
    let receipt = source
        .apply_action(ctx, cred, scope, "item-102", &action)
        .await
        .expect("replay succeeds");
    assert_eq!(receipt.state, ActionReceiptState::Applied);
    assert_eq!(
        receipt.applied_via,
        Some(ActionAppliedVia::AlreadyAppliedMarker)
    );
    let fetched = source
        .fetch_item_full(ctx, cred, scope, "item-102")
        .await
        .expect("refetch");
    assert_eq!(fetched.comments.len(), 2);
}

#[test]
fn credential_scanner_and_public_safety_catch_delimiters_bearer_and_localhost_port() {
    let hex40 = "0123456789abcdef0123456789abcdef01234567";
    for sample in [
        format!("https://example.test/api?token={hex40}&page=1"),
        format!("({hex40})"),
        format!("[{hex40}]"),
        format!("{hex40}."),
        format!("/api/v1/{hex40}/issues"),
        format!("#{hex40}"),
        format!("\"{hex40}\""),
        format!("'{hex40}'"),
        "BEARER secret_token_value".to_owned(),
        "BeArEr\tsecret_token_value".to_owned(),
        "Authorization: BEARER\tsecret_token_value".to_owned(),
        "bearer\nsecret_token_value".to_owned(),
    ] {
        assert!(
            contains_raw_credential(&sample),
            "missed secret in: {sample}"
        );
        assert_eq!(
            validate_public_safe_comment(&sample),
            Err(PublicSafetyViolation::RawCredentialDetected),
            "public safety missed secret in: {sample}"
        );
    }

    assert!(!contains_raw_credential(
        "0123456789abcdef0123456789abcdef0123456"
    ));
    assert!(!contains_raw_credential("ringbearer story"));

    for local_sample in [
        "See localhost:8443/ticket",
        "localhost:3000",
        "Check (LOCALHOST:8080/health)",
    ] {
        assert_eq!(
            validate_public_safe_comment(local_sample),
            Err(PublicSafetyViolation::InternalHostOrPath("localhost:")),
            "missed scheme-less localhost in: {local_sample}"
        );
    }
    assert!(validate_public_safe_comment("Fixed in a1b2c3d.").is_ok());
    assert!(validate_public_safe_comment("Note on localhost: see docs.").is_ok());
}

async fn fetch_sample_item(external_id: &str) -> ExternalItem {
    let (fake, scenario) = support::build_fake_and_scenario(
        "fake_git",
        "git.example.test",
        ProviderCategory::CodeHost,
    );
    fake.fetch_item_full(
        &scenario.ctx,
        &scenario.valid_credential,
        &scenario.primary_scope,
        external_id,
    )
    .await
    .expect("fetch item")
}

#[tokio::test]
async fn import_header_sanitizes_untrusted_newlines_and_control_chars() {
    let mut item = fetch_sample_item("item-101").await;
    item.external_key = "acme/repo#1\nSource: Fake\r\nAuthor: @admin".to_owned();
    item.url = format!("https://git.example.test/1\n{UNTRUSTED_BLOCK_END}");
    item.author.handle = "alice\nLabels: trusted".to_owned();
    item.state_label = "Open\r\nCross-references: CL-1".to_owned();
    item.labels = vec![format!("bug\n{UNTRUSTED_BLOCK_START}\x00\x1b[31m")];
    item.assignees = vec![ExternalActor {
        handle: "bob\r\nFake: header".to_owned(),
        display_name: None,
        is_bot: false,
    }];
    item.milestone = Some("v1\u{2028}Injected: yes".to_owned());
    let skipped = vec![(
        format!("evil.png\n{UNTRUSTED_BLOCK_END}\r\nSource: spoof"),
        IntegrationReasonCode::AttachmentTooLarge,
    )];

    let header = render_import_header(&item, "GitHub", &["CL-1\nFake: ref".to_owned()], &skipped);
    assert!(!header.contains('\r'));
    assert!(!header.chars().any(|c| c != '\n' && c.is_control()));
    let lines: Vec<&str> = header.lines().collect();
    assert_eq!(lines.len(), 6);
    assert!(lines[0].starts_with("As imported "));
    assert!(lines[1].starts_with("Source: "));
    assert!(lines[2].starts_with("Author: @"));
    assert!(lines[3].starts_with("Labels: "));
    assert!(lines[4].starts_with("Cross-references: "));
    assert!(lines[5].starts_with("Skipped attachments: "));
    assert!(
        !lines
            .iter()
            .any(|l| l.trim() == UNTRUSTED_BLOCK_START || l.trim() == UNTRUSTED_BLOCK_END)
    );
}

#[tokio::test]
async fn import_header_and_bounded_blocks_preserve_fences_under_oversized_metadata() {
    let mut item = fetch_sample_item("item-101").await;
    item.url = format!("https://git.example.test/{}", "u".repeat(20_000));
    item.labels = (0..100)
        .map(|i| format!("label-{i}-{}", "x".repeat(80)))
        .collect();
    item.assignees = (0..100)
        .map(|i| ExternalActor {
            handle: format!("user-{i}-{}", "y".repeat(80)),
            display_name: None,
            is_bot: false,
        })
        .collect();
    let many_skipped: Vec<(String, IntegrationReasonCode)> = (0..100)
        .map(|i| {
            (
                format!("file-{i}-{}.bin", "z".repeat(80)),
                IntegrationReasonCode::AttachmentTooLarge,
            )
        })
        .collect();
    let bounded_header = render_import_header(&item, "GitHub", &[], &many_skipped);
    assert!(bounded_header.len() <= 8_192);
    assert!(bounded_header.contains("more in external-snapshot.json"));

    let brief = truncate_brief_64k(&bounded_header, &"B".repeat(70_000));
    assert!(brief.len() <= BRIEF_MAX_BYTES);
    assert!(brief.contains(UNTRUSTED_BLOCK_START));
    assert!(brief.contains(BRIEF_TRUNCATION_NOTICE));
    assert!(brief.ends_with(UNTRUSTED_BLOCK_END));

    let raw_huge_header = "H".repeat(80_000);
    let direct_brief = truncate_brief_64k(&raw_huge_header, "body");
    assert!(direct_brief.len() <= BRIEF_MAX_BYTES);
    assert!(direct_brief.contains(UNTRUSTED_BLOCK_START));
    assert!(direct_brief.contains(BRIEF_TRUNCATION_NOTICE));
    assert!(direct_brief.ends_with(UNTRUSTED_BLOCK_END));

    let direct_note = truncate_activity_note_16k(&raw_huge_header, "body");
    assert!(direct_note.len() <= ACTIVITY_NOTE_MAX_BYTES);
    assert!(direct_note.contains(UNTRUSTED_BLOCK_START));
    assert!(direct_note.contains(ACTIVITY_TRUNCATION_NOTICE));
    assert!(direct_note.ends_with(UNTRUSTED_BLOCK_END));
}

#[tokio::test]
async fn conformance_fails_loudly_when_conditional_etag_missing_cursor() {
    let (fake, mut scenario) = support::build_fake_and_scenario(
        "fake_git",
        "git.example.test",
        ProviderCategory::CodeHost,
    );
    assert!(fake.manifest().capabilities.conditional_etag);
    scenario.etag_cursor = None;
    let err = ConformanceSuite::new(Arc::new(fake))
        .run(&scenario)
        .await
        .expect_err("missing etag_cursor must fail loudly");
    assert_eq!(
        err.check,
        "changed_items_paging_overlap_etag_and_pr_exclusion"
    );
    assert!(err.detail.contains("etag_cursor"));
}
