use super::*;

pub(super) async fn retained_preview_protects_an_attachment_through_a_large_detached_manifest() {
    let (_serial, f, service) = regression_fixture().await;
    let (foreign, prefix, text) = seed_large_detached_manifests(&f).await;
    assert_manifest_references_survive_purge(&f, &service).await;
    assert_unrelated_note_is_purged(&f, &service).await;
    assert_manifest_protects_expired_preview(&f).await;
    assert_manifest_blocks_archive_cleanup(&f, &service, prefix).await;
    assert_corrupt_manifest_refuses_expiry(&f, foreign, prefix, &text).await;
}

pub(super) async fn purge_and_routine_expiry_reclaim_only_unowned_preview_payloads() {
    let (_serial, f, service) = regression_fixture().await;
    let (ids, shared, non_preview) = seed_owned_preview_payloads(&f).await;
    let reviewed = success(purge_preview(&f, &service).await);
    assert_eq!(
        reviewed["impact"]["record_counts"],
        json!({"cleanup_preview":3,"manifest":1})
    );
    let applied = success(confirm_purge(&f, &service, &reviewed).await);
    assert_eq!(applied["counts"]["removed_records"], 4);
    assert_eq!(
        store::retire_cleanup_previews(&f.store, PROJECT, None)
            .await
            .unwrap(),
        (3, Some("expiry-shared".into()))
    );

    assert_only_shared_payloads_survive(&f, ids, shared, non_preview).await;
}

pub(super) async fn retention_migration_keeps_preview_with_retired_event_token() {
    let (_serial, f, _) = regression_fixture().await;
    let database = format!("retention_upgrade_{}", Uuid::new_v4().simple());
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {database}")))
        .execute(&f.pool)
        .await
        .unwrap();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(
            f.pool
                .connect_options()
                .as_ref()
                .clone()
                .database(&database),
        )
        .await
        .unwrap();
    let mut migrator = sqlx::migrate!("../checklist-store-core/migrations");
    migrator.dangerous_set_table_name("public._sqlx_migrations");
    let mut connection = pool.acquire().await.unwrap();
    migrator
        .run_direct(Some(30809), &mut *connection, false)
        .await
        .unwrap();
    seed_retired_preview(&mut connection).await;
    // Migrate through 070257 (last pre-Phase-C migration; 070258 requires an L0 retirement receipt
    // on populated stores, tested in reference_layout::gates).
    migrator
        .run_direct(Some(70257), &mut *connection, false)
        .await
        .unwrap();
    drop(connection);
    let preserved: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM checklist.cleanup_previews p JOIN checklist.payloads b ON b.id=p.payload_id
                   JOIN checklist.payload_parts part ON part.payload_id=b.id
                   WHERE p.id='history-preview' AND historical AND details->>'event_id'='retired-event-token'
                     AND sha256(part.data)=b.sha256)
            AND EXISTS (SELECT FROM checklist.retired_epic_targets WHERE target='retired-event-token')
            AND EXISTS (SELECT FROM public._sqlx_migrations WHERE version=30810 AND success)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(preserved);
    let rejected = sqlx::query(
        "INSERT INTO checklist.workflow_records(id,project_id,family,revision,details)
         VALUES ('new-reference','history-project','checkpoint',1,'{\"event_id\":\"retired-event-token\"}')",
    )
    .execute(&pool)
    .await
    .unwrap_err();
    assert_eq!(
        rejected.as_database_error().unwrap().code().as_deref(),
        Some("23503")
    );
    pool.close().await;
}

async fn assert_manifest_references_survive_purge(f: &Fixture, service: &Retention) {
    let reviewed = success(purge_preview(f, service).await);
    assert_eq!(reviewed["impact"]["shared_record_count"], 3);
    let applied = success(confirm_purge(f, service, &reviewed).await);
    assert_eq!(applied["counts"]["retained_shared_records"], 3);
    assert_eq!(applied["counts"]["removed_records"], 0);
    assert!(
        scalar(
            f,
            "SELECT (SELECT count(*)=2 FROM checklist.attachments WHERE task_id='regression-purge')
                    AND EXISTS(SELECT FROM checklist.manifests WHERE id='large-manifest')"
        )
        .await
    );
}

async fn assert_unrelated_note_is_purged(f: &Fixture, service: &Retention) {
    let unrelated = success(
        command(
            f,
            service,
            Method::PurgePreview,
            json!({"task_id":"unrelated-ticket","expected_revision":1}),
        )
        .await,
    );
    assert_eq!(unrelated["impact"]["record_counts"], json!({"note":1}));
    let applied = success(command(f, service, Method::Purge,
        json!({"task_id":"unrelated-ticket","expected_revision":1,"preview_digest":unrelated["digest"]})).await);
    assert_eq!(applied["counts"]["removed_records"], 1);
}

async fn assert_manifest_protects_expired_preview(f: &Fixture) {
    sqlx::query(
        "INSERT INTO checklist.cleanup_previews(project_id,id,preview_id,task_id,revision,task_revision,
            settings_revision,plan_fingerprint,created_at,historical,details)
         VALUES ($1,'expired-preview','expired-token','preview-source-ticket',1,1,1,'fixture',
                 clock_timestamp()-interval '25 hours',false,'{}'),
                ($1,'large-manifest-expired-preview','large-manifest-expired-token','preview-source-ticket',1,1,1,'fixture',
                 clock_timestamp()-interval '25 hours',false,'{}')",
    )
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        store::retire_cleanup_previews(&f.store, PROJECT, None)
            .await
            .unwrap(),
        (1, Some("large-manifest-expired-preview".into()))
    );
    assert!(scalar(f, "SELECT EXISTS(SELECT FROM checklist.cleanup_previews WHERE id='large-manifest-expired-preview')").await);
}

async fn assert_manifest_blocks_archive_cleanup(f: &Fixture, service: &Retention, prefix: &str) {
    archive_original(f, service).await;
    let archive = archive_preview(f, service).await;
    assert_eq!(archive["attachment_ids"], json!(["live-managed-original"]));
    let suffix = r#"","attachment_id":"live-managed-original"}"#;
    let with_archive_ref = format!(
        "{prefix}{}{suffix}",
        "x".repeat(2_100_000 - prefix.len() - suffix.len())
    );
    let with_archive_ref = payload(f, &with_archive_ref).await;
    sqlx::query("UPDATE checklist.manifests SET payload_id=$1 WHERE id='large-manifest'")
        .bind(with_archive_ref)
        .execute(&f.pool)
        .await
        .unwrap();
    let archive = archive_preview(f, service).await;
    assert_eq!(archive["attachment_ids"], json!([]));
    assert_eq!(archive["held_bytes"], 8);
}

async fn assert_corrupt_manifest_refuses_expiry(
    f: &Fixture,
    foreign: Uuid,
    prefix: &str,
    text: &str,
) {
    // An in-limit body whose checksum or JSON cannot be proved still refuses.
    sqlx::query(
        "UPDATE checklist.payload_parts SET data=set_byte(data,$2,121)
                 WHERE payload_id=$1 AND ordinal=0",
    )
    .bind(foreign)
    .bind(prefix.len() as i32)
    .execute(&f.pool)
    .await
    .unwrap();
    assert!(matches!(
        store::retire_cleanup_previews(&f.store, PROJECT, None).await,
        Err(Error::Conflict)
    ));
    sqlx::query(
        "UPDATE checklist.payload_parts SET data=set_byte(set_byte(data,$2,120),0,91)
                 WHERE payload_id=$1 AND ordinal=0",
    )
    .bind(foreign)
    .bind(prefix.len() as i32)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE checklist.payloads SET sha256=sha256($2) WHERE id=$1")
        .bind(foreign)
        .bind([b"[", &text.as_bytes()[1..]].concat())
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(matches!(
        store::retire_cleanup_previews(&f.store, PROJECT, None).await,
        Err(Error::Conflict)
    ));
}

async fn assert_only_shared_payloads_survive(
    f: &Fixture,
    ids: [Uuid; 5],
    shared: Uuid,
    non_preview: Uuid,
) {
    let surviving: Vec<(Uuid, bool)> = sqlx::query_as(
        "SELECT p.id,EXISTS(SELECT FROM checklist.payload_parts part
            WHERE part.payload_id=p.id AND sha256(part.data)=p.sha256)
         FROM checklist.payloads p WHERE p.id=ANY($1) ORDER BY array_position($1,p.id)",
    )
    .bind(&ids[..])
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(surviving, [(shared, true), (non_preview, true)]);
    let part_ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT payload_id FROM checklist.payload_parts WHERE payload_id=ANY($1)
         ORDER BY array_position($1,payload_id),ordinal",
    )
    .bind(&ids[..])
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(part_ids, [shared, non_preview]);
    assert!(
        scalar(
            f,
            "SELECT array_agg(id::text ORDER BY id)=ARRAY['retained-preview']
                         FROM checklist.cleanup_previews"
        )
        .await
    );
}

async fn seed_retired_preview(connection: &mut PgConnection) {
    sqlx::raw_sql(
        "INSERT INTO checklist.projects
           (id,revision,name,key_prefix,agent_rule_changes,policy_revision,taxonomy_revision,settings_revision,
            context_revision,closed_days,next_ticket_number,next_epic_number,next_triage_number)
           VALUES ('history-project',1,'Synthetic history','HST','owner_only',1,1,1,1,30,1,1,1);
         INSERT INTO checklist.statuses (project_id,id,name,category,revision,sort_order)
           VALUES ('history-project','open','Open','queued',1,1);
         INSERT INTO checklist.epics (project_id,id,key,revision,name)
           VALUES ('history-project','history-epic','HST-E1',1,'Synthetic epic');
         INSERT INTO checklist.tickets (project_id,id,key,revision,epic_id,status_id,title,readiness)
           VALUES ('history-project','history-ticket','HST-1',1,'history-epic','open','Synthetic ticket','ready');
         INSERT INTO checklist.retired_epic_targets (target) VALUES ('retired-event-token');
         WITH body AS (
            SELECT convert_to('{\"token\":\"retired-event-token\",\"deep\":' || repeat('[',128)
                || '0' || repeat(']',128) || '}', 'UTF8') AS data
         ), metadata AS (
            INSERT INTO checklist.payloads(id,bytes,sha256,part_count)
            SELECT '152882ca-9148-4cc7-bf32-009facc9d6a7',octet_length(data),sha256(data),1 FROM body RETURNING id
         )
         INSERT INTO checklist.payload_parts(payload_id,ordinal,data) SELECT id,0,data FROM metadata,body;
         INSERT INTO checklist.cleanup_previews
           (project_id,id,preview_id,task_id,revision,task_revision,settings_revision,
            plan_fingerprint,created_at,historical,details,payload_id)
           VALUES ('history-project','history-preview','history-token','history-ticket',1,1,1,
                   'fixture',clock_timestamp(),true,'{\"event_id\":\"retired-event-token\"}',
                   '152882ca-9148-4cc7-bf32-009facc9d6a7');",
    )
    .execute(connection)
    .await
    .unwrap();
}

async fn seed_large_detached_manifests(f: &Fixture) -> (Uuid, &'static str, String) {
    ticket(f, "regression-purge", 1, "open", true, 0).await;
    ticket(f, "preview-source-ticket", 2, "open", false, 0).await;
    ticket(f, "unrelated-ticket", 4, "open", true, 0).await;
    foreign_preview_ticket(f).await;
    note(f, "unrelated-note", "unrelated-ticket").await;
    sqlx::query(
        "INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability,created_at)
         VALUES ($1,'manifest-attachment',1,'regression-purge','Fixture','reference','available',clock_timestamp()),
                ($1,'foreign-manifest-attachment',1,'regression-purge','Fixture','reference','available',clock_timestamp())",
    )
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();

    let prefix = r#"{"pad":""#;
    let suffix = r#"","attachment_id":"manifest-\u0061ttachment"}"#;
    let text = format!(
        "{prefix}{}{suffix}",
        "x".repeat(2_100_000 - prefix.len() - suffix.len())
    );
    assert_eq!(text.len(), 2_100_000);
    let relevant = payload(f, &text).await;
    let suffix = r#"","attachment_id":"foreign-manifest-attachment","previous_preview_id":"large-manifest-expired-token","note_id":"unrelated-note-longer"}"#;
    // The two bytes of é straddle the first boundary. Matches are at the end.
    let first = "x".repeat(256 * 1024 - prefix.len() - 1);
    let last = "x".repeat(16 * 1024 * 1024 - prefix.len() - first.len() - "é".len() - suffix.len());
    let text = format!("{prefix}{first}é{last}{suffix}");
    assert_eq!(text.len(), 16 * 1024 * 1024);
    let foreign = payload(f, &text).await;
    sqlx::query(
        "INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at,payload_id)
         VALUES ($1,'large-manifest',1,'regression-purge',sha256('fixture'),1,clock_timestamp(),$3),
                ($2,'foreign-large-manifest',1,'preview-source-ticket',sha256('foreign'),1,clock_timestamp(),$4)",
    )
    .bind(PROJECT)
    .bind(OTHER_PROJECT)
    .bind(relevant)
    .bind(foreign)
    .execute(&f.pool)
    .await
    .unwrap();

    insert_other_preview(f, json!({"manifest_id":"large-manifest"}), None).await;
    (foreign, prefix, text)
}

async fn seed_owned_preview_payloads(f: &Fixture) -> ([Uuid; 5], Uuid, Uuid) {
    ticket(f, "regression-purge", 1, "open", true, 0).await;
    ticket(f, "preview-source-ticket", 2, "open", false, 0).await;
    foreign_preview_ticket(f).await;
    let exclusive_purge = payload(f, r#"{"private":"purge"}"#).await;
    let exclusive_expiry = payload(f, r#"{"private":"expiry"}"#).await;
    let co_deleted = payload(f, r#"{"private":"preview and manifest"}"#).await;
    let shared = payload(f, r#"{"shared":"preview"}"#).await;
    let non_preview = payload(f, r#"{"shared":"manifest"}"#).await;
    sqlx::query(
        "INSERT INTO checklist.cleanup_previews(project_id,id,preview_id,task_id,revision,task_revision,
            settings_revision,plan_fingerprint,created_at,historical,details,payload_id)
         SELECT project,id,id,task,1,1,1,'fixture',clock_timestamp()-interval '25 hours',
            historical,'{}',payload
         FROM (VALUES
            ($1,'purge-exclusive','regression-purge',true,$3::uuid),
            ($1,'purge-shared','regression-purge',true,$5),
            ($1,'purge-also-manifest','regression-purge',true,$7),
            ($1,'expiry-exclusive','preview-source-ticket',false,$4),
            ($1,'expiry-shared','preview-source-ticket',false,$5),
            ($1,'expiry-manifest','preview-source-ticket',false,$6),
            ($2,'retained-preview','preview-source-ticket',true,$5)
         ) v(project,id,task,historical,payload)",
    ).bind(PROJECT).bind(OTHER_PROJECT).bind(exclusive_purge).bind(exclusive_expiry)
     .bind(shared).bind(non_preview).bind(co_deleted).execute(&f.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at,payload_id)
         VALUES ($1,'retained-manifest',1,'preview-source-ticket',sha256('fixture'),1,clock_timestamp(),$2),
                ($3,'co-deleted-manifest',1,'regression-purge',sha256('fixture'),1,clock_timestamp(),$4)",
    ).bind(OTHER_PROJECT).bind(non_preview).bind(PROJECT).bind(co_deleted).execute(&f.pool).await.unwrap();
    (
        [
            exclusive_purge,
            exclusive_expiry,
            co_deleted,
            shared,
            non_preview,
        ],
        shared,
        non_preview,
    )
}
