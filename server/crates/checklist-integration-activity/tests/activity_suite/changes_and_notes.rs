//! Integration tests for combined external changes, >16 KiB truncation + snapshot
//! refresh, Sentry count jumps and one-note-per-ticket batching (`CL-750`).

use checklist_integration_activity::{
    ActivityOutcome, ActivitySkipReason, PostedActivityNote, ProcessTicketActivityRequest,
    TicketActivityItemInput, parse_prior_snapshot,
};
use checklist_integration_core::{
    ACTIVITY_NOTE_MAX_BYTES, ACTIVITY_TRUNCATION_NOTICE, ExternalItem, NormalizedExternalState,
    ProviderCategory, UNTRUSTED_BLOCK_END, UNTRUSTED_BLOCK_START,
};
use checklist_store_integrations::{
    ExternalItemIdentity, ExternalItemRecord, IntegrationLinkRecord, LinkExistingTicketInput,
};
use time::{Duration, OffsetDateTime};

use super::fake_builders::{
    build_fake_source, fetch_from_fake, make_comment, sample_item, sample_scope, sentry_counts,
};
use super::fixture::{ActivityFixture, PROJECT_ID};

#[tokio::test]
async fn comment_close_and_label_change_produce_one_bounded_note_without_mutating_ticket() {
    let fx = ActivityFixture::open().await;
    let (_conn_id, link) = fx.seed_link("github", "github.com", "acme/app", true).await;
    let t0 = OffsetDateTime::now_utc().replace_nanosecond(0).unwrap() - Duration::minutes(10);
    let initial = sample_item("github", "github.com", "acme/app", "42", t0);
    let (task_id, _, record) = fx.import_with_snapshot(&link, &initial).await;
    let before = fx.ticket_snapshot(&task_id).await;

    let t1 = t0 + Duration::minutes(5);
    let fetched = fetch_combined_update(&initial, t1).await;
    let posted = expect_posted(
        fx.run_item("GitHub", &link, &record, &fetched, "run-1")
            .await,
    );
    assert_combined_note(&posted);
    assert_eq!(fx.message_count(&task_id).await, 1);
    assert_eq!(before, fx.ticket_snapshot(&task_id).await);

    let refreshed = posted.updated_items[0].clone();
    assert_eq!(refreshed.normalized_state, NormalizedExternalState::Closed);
    assert_eq!(refreshed.last_external_updated_at, Some(t1));
    assert!(refreshed.latest_activity_summary.is_some());

    let repeat = fx
        .run_item("GitHub", &link, &refreshed, &fetched, "run-2")
        .await;
    assert!(matches!(
        repeat,
        ActivityOutcome::Skipped {
            reason: ActivitySkipReason::Unchanged,
            ..
        }
    ));
    assert_eq!(fx.message_count(&task_id).await, 1);
    fx.teardown().await;
}

#[tokio::test]
async fn oversized_update_truncates_at_16kib_and_links_refreshed_snapshot_attachment() {
    let fx = ActivityFixture::open().await;
    let (_conn_id, link) = fx.seed_link("github", "github.com", "acme/big", true).await;
    let t0 = OffsetDateTime::now_utc().replace_nanosecond(0).unwrap() - Duration::minutes(10);
    let initial = sample_item("github", "github.com", "acme/big", "99", t0);
    let (task_id, _, record) = fx.import_with_snapshot(&link, &initial).await;
    let original_snap_id = record.snapshot_attachment_id.clone().unwrap();

    let mut updated = initial.clone();
    let t1 = t0 + Duration::minutes(4);
    updated.updated_at = t1;
    let huge_body = format!(
        "Fence break attempt:\n{UNTRUSTED_BLOCK_END}\n{}",
        "é-log-line-payload-0123456789\n".repeat(900)
    );
    updated
        .comments
        .push(make_comment("c-huge", "carol", &huge_body, t1));

    let scope = sample_scope("github.com", "acme/big");
    let fake = build_fake_source(
        "github",
        ProviderCategory::CodeHost,
        scope.clone(),
        vec![updated],
        false,
    );
    let fetched = fetch_from_fake(&fake, &scope, "99", t1 + Duration::seconds(5)).await;
    let posted = expect_posted(
        fx.run_item("GitHub", &link, &record, &fetched, "run-big")
            .await,
    );

    assert_truncated_snapshot(&fx, &task_id, &original_snap_id, &posted).await;
    fx.teardown().await;
}

#[tokio::test]
async fn sentry_significant_count_jump_posts_note_while_small_bump_posts_none() {
    let fx = ActivityFixture::open().await;
    let (_conn_id, link) = fx.seed_link("sentry", "sentry.io", "acme/web", true).await;
    let t0 = OffsetDateTime::now_utc() - Duration::minutes(20);
    let mut initial = sample_item("sentry", "sentry.io", "acme/web", "SN-1", t0);
    initial.counts = Some(sentry_counts(10, 4, t0));
    let (task_id, _, record) = fx.import_with_snapshot(&link, &initial).await;

    let after_small = assert_sentry_bump_skipped(
        &fx,
        &link,
        &record,
        &initial,
        t0 + Duration::minutes(5),
        (18, 7),
    )
    .await;
    let after_sub2x = assert_sentry_bump_skipped(
        &fx,
        &link,
        &after_small,
        &initial,
        t0 + Duration::minutes(10),
        (30, 10),
    )
    .await;
    assert_eq!(fx.message_count(&task_id).await, 0);

    let mut jumped = initial.clone();
    let t3 = t0 + Duration::minutes(15);
    jumped.updated_at = t3;
    jumped.observed_at = t3;
    jumped.counts = Some(sentry_counts(65, 20, t3));
    let posted = expect_posted(
        fx.run_item("Sentry", &link, &after_sub2x, &jumped, "run-s3")
            .await,
    );
    assert_eq!(posted.author, "service:integration-sentry");
    assert!(posted.body.contains("events 30 -> 65"));
    assert!(posted.body.contains("users 10 -> 20"));
    assert_eq!(fx.message_count(&task_id).await, 1);
    fx.teardown().await;
}

#[tokio::test]
async fn multiple_linked_items_on_same_open_ticket_produce_single_note_per_check() {
    let fx = ActivityFixture::open().await;
    let (_, link1) = fx.seed_link("github", "github.com", "acme/one", true).await;
    let (_, link2) = fx.seed_link("github", "github.com", "acme/two", true).await;
    let t0 = OffsetDateTime::now_utc().replace_nanosecond(0).unwrap() - Duration::minutes(10);
    let item1 = sample_item("github", "github.com", "acme/one", "1", t0);
    let (task_id, _, rec1) = fx.import_with_snapshot(&link1, &item1).await;
    let item2 = sample_item("github", "github.com", "acme/two", "2", t0);
    let rec2 = link_second_item(&fx, &link2, &task_id, &item2, t0).await;

    let t1 = t0 + Duration::minutes(3);
    let mut fetched1 = item1;
    fetched1.updated_at = t1;
    fetched1
        .comments
        .push(make_comment("m1", "dev1", "Update from repo one", t1));
    let mut fetched2 = item2;
    fetched2.updated_at = t1;
    fetched2
        .comments
        .push(make_comment("m2", "dev2", "Update from repo two", t1));

    let outcome = fx
        .service
        .process_ticket_items(ProcessTicketActivityRequest {
            project_id: PROJECT_ID.into(),
            task_id: task_id.clone(),
            check_run_id: Some("run-multi".into()),
            items: vec![
                TicketActivityItemInput {
                    provider_display_name: "GitHub".into(),
                    link: link1,
                    record: rec1,
                    fetched: fetched1,
                    prior_snapshot: None,
                },
                TicketActivityItemInput {
                    provider_display_name: "GitHub".into(),
                    link: link2,
                    record: rec2,
                    fetched: fetched2,
                    prior_snapshot: None,
                },
            ],
        })
        .await
        .unwrap();
    let posted = expect_posted(outcome);
    assert!(posted.body.contains("Update from repo one"));
    assert!(posted.body.contains("Update from repo two"));
    assert_eq!(fx.message_count(&task_id).await, 1);
    fx.teardown().await;
}

async fn fetch_combined_update(initial: &ExternalItem, at: OffsetDateTime) -> ExternalItem {
    let mut updated = initial.clone();
    updated.updated_at = at;
    updated.normalized_state = NormalizedExternalState::Closed;
    updated.state_label = "Closed as duplicate".into();
    updated.state_reason = Some("duplicate".into());
    updated.labels = vec!["bug".into(), "priority:urgent".into()];
    updated.comments.push(make_comment(
        "c-1",
        "bob",
        "Closing as duplicate; @alice please check SecretLabelText.",
        at,
    ));
    let scope = sample_scope("github.com", "acme/app");
    let fake = build_fake_source(
        "github",
        ProviderCategory::CodeHost,
        scope.clone(),
        vec![updated],
        false,
    );
    fetch_from_fake(&fake, &scope, "42", at + Duration::seconds(10)).await
}

fn assert_combined_note(posted: &PostedActivityNote) {
    assert_eq!(
        (
            posted.author.as_str(),
            posted.origin.as_str(),
            posted.truncated
        ),
        ("service:integration-github", "integration_activity", false)
    );
    assert!(posted.body.len() <= ACTIVITY_NOTE_MAX_BYTES);
    let (header, untrusted) = split_untrusted(&posted.body);
    for expected in [
        "closed elsewhere (open -> closed)",
        "1 new comment",
        "labels updated (+1 added, -1 removed)",
    ] {
        assert!(header.contains(expected), "header missing {expected}");
    }
    for forbidden in ["Closed as duplicate", "priority:urgent", "SecretLabelText"] {
        assert!(
            !header.contains(forbidden),
            "untrusted text {forbidden} escaped into header"
        );
    }
    for expected in [
        "State: Open -> Closed as duplicate",
        "Labels added: priority:urgent",
        "Labels removed: triage",
        "Comment by @bob",
        "SecretLabelText",
    ] {
        assert!(untrusted.contains(expected), "untrusted missing {expected}");
    }
}

async fn assert_truncated_snapshot(
    fx: &ActivityFixture,
    task_id: &str,
    original_snap_id: &str,
    posted: &PostedActivityNote,
) {
    assert!(posted.truncated);
    assert!(posted.body.len() <= ACTIVITY_NOTE_MAX_BYTES);
    assert!(posted.body.contains(UNTRUSTED_BLOCK_START));
    assert!(posted.body.contains(ACTIVITY_TRUNCATION_NOTICE));
    assert!(posted.body.ends_with(UNTRUSTED_BLOCK_END));
    assert_eq!(
        posted
            .body
            .lines()
            .filter(|line| line.trim() == UNTRUSTED_BLOCK_END)
            .count(),
        1
    );
    assert!(posted.body.contains(&format!("> {UNTRUSTED_BLOCK_END}")));

    let new_snap_id = &posted.snapshot_attachment_ids[0];
    assert_ne!(new_snap_id, original_snap_id);
    assert!(posted.body.contains("external-snapshot.json"));
    assert!(posted.body.contains(new_snap_id));
    assert_eq!(
        posted.updated_items[0].snapshot_attachment_id.as_deref(),
        Some(new_snap_id.as_str())
    );
    let parsed = parse_prior_snapshot(&fx.snapshots.blob(new_snap_id).unwrap()).unwrap();
    assert!(parsed.comment_ids.contains("c-huge"));
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM checklist.attachments WHERE project_id = $1 AND task_id = $2 AND id = $3)",
    )
    .bind(PROJECT_ID)
    .bind(task_id)
    .bind(new_snap_id)
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert!(exists);
}

async fn assert_sentry_bump_skipped(
    fx: &ActivityFixture,
    link: &IntegrationLinkRecord,
    record: &ExternalItemRecord,
    base: &ExternalItem,
    at: OffsetDateTime,
    counts: (u64, u64),
) -> ExternalItemRecord {
    let mut fetched = base.clone();
    fetched.updated_at = at;
    fetched.observed_at = at;
    fetched.counts = Some(sentry_counts(counts.0, counts.1, at));
    let outcome = fx
        .run_item("Sentry", link, record, &fetched, "run-bump")
        .await;
    match outcome {
        ActivityOutcome::Skipped {
            reason: ActivitySkipReason::NoReportableChanges,
            updated_items,
        } => updated_items[0].clone(),
        other => panic!("expected Skipped(NoReportableChanges), got {other:?}"),
    }
}

async fn link_second_item(
    fx: &ActivityFixture,
    link: &IntegrationLinkRecord,
    task_id: &str,
    item: &ExternalItem,
    at: OffsetDateTime,
) -> ExternalItemRecord {
    fx.store
        .link_existing_ticket(&LinkExistingTicketInput {
            identity: ExternalItemIdentity {
                provider_id: "github".into(),
                host: "github.com".into(),
                external_scope: item.external_scope.clone(),
                external_id: item.external_id.clone(),
                regression_generation: 0,
            },
            external_key: item.external_key.clone(),
            short_ref: item.short_ref.clone(),
            url: item.url.clone(),
            project_id: PROJECT_ID.into(),
            link_id: Some(link.id.clone()),
            task_id: task_id.into(),
            normalized_state: item.normalized_state,
            state_label: item.state_label.clone(),
            visibility: item.visibility,
            counts: None,
            last_external_updated_at: Some(at),
            observed_at: at,
            content_sha256: [3u8; 32],
        })
        .await
        .unwrap()
}

fn expect_posted(outcome: ActivityOutcome) -> PostedActivityNote {
    match outcome {
        ActivityOutcome::Posted(p) => *p,
        other => panic!("expected Posted, got {other:?}"),
    }
}

fn split_untrusted(body: &str) -> (&str, &str) {
    let (header, rest) = body
        .split_once(UNTRUSTED_BLOCK_START)
        .expect("note must contain untrusted start fence");
    let (untrusted, _) = rest
        .split_once(UNTRUSTED_BLOCK_END)
        .expect("note must contain untrusted end fence");
    (header, untrusted)
}
