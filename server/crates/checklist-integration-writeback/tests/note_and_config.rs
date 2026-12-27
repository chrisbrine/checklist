//! Pure unit tests for public-safe `external_note` validation, comment building,
//! idempotency markers and `WriteBackConfig` parsing (`CL-749`, §6.1–§6.2).

use checklist_integration_core::{ExternalActionKind, ResolvePreference};
use checklist_integration_writeback::{
    CommentStyle, ExternalNoteError, WriteBackConfig, build_outbound_comment,
    derive_idempotency_marker, extract_commit_sha, fixed_fallback_comment, parse_external_note_arg,
    validate_external_note, validate_optional_external_note,
};
use checklist_store_integrations::ActionTriggerEvent;
use serde_json::json;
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
