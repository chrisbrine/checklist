use super::*;

pub(super) async fn purge_keeps_previews_referenced_by_another_tickets_preview() {
    purge_keeps_cleanup_previews(PROJECT).await;
}

pub(super) async fn purge_keeps_previews_referenced_by_another_project() {
    purge_keeps_cleanup_previews(OTHER_PROJECT).await;
}

async fn purge_keeps_cleanup_previews(source_project: &str) {
    let (_serial, f, service) = regression_fixture().await;
    ticket(&f, "regression-purge", 1, "open", true, 0).await;
    ticket(&f, "preview-source-ticket", 2, "open", false, 0).await;
    note(&f, "exclusive-note", "regression-purge").await;
    if source_project == OTHER_PROJECT {
        sqlx::query(
            "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness)
             VALUES ($1,'preview-source-ticket','RT-2',1,'epic','open','Foreign source','ready')",
        )
        .bind(source_project)
        .execute(&f.pool)
        .await
        .unwrap();
    }
    let signed_preview = success(purge_preview(&f, &service).await);
    seed_cleanup_preview_references(&f, source_project).await;
    assert_eq!(
        failure(confirm_purge(&f, &service, &signed_preview).await),
        "PURGE_PREVIEW_STALE"
    );
    assert_shared_preview_plan(&f, &service).await;
    assert_only_referenced_preview_tokens_kept(&f, source_project).await;
}

pub(super) async fn purge_preserves_another_tickets_inline_note_reference() {
    purge_preserves_note_reference(false).await;
}

pub(super) async fn purge_preserves_another_tickets_detached_note_reference() {
    purge_preserves_note_reference(true).await;
}

async fn purge_preserves_note_reference(detached: bool) {
    let (_serial, f, service) = regression_fixture().await;
    ticket(&f, "regression-purge", 1, "open", true, 0).await;
    ticket(&f, "preview-source-ticket", 2, "open", false, 0).await;
    note(&f, "referenced-note", "regression-purge").await;
    let signed_preview = success(purge_preview(&f, &service).await);
    assert_eq!(signed_preview["impact"]["record_counts"], json!({"note":1}));

    let reference = json!({"note_id":"referenced-note"});
    let (details, body) = if detached {
        (json!({}), Some(payload(&f, &reference.to_string()).await))
    } else {
        (reference, None)
    };
    insert_other_preview(&f, details, body).await;

    assert_eq!(
        failure(confirm_purge(&f, &service, &signed_preview).await),
        "PURGE_PREVIEW_STALE"
    );
    assert_shared_note_survives_purge(&f, &service).await;
}

pub(super) async fn a_preview_writer_that_wins_the_corpus_fence_invalidates_confirmation() {
    let (_serial, f, service) = regression_fixture().await;
    ticket(&f, "regression-purge", 1, "open", true, 0).await;
    note(&f, "racing-note", "regression-purge").await;
    foreign_preview_ticket(&f).await;
    let reviewed = success(purge_preview(&f, &service).await);
    let body = payload(&f, r#"{"note_id":"racing-note"}"#).await;
    let mut writer = f.pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *writer)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.cleanup_previews(project_id,id,preview_id,task_id,revision,task_revision,
             settings_revision,plan_fingerprint,created_at,historical,details,payload_id)
         VALUES ($1,'racing-preview','racing-preview','preview-source-ticket',1,1,1,'fixture',
             clock_timestamp(),true,'{}',$2)",
    ).bind(OTHER_PROJECT).bind(body).execute(&mut *writer).await.unwrap();

    let (confirmation, ()) = tokio::join!(confirm_purge(&f, &service, &reviewed), async {
        wait_for_blocked_query(&f, &[pid], &["%epic_reference_fence%FOR UPDATE%"], None).await;
        writer.commit().await.unwrap();
    });
    assert_eq!(failure(confirmation), "PURGE_PREVIEW_STALE");
    assert_racing_note_survives_purge(&f, &service).await;
}

pub(super) async fn insert_other_preview(f: &Fixture, details: Value, payload: Option<Uuid>) {
    sqlx::query(
        "INSERT INTO checklist.cleanup_previews (project_id,id,preview_id,task_id,revision,
            task_revision,settings_revision,plan_fingerprint,created_at,historical,details,payload_id)
         VALUES ($1,'source-preview','source-token','preview-source-ticket',1,1,1,'fixture',
            clock_timestamp(),true,$2,$3)",
    )
    .bind(PROJECT)
    .bind(details)
    .bind(payload)
    .execute(&f.pool)
    .await
    .unwrap();
}

pub(super) async fn foreign_preview_ticket(f: &Fixture) {
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness)
         VALUES ($1,'preview-source-ticket','RT-2',1,'epic','open','Foreign source','ready')",
    ).bind(OTHER_PROJECT).execute(&f.pool).await.unwrap();
}

pub(super) async fn routine_expiry_keeps_previews_named_by_a_foreign_retained_body() {
    let (_serial, f, _) = regression_fixture().await;
    ticket(&f, "regression-purge", 1, "open", true, 0).await;
    foreign_preview_ticket(&f).await;
    let body = payload(&f, r#"{"previous_preview_id":"shared-token"}"#).await;
    sqlx::query(
        "INSERT INTO checklist.cleanup_previews(project_id,id,preview_id,task_id,revision,task_revision,
            settings_revision,plan_fingerprint,created_at,historical,details,payload_id)
         SELECT project,id,alias,task,1,1,1,'fixture',clock_timestamp()-age*interval '1 hour',
            historical,'{}',payload
         FROM (VALUES
            ($1,'old-private','old-private','regression-purge',25,false,NULL::uuid),
            ($1,'old-shared','shared-token','regression-purge',25,false,NULL),
            ($1,'old-from-job','job-token','regression-purge',25,false,NULL),
            ($1,'old-history','old-history','regression-purge',25,true,NULL),
            ($1,'current','current','regression-purge',23,false,NULL),
            ($2,'foreign-preview','foreign-preview','preview-source-ticket',40,true,$3)
         ) v(project,id,alias,task,age,historical,payload)",
    ).bind(PROJECT).bind(OTHER_PROJECT).bind(body).execute(&f.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.storage_jobs(id,project_id,revision,kind,state,details)
         VALUES ('independent-job',$1,1,'attachment_import','completed',
                 '{\"previous_preview_id\":\"job-token\"}')",
    )
    .bind(OTHER_PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
    assert_shared_preview_survives_expiry(&f).await;
}

pub(super) async fn retained_preview_protects_an_archive_page_job_and_item_dependency() {
    let (_serial, f, service) = regression_fixture().await;
    ticket(&f, "regression-purge", 1, "open", true, 0).await;
    ticket(&f, "preview-source-ticket", 2, "open", false, 0).await;
    note(&f, "descriptor-note", "regression-purge").await;
    note(&f, "private-note", "regression-purge").await;
    sqlx::raw_sql(
        "INSERT INTO checklist.storage_jobs(id,project_id,task_id,revision,kind,state)
         VALUES ('page-job','project-identity','regression-purge',1,'archive_cleanup','completed');
         INSERT INTO checklist.storage_job_descriptor_pages(project_id,job_id,page_id,page_generation,first_item,item_count)
         VALUES ('project-identity','page-job','named-page','fixture-generation',0,1);
         INSERT INTO checklist.storage_job_items(job_id,section,ordinal,descriptor)
         VALUES ('page-job','objects',0,'{\"note_id\":\"descriptor-note\"}');",
    ).execute(&f.pool).await.unwrap();
    insert_other_preview(&f, json!({"page":"named-page"}), None).await;
    let preview = success(purge_preview(&f, &service).await);
    assert_eq!(preview["impact"]["record_counts"], json!({"note":1}));
    assert_eq!(preview["impact"]["shared_record_count"], 3);
    let applied = success(confirm_purge(&f, &service, &preview).await);
    assert_eq!(applied["counts"]["retained_shared_records"], 3);
    assert!(scalar(&f, "SELECT EXISTS(SELECT FROM checklist.storage_job_descriptor_pages WHERE page_id='named-page')
             AND EXISTS(SELECT FROM checklist.storage_job_items WHERE job_id='page-job')
             AND EXISTS(SELECT FROM checklist.messages WHERE id='descriptor-note')
             AND NOT EXISTS(SELECT FROM checklist.messages WHERE id='private-note')").await);
}

async fn seed_cleanup_preview_references(f: &Fixture, source_project: &str) {
    let body = payload(
        f,
        r#"{"previous_preview_id":"detached-token","note_id":"shared-note"}"#,
    )
    .await;
    note(f, "shared-note", "regression-purge").await;
    sqlx::query(
        "INSERT INTO checklist.cleanup_previews(project_id,id,preview_id,task_id,revision,task_revision,
          settings_revision,plan_fingerprint,created_at,expires_at,historical,details,payload_id)
         SELECT v.project,v.id,v.preview_id,v.task,1,1,1,'fixture',clock_timestamp(),
           clock_timestamp()+interval '24 hours',true,v.details,v.payload_id
         FROM (VALUES
           ($1,'inline-preview','inline-token','regression-purge','{}'::jsonb,NULL::uuid),
           ($1,'detached-preview','detached-token','regression-purge','{}',NULL),
           ($1,'unreferenced-preview','unreferenced-token','regression-purge','{}',NULL),
           ($2,'source-preview','source-token','preview-source-ticket',
             '{\"previous_preview_id\":\"inline-preview\"}',$3),
           ($2,'detached-preview','duplicate-token','preview-source-ticket','{}',NULL)
         ) v(project,id,preview_id,task,details,payload_id)
         WHERE v.preview_id<>'duplicate-token' OR $1<>$2",
    )
    .bind(PROJECT)
    .bind(source_project)
    .bind(body)
    .execute(&f.pool)
    .await
    .unwrap();
}

async fn assert_shared_note_survives_purge(f: &Fixture, service: &Retention) {
    let revised = success(purge_preview(f, service).await);
    assert_eq!(revised["impact"]["record_counts"], json!({}));
    assert_eq!(revised["impact"]["shared_record_count"], 1);
    let applied = success(confirm_purge(f, service, &revised).await);
    assert_eq!(applied["counts"]["removed_records"], 0);
    assert_eq!(applied["counts"]["retained_shared_records"], 1);
    assert!(
        scalar(
            f,
            "SELECT EXISTS(SELECT FROM checklist.messages WHERE id='referenced-note')
                AND EXISTS(SELECT FROM checklist.cleanup_previews WHERE id='source-preview')
                AND (SELECT purged FROM checklist.tickets WHERE id='regression-purge')"
        )
        .await
    );
}

async fn assert_racing_note_survives_purge(f: &Fixture, service: &Retention) {
    let current = success(purge_preview(f, service).await);
    assert_eq!(current["impact"]["shared_record_count"], 1);
    assert_eq!(
        success(confirm_purge(f, service, &current).await)["counts"]["removed_records"],
        0
    );
    assert!(
        scalar(
            f,
            "SELECT EXISTS(SELECT FROM checklist.messages WHERE id='racing-note')"
        )
        .await
    );
}

async fn assert_shared_preview_survives_expiry(f: &Fixture) {
    let mut barrier = f.pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM checklist.epic_reference_fence WHERE singleton FOR SHARE",
    )
    .fetch_one(&mut *barrier)
    .await
    .unwrap();
    let (retired, ()) = tokio::join!(
        store::retire_cleanup_previews(&f.store, PROJECT, None),
        async {
            wait_for_blocked_query(f, &[pid], &["%epic_reference_fence%FOR UPDATE%"], None).await;
            // Advance the cluster's snapshot without changing any Checklist rows.
            sqlx::query("SELECT pg_current_xact_id()")
                .execute(&f.pool)
                .await
                .unwrap();
            barrier.commit().await.unwrap();
        }
    );
    assert_eq!(retired.unwrap(), (1, Some("old-shared".into())));
    let kept: Vec<String> =
        sqlx::query_scalar("SELECT id::text FROM checklist.cleanup_previews ORDER BY id")
            .fetch_all(&f.pool)
            .await
            .unwrap();
    assert_eq!(
        kept,
        [
            "current",
            "foreign-preview",
            "old-from-job",
            "old-history",
            "old-shared"
        ]
    );
}

async fn assert_shared_preview_plan(f: &Fixture, service: &Retention) {
    let current = success(purge_preview(f, service).await);
    assert_eq!(
        current["impact"]["record_counts"],
        json!({"cleanup_preview":1,"note":1})
    );
    assert_eq!(current["impact"]["shared_record_count"], 3);
    let applied = success(confirm_purge(f, service, &current).await);
    assert_eq!(
        applied["counts"]["removed_records"],
        current["impact"]["removed_record_count"]
    );
    assert_eq!(
        applied["counts"]["retained_shared_records"],
        current["impact"]["shared_record_count"]
    );
}

async fn assert_only_referenced_preview_tokens_kept(f: &Fixture, source_project: &str) {
    assert!(
        scalar(
            f,
            "SELECT NOT EXISTS(SELECT FROM checklist.messages WHERE id='exclusive-note')
                AND EXISTS(SELECT FROM checklist.messages WHERE id='shared-note')
                AND (SELECT purged FROM checklist.tickets
                         WHERE project_id='project-identity' AND id='regression-purge')"
        )
        .await
    );
    let kept: Vec<String> = sqlx::query_scalar(
        "SELECT preview_id::text FROM checklist.cleanup_previews ORDER BY preview_id",
    )
    .fetch_all(&f.pool)
    .await
    .unwrap();
    let mut expected = vec!["detached-token", "inline-token", "source-token"];
    if source_project == OTHER_PROJECT {
        expected.insert(1, "duplicate-token");
    }
    assert_eq!(kept, expected);
}
