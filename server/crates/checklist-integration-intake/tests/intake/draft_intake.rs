//! Tests for full Draft creation, header/untrusted block, 64 KiB cap, attachments,
//! idempotent second check, and cross-source URL/key `related_to` linking (§4.2, §4.3, §4.5).

use std::collections::BTreeMap;
use std::sync::Arc;

use checklist_integration_core::{
    ATTACHMENT_MAX_BYTES, BRIEF_MAX_BYTES, BRIEF_TRUNCATION_NOTICE, CredentialKind, ExternalItem,
    ExternalItemCounts, FakeAttachmentBehavior, FakeIssueSource, FakeItemRecord,
    IntegrationReasonCode, ResolvedCredential, StartMode, TicketKind, TicketPriority,
    UNTRUSTED_BLOCK_END, UNTRUSTED_BLOCK_START,
};
use checklist_integration_intake::MemoryAttachmentStager;
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime};

use super::builders::{att_ref, fake_manifest, make_github_item, valid_fake_config};
use super::driver::{ImportedTicketSummary, IntakeLinkRequest};
use super::fixture::IntakeFixture;

#[checklist_test_pg::integration_test]
async fn full_draft_creation_attachments_and_idempotent_second_check() {
    let fx = IntakeFixture::open().await;
    let conn_id = fx
        .seed_connection("github", "github.com", CredentialKind::FineGrainedPat)
        .await;
    let link_id = fx
        .seed_link(
            &conn_id,
            ("github", "github.com", "acme/app"),
            StartMode::AllOpen,
            25,
        )
        .await;
    let (item, attachments) = build_rich_github_item();
    let manifest = fake_manifest(
        "github",
        "GitHub",
        "GitHub issues",
        "github.com",
        &["github.com", "objects.githubusercontent.com"],
    );
    let cfg = valid_fake_config(
        "tok-gh",
        "github.com",
        "acme/app",
        vec![FakeItemRecord {
            item,
            is_pull_request: false,
            deleted_or_transferred: false,
        }],
        attachments,
    );
    let creds = BTreeMap::from([(
        conn_id,
        ResolvedCredential::new(CredentialKind::FineGrainedPat, "tok-gh", "github.com"),
    )]);
    let (service, stager) =
        fx.build_service(vec![Arc::new(FakeIssueSource::new(manifest, cfg))], creds);

    let mut req = IntakeLinkRequest::new(&link_id, "corr-1");
    req.mapping_config.extra_tags = vec!["triaged:external".into()];
    let first = service.intake_link(&req).await.unwrap();
    assert_eq!((first.new, first.skipped, first.carried_over), (1, 0, 0));
    let created = &first.created[0];
    assert_skipped_reasons(created);
    assert_draft_ticket(&fx, created).await;
    assert_draft_tags_and_attachments(&fx, &stager, created).await;

    let second = service
        .intake_link(&IntakeLinkRequest::new(&link_id, "corr-2"))
        .await
        .unwrap();
    assert_eq!((second.new, second.carried_over), (0, 0));
    assert_eq!(
        fx.count_table("SELECT count(*) FROM checklist.tickets WHERE project_id = 'proj-intake'")
            .await,
        1
    );
    fx.teardown().await;
}

fn build_rich_github_item() -> (ExternalItem, BTreeMap<String, FakeAttachmentBehavior>) {
    let mut item = make_github_item(
        "acme/app",
        "101",
        "Crash on puzzle load",
        "### Steps to reproduce\nOpen daily puzzle.\n### Expected\nBoard loads.\n### Actual\nApp crashes.",
        OffsetDateTime::now_utc() - Duration::hours(1),
    );
    let ok_url = "https://objects.githubusercontent.com/screenshot.png";
    let huge_url = "https://objects.githubusercontent.com/huge.bin";
    let denied_url = "https://objects.githubusercontent.com/private.log";
    let evil_url = "https://evil.example.net/payload.bin";
    item.attachments = vec![
        att_ref("screenshot.png", ok_url, Some(12)),
        att_ref("huge.bin", huge_url, Some(ATTACHMENT_MAX_BYTES + 1)),
        att_ref("private.log", denied_url, Some(10)),
        att_ref("payload.bin", evil_url, Some(10)),
    ];
    let attachments = BTreeMap::from([
        (
            ok_url.into(),
            FakeAttachmentBehavior::Bytes {
                data: b"PNG-RAW-DATA".to_vec(),
            },
        ),
        (
            denied_url.into(),
            FakeAttachmentBehavior::AccessDenied {
                message: "403 forbidden".into(),
            },
        ),
    ]);
    (item, attachments)
}

fn assert_skipped_reasons(created: &ImportedTicketSummary) {
    assert_eq!(created.downloaded_attachments, 1);
    let codes: Vec<_> = created
        .skipped_attachments
        .iter()
        .map(|s| s.reason_code)
        .collect();
    assert_eq!(
        codes,
        vec![
            IntegrationReasonCode::AttachmentTooLarge,
            IntegrationReasonCode::AttachmentAccessDenied,
            IntegrationReasonCode::AttachmentHostDisallowed,
        ]
    );
}

async fn assert_draft_ticket(fx: &IntakeFixture, created: &ImportedTicketSummary) {
    let mut conn = fx.pool.acquire().await.unwrap();
    let ticket = checklist_store_tickets::get(&mut conn, "proj-intake", &created.task_id)
        .await
        .unwrap();
    assert_eq!(
        (
            ticket["readiness"].as_str(),
            ticket["status_category"].as_str(),
            ticket["kind"].as_str(),
            ticket["priority"].as_str(),
            ticket["origin"].as_str(),
            ticket["created_by"].as_str(),
        ),
        (
            Some("draft"),
            Some("queued"),
            Some("bug"),
            Some("high"),
            Some("integration_import"),
            Some("service:integration-github"),
        )
    );
    assert_eq!(
        (
            ticket["starter_fields"]["reproduction"].as_str(),
            ticket["starter_fields"]["expected"].as_str(),
            ticket["starter_fields"]["actual"].as_str(),
        ),
        (
            Some("Open daily puzzle."),
            Some("Board loads."),
            Some("App crashes."),
        )
    );
    assert_draft_brief_sections(ticket["brief"].as_str().unwrap());
}

fn assert_draft_brief_sections(brief: &str) {
    assert!(brief.starts_with("As imported "));
    for required in [
        "acme/app#101",
        "Skipped attachments:",
        "attachment_too_large",
        "attachment_access_denied",
        "attachment_host_disallowed",
        UNTRUSTED_BLOCK_START,
        UNTRUSTED_BLOCK_END,
        "Confirmed on macOS 15.",
    ] {
        assert!(brief.contains(required), "missing {required} in brief");
    }
}

async fn assert_draft_tags_and_attachments(
    fx: &IntakeFixture,
    stager: &MemoryAttachmentStager,
    created: &ImportedTicketSummary,
) {
    let tag_names: Vec<String> = sqlx::query_scalar(
        "SELECT tg.name FROM checklist.ticket_tags tt
         JOIN checklist.tags tg ON tg.project_id = tt.project_id AND tg.id = tt.tag_id
         WHERE tt.project_id = 'proj-intake' AND tt.ticket_id = $1",
    )
    .bind(&created.task_id)
    .fetch_all(&fx.pool)
    .await
    .unwrap();
    assert!(tag_names.contains(&"source:github".to_owned()));
    assert!(tag_names.contains(&"triaged:external".to_owned()));
    let tax_rev: i64 = sqlx::query_scalar(
        "SELECT taxonomy_revision::bigint FROM checklist.projects WHERE id = 'proj-intake'",
    )
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert!(
        tax_rev >= 3,
        "lazy source + extra tags must bump taxonomy_revision"
    );

    let att_names: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM checklist.attachments
         WHERE project_id = 'proj-intake' AND task_id = $1 ORDER BY name",
    )
    .bind(&created.task_id)
    .fetch_all(&fx.pool)
    .await
    .unwrap();
    assert_eq!(att_names, vec!["external-snapshot.json", "screenshot.png"]);

    let snap_bytes = stager.get_bytes(&created.snapshot_attachment_id).unwrap();
    let snap: Value = serde_json::from_slice(&snap_bytes).unwrap();
    assert_eq!(snap["raw_payloads"]["issue"]["id"], "101");
    assert_eq!(snap["skipped_attachments"].as_array().unwrap().len(), 3);
}

#[checklist_test_pg::integration_test]
async fn brief_truncates_at_64k_and_cross_source_ref_creates_related_link() {
    let fx = IntakeFixture::open().await;
    let sentry_conn = fx
        .seed_connection(
            "sentry",
            "sentry.io",
            CredentialKind::InternalIntegrationToken,
        )
        .await;
    let gh_conn = fx
        .seed_connection("github", "github.com", CredentialKind::FineGrainedPat)
        .await;
    let sentry_link = fx
        .seed_link(
            &sentry_conn,
            ("sentry", "sentry.io", "acme/web"),
            StartMode::AllOpen,
            25,
        )
        .await;
    let gh_link = fx
        .seed_link(
            &gh_conn,
            ("github", "github.com", "acme/web"),
            StartMode::AllOpen,
            25,
        )
        .await;

    let now = OffsetDateTime::now_utc();
    let sentry_src = build_cross_ref_sentry_source(now);
    let gh_src = build_cross_ref_github_source(now);
    let creds = BTreeMap::from([
        (
            sentry_conn,
            ResolvedCredential::new(
                CredentialKind::InternalIntegrationToken,
                "tok-s",
                "sentry.io",
            ),
        ),
        (
            gh_conn,
            ResolvedCredential::new(CredentialKind::FineGrainedPat, "tok-gh", "github.com"),
        ),
    ]);
    let (service, _) = fx.build_service(vec![sentry_src, gh_src], creds);

    let s_rep = service
        .intake_link(&IntakeLinkRequest::new(&sentry_link, "c-s"))
        .await
        .unwrap();
    let g_rep = service
        .intake_link(&IntakeLinkRequest::new(&gh_link, "c-g"))
        .await
        .unwrap();
    assert_cross_ref_and_truncation(&fx, &s_rep.created[0], &g_rep.created[0]).await;
    fx.teardown().await;
}

fn build_cross_ref_sentry_source(now: OffsetDateTime) -> Arc<FakeIssueSource> {
    let mut item = make_github_item(
        "acme/web",
        "900",
        "NullPointerException: DailyLoader.swift",
        "Stacktrace in DailyLoader.swift",
        now - Duration::hours(2),
    );
    item.provider_id = "sentry".into();
    item.host = "sentry.io".into();
    item.external_key = "WEB-900".into();
    item.short_ref = "WEB-900".into();
    item.url = "https://sentry.io/organizations/acme/issues/900/".into();
    item.kind_hint = Some(TicketKind::Bug);
    item.priority_hint = Some(TicketPriority::Urgent);
    item.counts = Some(ExternalItemCounts {
        events: Some(250),
        users: Some(42),
        last_seen_at: Some(now),
        comments: None,
        reactions: None,
    });
    item.raw_payloads
        .insert("latest_event".into(), json!({"eventID": "ev-1"}));
    let manifest = fake_manifest(
        "sentry",
        "Sentry",
        "Sentry errors",
        "sentry.io",
        &["sentry.io"],
    );
    let cfg = valid_fake_config(
        "tok-s",
        "sentry.io",
        "acme/web",
        vec![FakeItemRecord {
            item,
            is_pull_request: false,
            deleted_or_transferred: false,
        }],
        BTreeMap::new(),
    );
    Arc::new(FakeIssueSource::new(manifest, cfg))
}

fn build_cross_ref_github_source(now: OffsetDateTime) -> Arc<FakeIssueSource> {
    let oversized_body = format!(
        "See Sentry crash https://sentry.io/organizations/acme/issues/900/\n{}",
        "x".repeat(72_000)
    );
    let item = make_github_item("acme/web", "55", "Follow up on crash", &oversized_body, now);
    let manifest = fake_manifest(
        "github",
        "GitHub",
        "GitHub issues",
        "github.com",
        &["github.com"],
    );
    let cfg = valid_fake_config(
        "tok-gh",
        "github.com",
        "acme/web",
        vec![FakeItemRecord {
            item,
            is_pull_request: false,
            deleted_or_transferred: false,
        }],
        BTreeMap::new(),
    );
    Arc::new(FakeIssueSource::new(manifest, cfg))
}

async fn assert_cross_ref_and_truncation(
    fx: &IntakeFixture,
    sentry_task: &ImportedTicketSummary,
    gh_task: &ImportedTicketSummary,
) {
    assert_eq!(
        gh_task.cross_ref_task_ids,
        vec![sentry_task.task_id.clone()]
    );
    let mut conn = fx.pool.acquire().await.unwrap();
    let gh_doc = checklist_store_tickets::get(&mut conn, "proj-intake", &gh_task.task_id)
        .await
        .unwrap();
    let brief = gh_doc["brief"].as_str().unwrap();
    assert!(brief.len() <= BRIEF_MAX_BYTES);
    assert!(brief.contains(BRIEF_TRUNCATION_NOTICE));
    assert!(brief.contains(&format!("Cross-references: {} \"", sentry_task.task_key)));
    let rels =
        checklist_store_tickets::relation_list(&mut conn, "proj-intake", Some(&gh_task.task_id))
            .await
            .unwrap();
    assert!(rels["relations"].as_array().unwrap().iter().any(|r| {
        r["relation"] == "related_to" && r["target_task_id"] == sentry_task.task_id.as_str()
    }));
}
