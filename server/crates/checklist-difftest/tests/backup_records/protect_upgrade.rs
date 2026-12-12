use super::*;
use checklist_server::base::protect_upgrade_backup_for_fixture;
use sqlx::{AssertSqlSafe, postgres::PgPoolOptions};

async fn installation_ids(f: &Fixture) -> (Uuid, Uuid) {
    sqlx::query_as("SELECT server_id, incarnation FROM checklist.installation WHERE singleton")
        .fetch_one(&f.pool)
        .await
        .unwrap()
}

async fn event_and_command_counts(f: &Fixture) -> (i64, i64) {
    let events: i64 =
        sqlx::query_scalar("SELECT event_head FROM checklist.installation WHERE singleton")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let commands: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.commands")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    (events, commands)
}

async fn bind_capture_incarnation(f: &Fixture, backup_id: &str, incarnation: Uuid) {
    sqlx::query(
        "UPDATE checklist.backup_capture_barriers
         SET capture_metadata = jsonb_build_object('incarnation', $2::text)
         WHERE backup_id = $1",
    )
    .bind(backup_id)
    .bind(incarnation.to_string())
    .execute(&f.pool)
    .await
    .unwrap();
}

async fn set_protection(f: &Fixture, backup_id: &str, value: &str) {
    sqlx::query("UPDATE checklist.backup_generations SET upgrade_protection = $2 WHERE id = $1")
        .bind(backup_id)
        .bind(value)
        .execute(&f.pool)
        .await
        .unwrap();
}

async fn assert_refused(f: &Fixture, server_id: Uuid, incarnation: Uuid, backup_id: &str) {
    assert!(
        protect_upgrade_backup_for_fixture(&f.pool, server_id, incarnation, backup_id)
            .await
            .is_err()
    );
}

async fn check_initial_and_idempotent(
    f: &Fixture,
    server_id: Uuid,
    incarnation: Uuid,
    backup_id: &str,
) -> i64 {
    let before = event_and_command_counts(f).await;
    let first = protect_upgrade_backup_for_fixture(&f.pool, server_id, incarnation, backup_id)
        .await
        .unwrap();
    assert_eq!(first["backup_id"], backup_id);
    assert_eq!(first["upgrade_protection"], "prepared");
    assert_eq!(event_and_command_counts(f).await, before);
    let repeat = protect_upgrade_backup_for_fixture(&f.pool, server_id, incarnation, backup_id)
        .await
        .unwrap();
    assert_eq!(repeat, first);
    assert!(kept(&preview(f).await, backup_id, "protected_upgrade"));
    first["revision"].as_i64().unwrap()
}

async fn check_historical_and_current(
    f: &Fixture,
    server_id: Uuid,
    incarnation: Uuid,
    backup_id: &str,
    first_rev: i64,
) {
    set_protection(f, backup_id, "historical").await;
    let promoted = protect_upgrade_backup_for_fixture(&f.pool, server_id, incarnation, backup_id)
        .await
        .unwrap();
    assert_eq!(promoted["upgrade_protection"], "prepared");
    assert_eq!(promoted["revision"].as_i64().unwrap(), first_rev + 1);

    set_protection(f, backup_id, "current").await;
    let kept_current =
        protect_upgrade_backup_for_fixture(&f.pool, server_id, incarnation, backup_id)
            .await
            .unwrap();
    assert_eq!(kept_current["upgrade_protection"], "current");
    assert_eq!(kept_current["revision"].as_i64().unwrap(), first_rev + 1);
}

async fn check_identity_and_capturing_refusals(
    f: &Fixture,
    service: &BackupRecords,
    server_id: Uuid,
    incarnation: Uuid,
    backup_id: &str,
) {
    for (srv, inc, id) in [
        (Uuid::new_v4(), incarnation, backup_id.to_owned()),
        (server_id, Uuid::new_v4(), backup_id.to_owned()),
        (server_id, incarnation, Uuid::nil().to_string()),
        (server_id, incarnation, backup_id.to_uppercase()),
        (server_id, incarnation, Uuid::new_v4().to_string()),
    ] {
        assert_refused(f, srv, inc, &id).await;
    }
    let capturing_id = stage_backup(f, service, 0).await.operation.to_string();
    bind_capture_incarnation(f, &capturing_id, incarnation).await;
    assert_refused(f, server_id, incarnation, &capturing_id).await;
}

async fn check_metadata_and_manifest_refusals(
    f: &Fixture,
    server_id: Uuid,
    incarnation: Uuid,
    backup_id: &str,
) {
    bind_capture_incarnation(f, backup_id, Uuid::new_v4()).await;
    assert_refused(f, server_id, incarnation, backup_id).await;
    sqlx::query(
        "UPDATE checklist.backup_capture_barriers SET capture_metadata = NULL WHERE backup_id = $1",
    )
    .bind(backup_id)
    .execute(&f.pool)
    .await
    .unwrap();
    assert_refused(f, server_id, incarnation, backup_id).await;
    bind_capture_incarnation(f, backup_id, incarnation).await;
    sqlx::query(
        "UPDATE checklist.objects m SET state = 'missing'
         FROM checklist.backup_generations g WHERE g.id = $1 AND m.id = g.manifest_object",
    )
    .bind(backup_id)
    .execute(&f.pool)
    .await
    .unwrap();
    assert_refused(f, server_id, incarnation, backup_id).await;
}

pub(crate) async fn operator_protect_upgrade_marks_verified_backup_and_refuses_invalid() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let service = BackupRecords::new(f.store.clone(), f.service.clone());
    let (backup_id, _) = backup(&f, &service, 0).await;
    let (server_id, incarnation) = installation_ids(&f).await;

    assert_refused(&f, server_id, incarnation, &backup_id).await;
    bind_capture_incarnation(&f, &backup_id, incarnation).await;
    let first_rev = check_initial_and_idempotent(&f, server_id, incarnation, &backup_id).await;
    check_historical_and_current(&f, server_id, incarnation, &backup_id, first_rev).await;
    check_identity_and_capturing_refusals(&f, &service, server_id, incarnation, &backup_id).await;
    check_metadata_and_manifest_refusals(&f, server_id, incarnation, &backup_id).await;
}

async fn least_privilege_api_pool(f: &Fixture) -> (String, sqlx::PgPool) {
    let suffix = Uuid::new_v4().simple().to_string();
    let role = format!("cl_api_protect_{}", &suffix[..12]);
    let password = format!("pw_{suffix}");
    let grants = format!(
        "CREATE ROLE {role} LOGIN PASSWORD '{password}';
         GRANT USAGE ON SCHEMA checklist TO {role};
         GRANT SELECT ON checklist.installation, checklist.promotion_boundary, checklist.events_default,
                         checklist.epic_reference_fence, checklist.backup_capture_barriers,
                         checklist.objects, checklist.backup_generations TO {role};
         GRANT UPDATE ON checklist.epic_reference_fence TO {role};
         GRANT UPDATE (revision, details, pinned, upgrade_protection) ON checklist.backup_generations TO {role};
         GRANT EXECUTE ON FUNCTION checklist.lock_backup_records() TO {role};
         GRANT EXECUTE ON FUNCTION checklist.lock_epic_references() TO {role};"
    );
    sqlx::raw_sql(AssertSqlSafe(grants))
        .execute(&f.pool)
        .await
        .unwrap();
    let options = (*f.pool.connect_options())
        .clone()
        .username(&role)
        .password(&password);
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await
        .unwrap();
    (role, pool)
}

async fn drop_test_role(pool: &sqlx::PgPool, role: &str) {
    let sql = format!(
        "REASSIGN OWNED BY {role} TO CURRENT_USER; DROP OWNED BY {role}; DROP ROLE {role};"
    );
    let _ = sqlx::raw_sql(AssertSqlSafe(sql)).execute(pool).await;
}

async fn wait_for_role_backup_lock(f: &Fixture, role: &str) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT FROM pg_locks l
                 JOIN pg_stat_activity a ON a.pid = l.pid
                 WHERE a.usename = $1 AND l.locktype = 'advisory' AND NOT l.granted
             )",
        )
        .bind(role)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        if waiting {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "protect_upgrade must wait at the backup advisory lock"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

async fn run_gated_publish(
    store: std::sync::Arc<checklist_store_runtime::Store>,
    cap: Capture,
    entered_tx: oneshot::Sender<()>,
    release_rx: oneshot::Receiver<()>,
) {
    store
        .finish_operation(
            (owner(), Scope::Installation),
            &cap.run,
            &cap.lease,
            &Runner,
            async move |db| {
                records::lock(db).await?;
                let _ = entered_tx.send(());
                release_rx.await.unwrap();
                record_service::publish_verified_backup(db, cap.operation, cap.verified).await
            },
        )
        .await
        .unwrap();
}

pub(crate) async fn operator_protect_upgrade_serializes_with_publication_under_api_role() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let service = BackupRecords::new(f.store.clone(), f.service.clone());
    let (existing_id, _) = backup(&f, &service, 0).await;
    let (server_id, incarnation) = installation_ids(&f).await;
    bind_capture_incarnation(&f, &existing_id, incarnation).await;

    let (role, api_pool) = least_privilege_api_pool(&f).await;
    let cap = stage_backup(&f, &service, 0).await;
    let (entered_tx, entered_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();

    let protect_task = tokio::spawn({
        let (pool, id) = (api_pool.clone(), existing_id.clone());
        async move {
            entered_rx.await.unwrap();
            protect_upgrade_backup_for_fixture(&pool, server_id, incarnation, &id)
                .await
                .unwrap()
        }
    });
    let publish_task = tokio::spawn(run_gated_publish(
        f.store.clone(),
        cap,
        entered_tx,
        release_rx,
    ));

    wait_for_role_backup_lock(&f, &role).await;
    release_tx.send(()).unwrap();
    let (protect_res, publish_res) = timeout(std::time::Duration::from_secs(15), async {
        tokio::join!(protect_task, publish_task)
    })
    .await
    .unwrap();
    let receipt = protect_res.unwrap();
    publish_res.unwrap();
    assert_eq!(receipt["backup_id"], existing_id);
    assert_eq!(receipt["upgrade_protection"], "prepared");
    api_pool.close().await;
    drop_test_role(&f.pool, &role).await;
}
