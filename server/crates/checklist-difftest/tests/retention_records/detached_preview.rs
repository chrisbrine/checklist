use super::*;
use checklist_store_retention::retention_records as retention;

struct UnrelatedTransaction<'a>(&'a sqlx::PgPool);

impl Authorize for UnrelatedTransaction<'_> {
    async fn authorize(
        &self,
        db: &mut PgConnection,
        caller: Caller<'_>,
        scope: Scope<'_>,
        access: Access<'_>,
    ) -> Result<(), Error> {
        Runner.authorize(db, caller, scope, access).await?;
        // Advance the PostgreSQL snapshot without changing any Checklist rows.
        sqlx::query("SELECT pg_current_xact_id()")
            .execute(self.0)
            .await?;
        Ok(())
    }
}

pub(super) async fn large_detached_preview_only_keeps_its_exact_targets() {
    let holds = vec![
        json!({
            "previous_preview_id": "unrelated-token-longer",
            "reasons": ["x".repeat(280)]
        });
        6_500
    ];
    // The escape straddles a payload-part boundary.
    let token_position = 256 * 1024 - 4;
    let prefix = r#"{"pad":""#;
    let before_escape = r#"","referenced-"#;
    let padding = "z".repeat(token_position - prefix.len() - before_escape.len());
    let text = format!(
        r#"{prefix}{padding}{before_escape}\u0074oken":{} }}"#,
        json!({"holds": holds})
    );
    assert_eq!(
        &text.as_bytes()[token_position..token_position + 6],
        br"\u0074"
    );
    assert!((2_000_000..4 * 1024 * 1024).contains(&text.len()));
    purge_with_detached_preview(&text).await;
}

pub(super) async fn oversized_detached_preview_validates_surrogate_pairs() {
    let (_serial, f, service) = regression_fixture().await;
    ticket(&f, "regression-purge", 1, "open", true, 0).await;
    ticket(&f, "preview-source-ticket", 2, "open", false, 0).await;
    note(&f, "referenced-note", "regression-purge").await;
    insert_other_preview(&f, json!({}), None).await;

    let padding = "x".repeat(2_100_000);
    for (suffix, valid) in [
        (r"\uD83D\uDE00tail", true),
        (r"\uD83D", false),
        (r"\uDE00", false),
    ] {
        let text = format!(r#"{{"note_id":"referenced-note","pad":"{padding}{suffix}"}}"#);
        let body = payload(&f, &text).await;
        sqlx::query(
            "UPDATE checklist.cleanup_previews SET payload_id=$1 WHERE id='source-preview'",
        )
        .bind(body)
        .execute(&f.pool)
        .await
        .unwrap();
        let preview = purge_preview(&f, &service).await;
        if valid {
            assert_eq!(success(preview)["impact"]["shared_record_count"], 1);
        } else {
            assert_eq!(failure(preview), "PURGE_LIMIT", "{suffix}");
        }
    }
}

pub(super) async fn nested_detached_preview_only_keeps_its_exact_targets() {
    let text = format!(
        r#"{}{{"referenced-\u0074oken":true}}{}"#,
        "[".repeat(8192),
        "]".repeat(8192),
    );
    purge_with_detached_preview(&text).await;
}

async fn purge_with_detached_preview(text: &str) {
    let (_serial, f, service) = regression_fixture().await;
    ticket(&f, "regression-purge", 1, "open", true, 0).await;
    ticket(&f, "preview-source-ticket", 2, "open", false, 0).await;
    ticket(&f, "unrelated-ticket", 3, "open", true, 0).await;
    note(&f, "unrelated-note", "unrelated-ticket").await;
    let unrelated_args = json!({"task_id":"unrelated-ticket","expected_revision":1});
    let body = payload(&f, text).await;
    sqlx::query(
        "INSERT INTO checklist.cleanup_previews (project_id,id,preview_id,task_id,revision,task_revision,
           settings_revision,plan_fingerprint,created_at,historical,details,payload_id)
         SELECT $1,v.id,v.preview_id,v.task,1,1,1,'fixture',clock_timestamp(),true,'{}',v.payload_id
         FROM (VALUES
           ('referenced-preview','referenced-token','regression-purge',NULL::uuid),
           ('unrelated-preview','unrelated-token','unrelated-ticket',NULL),
           ('source-preview','source-token','preview-source-ticket',$2)
         ) v(id,preview_id,task,payload_id)",
    )
    .bind(PROJECT)
    .bind(body)
    .execute(&f.pool)
    .await
    .unwrap();

    assert_only_referenced_preview_survives(&f, &service, unrelated_args).await;
}

pub(super) async fn purge_succeeds_with_no_cleanup_previews() {
    let (_serial, f, service) = regression_fixture().await;
    ticket(&f, "regression-purge", 1, "open", true, 0).await;
    note(&f, "exclusive-note", "regression-purge").await;
    let preview = success(purge_preview(&f, &service).await);
    assert_eq!(preview["impact"]["record_counts"], json!({"note":1}));
    let applied = success(confirm_purge(&f, &service, &preview).await);
    assert_eq!(applied["counts"]["removed_records"], 1);
    assert_eq!(applied["task"]["purged"], true);
    assert!(
        scalar(
            &f,
            "SELECT NOT EXISTS(SELECT FROM checklist.messages WHERE id='exclusive-note')"
        )
        .await
    );
}

pub(super) async fn automatic_purge_retires_unreferenced_stale_and_historical_previews() {
    let (_serial, f, _) = regression_fixture().await;
    ticket(&f, "aged-ticket", 1, "done", false, 5).await;
    let mut tx = f.pool.begin().await.unwrap();
    retention::save_closed_policy(
        &mut tx,
        PROJECT,
        ClosedPolicy {
            closed_days: 3,
            closed_purge_enabled: true,
            done_evidence_enabled: false,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.cleanup_previews(project_id,id,preview_id,task_id,revision,task_revision,
             settings_revision,plan_fingerprint,created_at,expires_at,historical,details)
         VALUES ($1,'old-preview','old-preview','aged-ticket',1,1,1,'fixture',
             clock_timestamp()-interval '2 days',clock_timestamp()-interval '1 day',false,'{}'),
                ($1,'historical-preview','historical-preview','aged-ticket',1,1,1,'fixture',
             clock_timestamp()-interval '2 days',clock_timestamp()-interval '1 day',true,'{}')",
    )
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();

    store::closed_turn(&f.store, PROJECT, "aged-ticket")
        .await
        .unwrap();
    assert!(
        scalar(
            &f,
            "SELECT purged FROM checklist.tickets WHERE id='aged-ticket'"
        )
        .await
    );
    assert!(
        scalar(
            &f,
            "SELECT count(*)=0 FROM checklist.cleanup_previews WHERE task_id='aged-ticket'"
        )
        .await
    );
}

pub(super) async fn automatic_purge_keeps_only_referenced_owned_records() {
    let (_serial, f, service) = regression_fixture().await;
    ticket(&f, "aged-ticket", 1, "done", false, 5).await;
    ticket(&f, "preview-source-ticket", 2, "open", false, 0).await;
    note(&f, "retained-note", "aged-ticket").await;
    note(&f, "removed-note", "aged-ticket").await;
    sqlx::query("UPDATE checklist.messages SET created_at=clock_timestamp()-interval '5 days'")
        .execute(&f.pool)
        .await
        .unwrap();
    insert_other_preview(&f, json!({"note_id":"retained-note"}), None).await;
    let mut tx = f.pool.begin().await.unwrap();
    retention::save_closed_policy(
        &mut tx,
        PROJECT,
        ClosedPolicy {
            closed_days: 3,
            closed_purge_enabled: true,
            done_evidence_enabled: false,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    assert_automatic_purge_keeps_shared_note(&f).await;
    assert_purge_receipt(&f, &service).await;
}

async fn assert_only_referenced_preview_survives(
    f: &Fixture,
    service: &Retention,
    unrelated_args: Value,
) {
    let relevant = success(purge_preview(f, service).await);
    assert_eq!(relevant["impact"]["shared_record_count"], 1);
    assert_eq!(
        success(confirm_purge(f, service, &relevant).await)["counts"]["removed_records"],
        0
    );
    let finish_policy = UnrelatedTransaction(&f.pool);
    let unrelated = success(
        command_with_finish_policy(
            f,
            service,
            Method::PurgePreview,
            unrelated_args,
            &finish_policy,
        )
        .await,
    );
    assert_eq!(
        unrelated["impact"]["record_counts"],
        json!({"note":1,"cleanup_preview":1})
    );
    let applied = success(
        command_with_finish_policy(
            f,
            service,
            Method::Purge,
            json!({"task_id":"unrelated-ticket","expected_revision":1,"preview_digest":unrelated["digest"]}),
            &finish_policy,
        )
        .await,
    );
    assert_eq!(applied["counts"]["removed_records"], 2);
    assert!(
        scalar(
            f,
            "SELECT (SELECT count(*)=2 FROM checklist.cleanup_previews)
                AND EXISTS(SELECT FROM checklist.cleanup_previews WHERE id='referenced-preview')
                AND NOT EXISTS(SELECT FROM checklist.messages WHERE id='unrelated-note')
                AND (SELECT purged FROM checklist.tickets WHERE id='unrelated-ticket')"
        )
        .await
    );
}

async fn assert_purge_receipt(f: &Fixture, service: &Retention) {
    let list = api::read(
        service,
        &f.owner.access_token,
        PROJECT,
        Method::CleanupReceipts,
        &json!({}),
    )
    .await
    .unwrap();
    assert_eq!(list["maintenance"]["planning"]["state"], "admitted");
    assert_eq!(list["maintenance"]["planning"]["admitted_count"], 1);
    let receipt = api::read(
        service,
        &f.owner.access_token,
        PROJECT,
        Method::CleanupReceipts,
        &json!({"receipt_id":list["first_pass_receipt_id"]}),
    )
    .await
    .unwrap();
    assert_eq!(receipt["items"][0]["action"], "purge");
}

async fn assert_automatic_purge_keeps_shared_note(f: &Fixture) {
    let outcome = store::closed_turn(&f.store, PROJECT, "aged-ticket")
        .await
        .unwrap();
    assert_eq!(outcome["counts"]["removed_records"], 1);
    assert_eq!(outcome["counts"]["retained_shared_records"], 1);
    assert!(
        scalar(
            f,
            "SELECT (SELECT purged FROM checklist.tickets WHERE id='aged-ticket')
                AND EXISTS(SELECT FROM checklist.messages WHERE id='retained-note')
                AND NOT EXISTS(SELECT FROM checklist.messages WHERE id='removed-note')"
        )
        .await
    );
}
