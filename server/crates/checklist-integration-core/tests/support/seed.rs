//! Seed credentials, items and attachments for offline conformance tests.

use std::collections::BTreeMap;

use checklist_integration_core::{
    ExternalActor, ExternalAttachmentRef, ExternalComment, ExternalItem, ExternalItemCounts,
    ExternalScope, ExternalVisibility, FakeAttachmentBehavior, FakeCredentialBehavior,
    FakeItemRecord, FakeSourceConfig, NormalizedExternalState, ValidatedAccount,
};
use serde_json::json;
use time::{Duration, OffsetDateTime};

use super::fixed_time;

pub(super) fn build_seed_config(
    provider_id: &str,
    host: &str,
    scopes: Vec<ExternalScope>,
) -> FakeSourceConfig {
    let records = build_seed_records(provider_id, host);
    let attachments = build_seed_attachments(host);
    FakeSourceConfig {
        credentials: build_seed_credentials(host),
        scopes,
        items: BTreeMap::from([("acme/sudoku".to_owned(), records)]),
        attachments,
        scope_etags: BTreeMap::from([("acme/sudoku".to_owned(), "\"etag-v1\"".to_owned())]),
        rate_limited_scopes: BTreeMap::from([(
            "acme/busy".to_owned(),
            fixed_time(600)
                .format(&time::format_description::well_known::Rfc3339)
                .expect("rfc3339"),
        )]),
        webhook_secret: Some("whsec-demo".to_owned()),
        use_bracketed_marker: false,
    }
}

fn build_seed_credentials(host: &str) -> BTreeMap<String, FakeCredentialBehavior> {
    BTreeMap::from([
        (
            "tok-valid".to_owned(),
            FakeCredentialBehavior::Valid {
                account: ValidatedAccount {
                    account_display: "bot@acme".to_owned(),
                    host: host.to_owned(),
                    resolved_api_host: None,
                    granted_scopes: vec!["issues:write".to_owned()],
                    missing_permissions: vec![],
                    permission_summary: "Issues read & write".to_owned(),
                    expires_at: Some(fixed_time(86_400)),
                },
            },
        ),
        (
            "tok-rejected".to_owned(),
            FakeCredentialBehavior::Rejected {
                message: "401 unauthorized".to_owned(),
            },
        ),
        (
            "tok-expired".to_owned(),
            FakeCredentialBehavior::Expired {
                expired_at: Some(fixed_time(-3600)),
                message: "token expired".to_owned(),
            },
        ),
        (
            "tok-missing-perms".to_owned(),
            FakeCredentialBehavior::PermissionMissing {
                missing_permissions: vec!["Issues:write".to_owned(), "Metadata:read".to_owned()],
                message: "missing required permissions".to_owned(),
            },
        ),
        (
            "tok-pending".to_owned(),
            FakeCredentialBehavior::ApprovalPending {
                message: "organization approval pending".to_owned(),
            },
        ),
        (
            "tok-no-install".to_owned(),
            FakeCredentialBehavior::InstallationMissing {
                install_url: Some(format!("https://{host}/apps/checklist/installations/new")),
                message: "app not installed on any repository".to_owned(),
            },
        ),
    ])
}

struct ItemSeed<'a> {
    provider_id: &'a str,
    host: &'a str,
    external_id: &'a str,
    short_ref: &'a str,
    title: &'a str,
    body: &'a str,
    updated_at: OffsetDateTime,
    labels: Vec<String>,
    attachments: Vec<ExternalAttachmentRef>,
}

fn build_seed_records(provider_id: &str, host: &str) -> Vec<FakeItemRecord> {
    let base = fixed_time(0);
    let bug_body = "### Steps to reproduce\n1. Open daily puzzle\n### Expected\nPuzzle loads\n### Actual\nApp crashes\n### Platform\nmacOS 15\n### Build\n1.4.2";
    let oversized_body = "X".repeat(70_000);
    vec![
        simple_record(
            (provider_id, host, "item-101", "#101"),
            ("Crash on daily puzzle load", bug_body),
            base - Duration::seconds(120),
            vec!["bug".to_owned(), "priority:high".to_owned()],
        ),
        simple_record(
            (provider_id, host, "item-102", "#102"),
            (
                "Clarify keyboard shortcuts",
                "Where are keyboard shortcuts listed?",
            ),
            base + Duration::seconds(60),
            vec!["question".to_owned()],
        ),
        FakeItemRecord {
            is_pull_request: true,
            ..simple_record(
                (provider_id, host, "pr-103", "#103"),
                ("PR that must be excluded", "Pull request body"),
                base + Duration::seconds(90),
                vec![],
            )
        },
        FakeItemRecord {
            deleted_or_transferred: true,
            ..simple_record(
                (provider_id, host, "item-404", "#404"),
                ("Deleted issue", "Gone"),
                base + Duration::seconds(100),
                vec![],
            )
        },
        oversized_record(
            provider_id,
            host,
            &oversized_body,
            base + Duration::seconds(120),
        ),
    ]
}

fn simple_record(
    ids: (&str, &str, &str, &str),
    text: (&str, &str),
    updated_at: OffsetDateTime,
    labels: Vec<String>,
) -> FakeItemRecord {
    record_for(
        ItemSeed {
            provider_id: ids.0,
            host: ids.1,
            external_id: ids.2,
            short_ref: ids.3,
            title: text.0,
            body: text.1,
            updated_at,
            labels,
            attachments: vec![],
        },
        false,
        false,
    )
}

fn oversized_record(
    provider_id: &str,
    host: &str,
    body: &str,
    updated_at: OffsetDateTime,
) -> FakeItemRecord {
    record_for(
        ItemSeed {
            provider_id,
            host,
            external_id: "item-big",
            short_ref: "#105",
            title: "Huge log dump with attachments",
            body,
            updated_at,
            labels: vec!["bug".to_owned()],
            attachments: oversized_attachments(host),
        },
        false,
        false,
    )
}

fn oversized_attachments(host: &str) -> Vec<ExternalAttachmentRef> {
    vec![
        ExternalAttachmentRef {
            external_attachment_id: Some("att-ok".to_owned()),
            filename: "screen.png".to_owned(),
            media_type: Some("image/png".to_owned()),
            declared_bytes: Some(12),
            download_url: format!("https://files.{host}/att-ok"),
            requires_provider_auth: true,
            skip_reason: None,
        },
        ExternalAttachmentRef {
            external_attachment_id: Some("att-big".to_owned()),
            filename: "dump.bin".to_owned(),
            media_type: Some("application/octet-stream".to_owned()),
            declared_bytes: Some(50_000_000),
            download_url: format!("https://files.{host}/att-big"),
            requires_provider_auth: true,
            skip_reason: None,
        },
        ExternalAttachmentRef {
            external_attachment_id: Some("att-denied".to_owned()),
            filename: "private.log".to_owned(),
            media_type: Some("text/plain".to_owned()),
            declared_bytes: Some(64),
            download_url: format!("https://files.{host}/att-denied"),
            requires_provider_auth: true,
            skip_reason: None,
        },
        ExternalAttachmentRef {
            external_attachment_id: Some("att-evil".to_owned()),
            filename: "redirect.png".to_owned(),
            media_type: Some("image/png".to_owned()),
            declared_bytes: Some(16),
            download_url: "https://untrusted.example.invalid/redirect.png".to_owned(),
            requires_provider_auth: false,
            skip_reason: None,
        },
    ]
}

fn build_seed_attachments(host: &str) -> BTreeMap<String, FakeAttachmentBehavior> {
    BTreeMap::from([
        (
            format!("https://files.{host}/att-ok"),
            FakeAttachmentBehavior::Bytes {
                data: b"png-bytes-ok".to_vec(),
            },
        ),
        (
            format!("https://files.{host}/att-big"),
            FakeAttachmentBehavior::Bytes {
                data: vec![0_u8; 64],
            },
        ),
        (
            format!("https://files.{host}/att-denied"),
            FakeAttachmentBehavior::AccessDenied {
                message: "403 attachment access role required".to_owned(),
            },
        ),
    ])
}

fn record_for(
    seed: ItemSeed<'_>,
    is_pull_request: bool,
    deleted_or_transferred: bool,
) -> FakeItemRecord {
    FakeItemRecord {
        item: make_item(seed),
        is_pull_request,
        deleted_or_transferred,
    }
}

fn make_item(seed: ItemSeed<'_>) -> ExternalItem {
    let id = seed.external_id;
    ExternalItem {
        provider_id: seed.provider_id.to_owned(),
        host: seed.host.to_owned(),
        external_scope: "acme/sudoku".to_owned(),
        external_id: id.to_owned(),
        external_key: format!("acme/sudoku{}", seed.short_ref),
        short_ref: seed.short_ref.to_owned(),
        url: format!("https://{}/acme/sudoku/issues/{id}", seed.host),
        title: seed.title.to_owned(),
        body_markdown: seed.body.to_owned(),
        normalized_state: NormalizedExternalState::Open,
        state_label: "Open".to_owned(),
        state_reason: None,
        visibility: ExternalVisibility::Private,
        author: ExternalActor {
            handle: "reporter".to_owned(),
            display_name: Some("Reporter".to_owned()),
            is_bot: false,
        },
        assignees: vec![],
        labels: seed.labels,
        milestone: Some("v1.2".to_owned()),
        issue_type: None,
        created_at: seed.updated_at - Duration::seconds(600),
        updated_at: seed.updated_at,
        observed_at: fixed_time(300),
        counts: Some(ExternalItemCounts {
            events: Some(42),
            users: Some(7),
            last_seen_at: Some(seed.updated_at),
            comments: Some(1),
            reactions: Some(2),
        }),
        comments: vec![ExternalComment {
            external_comment_id: format!("c-{id}"),
            author: ExternalActor {
                handle: "user1".to_owned(),
                display_name: None,
                is_bot: false,
            },
            body_markdown: "Confirmed on my device.".to_owned(),
            created_at: seed.updated_at,
            updated_at: Some(seed.updated_at),
            checklist_marker: None,
        }],
        timeline_refs: vec![],
        attachments: seed.attachments,
        regression_of_resolved: false,
        kind_hint: None,
        priority_hint: None,
        raw_payloads: BTreeMap::from([(
            "issue".to_owned(),
            json!({"id": id, "environment": "production", "level": "error"}),
        )]),
    }
}
