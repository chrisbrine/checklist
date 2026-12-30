//! Live PG 19 regression tests for non-truncated label snapshot refresh
//! (`f-stale-label-snapshot`) and `PgDetailsSnapshotStore` fallback (`CL-750`).

use std::sync::Arc;

use checklist_integration_activity::{
    ActivityOutcome, ActivitySkipReason, IntegrationActivityService, PgDetailsSnapshotStore,
    ProcessItemActivityRequest, SNAPSHOT_FILENAME, SnapshotAttachmentStore, SnapshotWriteRequest,
    serialize_snapshot_bounded,
};
use checklist_integration_core::{
    ACTIVITY_NOTE_MAX_BYTES, ACTIVITY_TRUNCATION_NOTICE, ExternalActionKind, ExternalItem,
};
use checklist_store_core::Primary;
use checklist_store_integrations::{ActionTriggerEvent, ExternalItemRecord, IntegrationLinkRecord};
use time::{Duration, OffsetDateTime};

use super::fake_builders::{FakeActionSpec, apply_fake_outbox_action, make_comment, sample_item};
use super::fixture::{ActivityFixture, PROJECT_ID, expect_posted};

#[checklist_test_pg::integration_test]
async fn normal_label_change_refreshes_snapshot_and_prevents_stale_diffs() {
    let fx = ActivityFixture::open().await;
    let (conn_id, link) = fx.seed_link("github", "github.com", "acme/lbl", true).await;
    let t0 = OffsetDateTime::now_utc().replace_nanosecond(0).unwrap() - Duration::minutes(20);
    let initial = sample_item("github", "github.com", "acme/lbl", "88", t0);
    let (task_id, _, rec0) = fx.import_with_snapshot(&link, &initial).await;
    let snap0 = rec0.snapshot_attachment_id.clone().unwrap();

    // 1. Normal (<16 KiB) label change adds "urgent" -> posts note AND refreshes snapshot.
    let (rec1, item_t1) = apply_urgent_label(
        &fx,
        &link,
        &rec0,
        &initial,
        t0 + Duration::minutes(4),
        &snap0,
    )
    .await;
    assert_eq!(fx.message_count(&task_id).await, 1);

    // 2a. Subsequent Checklist-only outbox comment triggers NO spurious duplicate note.
    let t2 = t0 + Duration::minutes(8);
    let item_t2 = apply_fake_outbox_action(
        &fx,
        (&conn_id, &link, &task_id, &rec1),
        &item_t1,
        FakeActionSpec {
            trigger: ActionTriggerEvent::Cancel,
            kind: ExternalActionKind::Comment,
            marker: "act_label_99",
            body: "Acknowledged in Checklist.",
            worker: "lbl-worker",
            at: t2,
        },
    )
    .await;
    let rec2 =
        expect_skipped_no_changes(fx.run_item("GitHub", &link, &rec1, &item_t2, "lbl-2").await);
    assert_eq!(fx.message_count(&task_id).await, 1);

    // 2b. Subsequent external comment does NOT re-report the earlier "urgent" label add.
    let t3 = t0 + Duration::minutes(12);
    let mut item_t3 = item_t2;
    item_t3.updated_at = t3;
    item_t3.observed_at = t3;
    item_t3
        .comments
        .push(make_comment("ext-lbl-1", "dana", "Any status update?", t3));
    let note2 = expect_posted(fx.run_item("GitHub", &link, &rec2, &item_t3, "lbl-3").await);
    assert!(note2.body.contains("Any status update?"));
    assert!(!note2.body.contains("Labels added"));
    assert!(!note2.body.contains("urgent"));

    // 2c. Reverting "urgent" back to initial labels IS detected as removed.
    let t4 = t0 + Duration::minutes(16);
    let mut item_t4 = item_t3;
    item_t4.updated_at = t4;
    item_t4.observed_at = t4;
    item_t4.labels = vec!["bug".into(), "triage".into()];
    let rec3 = note2.updated_items[0].clone();
    let note3 = expect_posted(fx.run_item("GitHub", &link, &rec3, &item_t4, "lbl-4").await);
    assert!(note3.body.contains("labels updated (-1 removed)"));
    assert!(note3.body.contains("Labels removed: urgent"));
    assert_eq!(fx.message_count(&task_id).await, 3);
    fx.teardown().await;
}

#[checklist_test_pg::integration_test]
async fn pg_details_snapshot_store_persists_summaries_and_handles_over_16kib_without_s3() {
    let fx = ActivityFixture::open().await;
    let (_, link) = fx
        .seed_link("github", "github.com", "acme/pgsnap", true)
        .await;
    let primary = Arc::new(Primary::for_verified_primary(fx.pool.clone(), fx.identity));
    let pg_store = Arc::new(PgDetailsSnapshotStore::new(Arc::clone(&primary)));
    let svc = IntegrationActivityService::new(Arc::clone(&primary), Arc::clone(&pg_store));

    let t0 = OffsetDateTime::now_utc().replace_nanosecond(0).unwrap() - Duration::minutes(15);
    let initial = sample_item("github", "github.com", "acme/pgsnap", "31", t0);
    let (task_id, _, mut rec0) = fx.import_with_snapshot(&link, &initial).await;
    let init_att = seed_pg_inline_snapshot(&pg_store, &fx, &task_id, &rec0.id, &initial).await;
    rec0.snapshot_attachment_id = Some(init_att.clone());
    let before_count = count_task_attachments(&fx, &task_id).await;

    let mut item_t1 = advance_item(initial, t0 + Duration::minutes(3));
    item_t1.labels = vec!["bug".into(), "triage".into(), "backend".into()];
    let note1 = expect_posted(run_pg_item(&svc, &link, &rec0, &item_t1, "pg-1").await);
    assert!(note1.body.contains("Labels added: backend"));
    let rec1 = note1.updated_items[0].clone();
    assert_eq!(
        rec1.snapshot_attachment_id.as_deref(),
        Some(init_att.as_str())
    );

    let mut item_t2 = advance_item(item_t1, t0 + Duration::minutes(6));
    item_t2.comments.push(make_comment(
        "pg-c1",
        "eve",
        "Confirmed repro on staging",
        item_t2.updated_at,
    ));
    let note2 = expect_posted(run_pg_item(&svc, &link, &rec1, &item_t2, "pg-2").await);
    assert!(
        note2.body.contains("Confirmed repro on staging") && !note2.body.contains("Labels added")
    );

    let mut item_t3 = advance_item(item_t2, t0 + Duration::minutes(9));
    item_t3.comments.push(make_comment(
        "pg-big",
        "frank",
        &"stack-frame-line-0123456789\n".repeat(800),
        item_t3.updated_at,
    ));
    let note3 =
        expect_posted(run_pg_item(&svc, &link, &note2.updated_items[0], &item_t3, "pg-3").await);
    assert!(note3.truncated && note3.body.len() <= ACTIVITY_NOTE_MAX_BYTES);
    assert!(note3.body.contains(ACTIVITY_TRUNCATION_NOTICE));
    assert_eq!(note3.snapshot_attachment_ids[0], init_att);
    assert!(note3.body.contains(&init_att));
    assert_in_place_snapshot_row(&fx, &task_id, &init_att, before_count, 4).await;
    fx.teardown().await;
}

fn advance_item(mut item: ExternalItem, at: OffsetDateTime) -> ExternalItem {
    item.updated_at = at;
    item.observed_at = at;
    item
}

async fn count_task_attachments(fx: &ActivityFixture, task_id: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*)::bigint FROM checklist.attachments WHERE project_id = $1 AND task_id = $2",
    )
    .bind(PROJECT_ID)
    .bind(task_id)
    .fetch_one(&fx.pool)
    .await
    .unwrap()
}

async fn assert_in_place_snapshot_row(
    fx: &ActivityFixture,
    task_id: &str,
    attachment_id: &str,
    expected_count: i64,
    expected_rev: i64,
) {
    let att_count = count_task_attachments(fx, task_id).await;
    let att_rev: i64 = sqlx::query_scalar(
        "SELECT revision::bigint FROM checklist.attachments
         WHERE project_id = $1 AND task_id = $2 AND id = $3",
    )
    .bind(PROJECT_ID)
    .bind(task_id)
    .bind(attachment_id)
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert_eq!(
        (att_count, att_rev),
        (expected_count, expected_rev),
        "in-place snapshot updates must not duplicate attachment rows"
    );
}

async fn apply_urgent_label(
    fx: &ActivityFixture,
    link: &IntegrationLinkRecord,
    rec0: &ExternalItemRecord,
    initial: &ExternalItem,
    at: OffsetDateTime,
    snap0: &str,
) -> (ExternalItemRecord, ExternalItem) {
    let mut item_t1 = initial.clone();
    item_t1.updated_at = at;
    item_t1.observed_at = at;
    item_t1.labels = vec!["bug".into(), "triage".into(), "urgent".into()];
    let note1 = expect_posted(fx.run_item("GitHub", link, rec0, &item_t1, "lbl-1").await);
    assert!(!note1.truncated && note1.body.contains("Labels added: urgent"));
    let rec1 = note1.updated_items[0].clone();
    let snap1 = rec1.snapshot_attachment_id.clone().unwrap();
    assert_ne!(snap1, snap0);
    (rec1, item_t1)
}

async fn seed_pg_inline_snapshot(
    pg_store: &PgDetailsSnapshotStore,
    fx: &ActivityFixture,
    task_id: &str,
    external_item_id: &str,
    item: &ExternalItem,
) -> String {
    let (bytes, sha256) = serialize_snapshot_bounded(item).unwrap();
    let stored = pg_store
        .save_snapshot(SnapshotWriteRequest {
            project_id: PROJECT_ID.into(),
            task_id: task_id.into(),
            provider_id: item.provider_id.clone(),
            external_item_id: external_item_id.into(),
            external_key: item.external_key.clone(),
            filename: SNAPSHOT_FILENAME.into(),
            bytes,
            sha256,
            existing_attachment_id: None,
        })
        .await
        .unwrap();
    sqlx::query("UPDATE checklist.external_items SET snapshot_attachment_id = $2 WHERE id = $1")
        .bind(external_item_id)
        .bind(&stored.attachment_id)
        .execute(&fx.pool)
        .await
        .unwrap();
    stored.attachment_id
}

async fn run_pg_item(
    svc: &IntegrationActivityService<PgDetailsSnapshotStore>,
    link: &IntegrationLinkRecord,
    record: &ExternalItemRecord,
    fetched: &ExternalItem,
    run_id: &str,
) -> ActivityOutcome {
    svc.process_item(ProcessItemActivityRequest {
        provider_display_name: "GitHub".into(),
        link: link.clone(),
        record: record.clone(),
        fetched: fetched.clone(),
        prior_snapshot: None,
        check_run_id: Some(run_id.into()),
    })
    .await
    .unwrap()
}

fn expect_skipped_no_changes(outcome: ActivityOutcome) -> ExternalItemRecord {
    match outcome {
        ActivityOutcome::Skipped {
            reason: ActivitySkipReason::NoReportableChanges,
            updated_items,
        } => updated_items[0].clone(),
        other => panic!("expected Skipped(NoReportableChanges), got {other:?}"),
    }
}
