//! Disposable PostgreSQL 19 tests for atomic ticket + `external_items` intake,
//! 1:1 uniqueness, rollback atomicity, skipped upgrades, and regressions (`CL-744`).

use checklist_integration_core::{
    ActionAppliedVia, ActionReceiptState, ExternalActionKind, ExternalActionReceipt,
    ExternalItemCounts, ExternalVisibility, IntegrationReasonCode, IntegrationRefusalCode,
    NormalizedExternalState,
};
use checklist_store_integrations::{
    ExternalItemDisposition, ExternalItemIdentity, IntakeOutcome, LinkExistingTicketInput,
    RecordSkippedItemInput, UpdateItemObservationInput, deterministic_intake_command_id,
    import_item_in_tx,
};
use time::OffsetDateTime;

use super::fixture::{PgFixture, sample_connection_input, sample_intake_input, sample_link_input};

#[tokio::test]
async fn atomic_intake_idempotency_uniqueness_and_cl780_boundary() {
    let fx = PgFixture::open().await;
    let (_conn_id, link_id) = fx.seed_github_link("acme/intake-repo").await;
    let link = fx.store.get_link(&link_id).await.unwrap();
    assert!(link.epic_id.is_none());
    assert!(link.triage_id.is_none());

    let mut intake = sample_intake_input(&link.id, fx.identity.incarnation, "42");
    intake.extra_tag_ids = Vec::new();
    let first = fx.store.import_item_atomic(&intake).await.unwrap();
    let (cmd_id, task_id, epic_id, triage_id, item) = match first {
        IntakeOutcome::Created {
            command_id,
            task_id,
            epic_id,
            triage_id,
            item,
            ..
        } => (command_id, task_id, epic_id, triage_id, item),
        other => panic!("expected Created, got {other:?}"),
    };
    assert_imported_ticket_row(&fx, cmd_id, &task_id, &item).await;
    let second = fx.store.import_item_atomic(&intake).await.unwrap();
    assert!(matches!(second, IntakeOutcome::AlreadyImported(ref dup) if dup.id == item.id));
    assert_duplicate_manual_link_refused(&fx, &link.id, &task_id).await;
    assert_cl780_orchestrated_triage_bypass(&fx, &link.id, &epic_id, &triage_id).await;
    fx.teardown().await;
}

async fn assert_imported_ticket_row(
    fx: &PgFixture,
    cmd_id: uuid::Uuid,
    task_id: &str,
    item: &checklist_store_integrations::ExternalItemRecord,
) {
    let (readiness, origin): (String, Option<String>) = sqlx::query_as(
        "SELECT readiness, details->>'origin' FROM checklist.tickets
         WHERE project_id = 'proj-a' AND id = $1",
    )
    .bind(task_id)
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert_eq!(
        (
            cmd_id,
            item.disposition,
            fx.store
                .list_ticket_external_items("proj-a", task_id)
                .await
                .unwrap()
                .len(),
            fx.store
                .lookup_external_item(&item.identity)
                .await
                .unwrap()
                .is_some(),
            readiness.as_str(),
            origin.as_deref(),
        ),
        (
            deterministic_intake_command_id(fx.identity.incarnation, &item.identity),
            ExternalItemDisposition::Imported,
            1,
            true,
            "draft",
            Some("integration_import"),
        )
    );
}

async fn assert_duplicate_manual_link_refused(fx: &PgFixture, link_id: &str, task_id: &str) {
    let dup_link = fx
        .store
        .link_existing_ticket(&LinkExistingTicketInput {
            identity: ExternalItemIdentity {
                provider_id: "github".into(),
                host: "github.com".into(),
                external_scope: "acme/intake-repo".into(),
                external_id: "42".into(),
                regression_generation: 0,
            },
            external_key: "#42".into(),
            short_ref: "acme/intake-repo#42".into(),
            url: "https://github.com/acme/intake-repo/issues/42".into(),
            project_id: "proj-a".into(),
            link_id: Some(link_id.into()),
            task_id: task_id.into(),
            normalized_state: NormalizedExternalState::Open,
            state_label: "open".into(),
            visibility: ExternalVisibility::Private,
            counts: None,
            last_external_updated_at: None,
            observed_at: OffsetDateTime::now_utc(),
            content_sha256: [1u8; 32],
        })
        .await
        .unwrap_err();
    assert_eq!(
        dup_link.code(),
        IntegrationRefusalCode::IntegrationItemAlreadyLinked.as_str()
    );
}

async fn assert_cl780_orchestrated_triage_bypass(
    fx: &PgFixture,
    link_id: &str,
    epic_id: &str,
    triage_id: &str,
) {
    sqlx::query(
        "INSERT INTO checklist.sessions
             (id, revision, principal, provider, authorization_generation, state, details)
         VALUES ('sess-1', 1, 'agent:sess-1', 'codex', 1, 'active', '{}'::jsonb)",
    )
    .execute(&fx.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.triage_orchestrations
             (project_id, id, triage_id, revision, state, session_id, authorization_generation,
              started_at, ended_at, details)
         VALUES ('proj-a', 'orch-1', $1, 1, 'active', 'sess-1', 1, clock_timestamp(), NULL, '{}'::jsonb)",
    )
    .bind(triage_id)
    .execute(&fx.pool)
    .await
    .unwrap();
    let next = fx
        .store
        .import_item_atomic(&sample_intake_input(link_id, fx.identity.incarnation, "43"))
        .await
        .unwrap();
    let new_triage = match next {
        IntakeOutcome::Created {
            epic_id: got_epic,
            triage_id: got_triage,
            ..
        } => {
            assert_eq!(got_epic, epic_id);
            got_triage
        }
        other => panic!("expected Created, got {other:?}"),
    };
    assert_ne!(
        new_triage, triage_id,
        "intake must never add to an orchestrated Triage"
    );
}

#[tokio::test]
async fn atomic_intake_rollback_leaves_neither_ticket_nor_external_item() {
    let fx = PgFixture::open().await;
    let (_conn_id, link_id) = fx.seed_github_link("acme/rollback-repo").await;

    // 1. Simulated mid-transaction failure after import_item_in_tx rolls back BOTH rows.
    let mut tx = fx.pool.begin().await.unwrap();
    let input = sample_intake_input(&link_id, fx.identity.incarnation, "99");
    let res = import_item_in_tx(&mut tx, &input).await.unwrap();
    assert!(matches!(res.outcome, IntakeOutcome::Created { .. }));
    tx.rollback().await.unwrap();
    assert_eq!(count_proj_a_rows(&fx).await, (0, 0));

    // 2. Constraint failure during atomic intake (non-existent related_task_id) also rolls back both.
    let mut failing = sample_intake_input(&link_id, fx.identity.incarnation, "100");
    failing.related_task_ids = vec!["nonexistent-task-id".into()];
    assert!(fx.store.import_item_atomic(&failing).await.is_err());
    assert_eq!(count_proj_a_rows(&fx).await, (0, 0));
    fx.teardown().await;
}

async fn count_proj_a_rows(fx: &PgFixture) -> (i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM checklist.tickets WHERE project_id = 'proj-a'),
                (SELECT count(*) FROM checklist.external_items WHERE project_id = 'proj-a')",
    )
    .fetch_one(&fx.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn skipped_reopen_observation_unlink_and_sentry_regression() {
    let fx = PgFixture::open().await;
    let conn = fx
        .store
        .create_connection(&sample_connection_input("sentry", "sentry.io"))
        .await
        .unwrap();
    let mut link_in = sample_link_input(&conn.id, "proj-a", "acme/web", None);
    link_in.provider_id = "sentry".into();
    link_in.host = "sentry.io".into();
    let link = fx.store.create_link(&link_in).await.unwrap();

    record_and_verify_skipped_rules(&fx, &link.id).await;
    assert_observation_unlink_and_regression(&fx, &conn.id, &link.id).await;
    fx.teardown().await;
}

async fn record_and_verify_skipped_rules(fx: &PgFixture, link_id: &str) {
    let mk = |ext_id: &str, disp: ExternalItemDisposition| RecordSkippedItemInput {
        identity: ExternalItemIdentity {
            provider_id: "sentry".into(),
            host: "sentry.io".into(),
            external_scope: "acme/web".into(),
            external_id: ext_id.into(),
            regression_generation: 0,
        },
        external_key: format!("WEB-{ext_id}"),
        short_ref: format!("sentry:WEB-{ext_id}"),
        url: format!("https://sentry.io/issues/{ext_id}"),
        project_id: "proj-a".into(),
        link_id: Some(link_id.into()),
        disposition: disp,
        normalized_state: NormalizedExternalState::Resolved,
        state_label: "resolved".into(),
        visibility: ExternalVisibility::Private,
        counts: None,
        last_external_updated_at: None,
        observed_at: OffsetDateTime::now_utc(),
        content_sha256: [2u8; 32],
    };
    fx.store
        .record_skipped_item(&mk("200", ExternalItemDisposition::SkippedOnlyNew))
        .await
        .unwrap();
    let only_new = fx
        .store
        .import_item_atomic(&sample_intake_input(
            link_id,
            fx.identity.incarnation,
            "200",
        ))
        .await
        .unwrap();
    assert!(matches!(only_new, IntakeOutcome::AlreadySkipped(_)));

    fx.store
        .record_skipped_item(&mk("201", ExternalItemDisposition::SkippedClosed))
        .await
        .unwrap();
    let upgraded = fx
        .store
        .import_item_atomic(&sample_intake_input(
            link_id,
            fx.identity.incarnation,
            "201",
        ))
        .await
        .unwrap();
    assert!(matches!(
        upgraded,
        IntakeOutcome::Created { ref item, .. }
            if item.disposition == ExternalItemDisposition::Imported
    ));
}

async fn assert_observation_unlink_and_regression(fx: &PgFixture, conn_id: &str, link_id: &str) {
    let (task_id, item_id) = fx.import_created(link_id, "300").await;
    let observed = fx
        .store
        .update_item_observation(&UpdateItemObservationInput {
            id: item_id.clone(),
            normalized_state: NormalizedExternalState::Open,
            state_label: "unresolved".into(),
            visibility: ExternalVisibility::Private,
            counts: Some(ExternalItemCounts {
                events: Some(12),
                users: Some(4),
                comments: None,
                reactions: None,
                last_seen_at: None,
            }),
            last_external_updated_at: Some(OffsetDateTime::now_utc()),
            observed_at: OffsetDateTime::now_utc(),
            content_sha256: [9u8; 32],
            latest_activity_summary: Some("4 users affected".into()),
            last_error_code: Some(IntegrationReasonCode::RateLimited),
        })
        .await
        .unwrap();
    assert_eq!(observed.counts.as_ref().and_then(|c| c.events), Some(12));
    resolve_and_verify_regression(fx, conn_id, link_id, &task_id, &item_id).await;
}

async fn resolve_and_verify_regression(
    fx: &PgFixture,
    conn_id: &str,
    link_id: &str,
    task_id: &str,
    item_id: &str,
) {
    let action = fx
        .enqueue_done_action(
            (conn_id, link_id),
            (task_id, item_id),
            ExternalActionKind::Resolve,
            "resolve-300",
        )
        .await;
    assert_eq!(
        fx.store
            .lease_due_actions("worker-1", 60, 10)
            .await
            .unwrap()
            .len(),
        1
    );
    fx.store
        .record_action_receipt(
            &action.id,
            "worker-1",
            &ExternalActionReceipt {
                state: ActionReceiptState::Applied,
                applied_via: Some(ActionAppliedVia::Executed),
                text: "Resolved in Sentry".into(),
                at: OffsetDateTime::now_utc(),
                external_action_id: None,
                reason_code: None,
            },
        )
        .await
        .unwrap();

    let mut reg = sample_intake_input(link_id, fx.identity.incarnation, "300");
    reg.regression_of_resolved = true;
    let gen1_item = match fx.store.import_item_atomic(&reg).await.unwrap() {
        IntakeOutcome::Created { item, .. } => item,
        other => panic!("expected generation 1 Created, got {other:?}"),
    };
    let unlinked = fx
        .store
        .unlink_external_item("proj-a", &gen1_item.id)
        .await
        .unwrap();
    assert_eq!(
        (
            gen1_item.identity.regression_generation,
            unlinked.disposition,
            unlinked.task_id
        ),
        (1, ExternalItemDisposition::Unlinked, None)
    );
}
