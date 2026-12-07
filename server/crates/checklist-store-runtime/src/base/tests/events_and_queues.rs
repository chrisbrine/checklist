use super::promotion::RollbackDecision;
use super::promotion::fence_for_rollback;
use super::*;
use crate::events::{EventMonth, RetirementApproval, Wake, WakeListener};
use crate::queues::{Job, WorkerLane, enqueue_job};
use checklist_store_activity_service::events::{Position, bootstrap_events, read_events};
use std::time::Duration;
use time::{Month, OffsetDateTime};

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn rollback_stays_fenced_for_a_legacy_quarantined_delivery() {
    let fixture = Fixture::open(identity(), &fresh_key(), InitialMode::Importing).await;
    sqlx::query("INSERT INTO checklist.deliveries
        (project_id,id,revision,message_id,recipient_session_id,recipient_generation,state,created_at,external_outcome)
        VALUES('test-project','legacy-delivery',1,'legacy-message','legacy-session',1,
               'quarantined',clock_timestamp(),'unknown')")
        .execute(&fixture.pool).await.unwrap();
    let cutover = fixture.stage().await;
    fixture.store.promote(cutover).await.unwrap();
    let native_attempts: i64 =
        sqlx::query_scalar("SELECT count(*) FROM checklist.delivery_effect_attempts")
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(native_attempts, 0);
    assert_eq!(
        fence_for_rollback(&fixture.store.primary, cutover)
            .await
            .unwrap(),
        RollbackDecision::KeepBothFenced
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn committed_events_wake_once_and_nonprefix_retirement_resets_the_window() {
    let fixture = Fixture::open(identity(), &fresh_key(), InitialMode::Importing).await;
    let store = &fixture.store;
    let january = EventMonth::new(2020, Month::January).unwrap();
    let february = EventMonth::new(2020, Month::February).unwrap();
    let cutover = prepare_historical_events(&fixture, january, february).await;
    let mut listener = WakeListener::connect(&fixture.url).await.unwrap();
    let before = assert_event_bootstrap(store).await;
    let admit = store.mint_command(caller(1), &Policy).await.unwrap();
    let id = admit.command_id.to_string();
    let ids = [Uuid::new_v4(), Uuid::new_v4()];
    store
        .submit(&command(&id, Some(&admit), METHOD), &Policy, async |db| {
            let mut work = apply(db).await?;
            work.events
                .extend(ids.map(|id| event(id, json!({"synthetic":"payload"}))));
            work.wake_jobs = true;
            Ok(work)
        })
        .await
        .unwrap();
    assert_event_wakes(&mut listener).await;
    let page = read_events(
        &store.primary,
        caller(1),
        PROJECT_SCOPE,
        before,
        &Policy,
        |change| change.visibility == "project",
    )
    .await
    .unwrap();
    assert_eq!(page.next.sequence, 5);
    assert!(page.caught_up);
    assert_eq!(
        page.changes
            .iter()
            .map(|change| change.event_id.clone())
            .collect::<Vec<_>>(),
        ids.map(|id| id.to_string())
    );
    assert_failed_duplicate_event(&fixture, ids, &mut listener).await;

    assert_nonprefix_retirement(
        &fixture,
        january,
        february,
        page.next,
        cutover,
        &mut listener,
    )
    .await;
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn retirement_waits_for_an_event_writer_and_rechecks_coverage() {
    let fixture = Fixture::ordinary().await;
    let backup = Uuid::new_v4();
    let identity = fixture.store.identity();
    seed_retirement_backup(&fixture.pool, backup).await;
    approve_retirement(&fixture.pool, identity, backup).await;
    sqlx::query("SELECT checklist.maintain_event_partition(DATE '2020-01-01', true)")
        .execute(&fixture.pool)
        .await
        .unwrap();
    let metrics = checklist_store_core::PoolBeginMetrics::default();
    let mut writer = checklist_store_core::begin_shared(&fixture.pool, false, &metrics)
        .await
        .unwrap();
    append_late_event(&mut writer).await;

    let mut caller = fixture.pool.acquire().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *caller)
        .await
        .unwrap();
    let retire = sqlx::query(
        "SELECT checklist.maintain_event_partition(DATE '2020-01-01', false, $1, $2, $3, 5)",
    )
    .bind(identity.server_id)
    .bind(identity.incarnation)
    .bind(backup)
    .execute(&mut *caller);
    tokio::pin!(retire);
    assert!(
        tokio::time::timeout(Duration::from_millis(250), &mut retire)
            .await
            .is_err()
    );
    let waits: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM pg_locks WHERE pid=$1 AND locktype='advisory' AND NOT granted)",
    )
    .bind(pid)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert!(waits, "the direct call should wait for the admission fence");
    writer.commit().await.unwrap();
    let failure = retire.await.unwrap_err();
    let refusal = failure.as_database_error().unwrap();
    assert_eq!(refusal.code().as_deref(), Some("CL001"));
    assert!(refusal.message().contains("does not cover every event"));
    let preserved: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM checklist.events_2020_01 WHERE seq=6)
            AND EXISTS (SELECT FROM checklist.installation WHERE event_floor=0 AND event_window_epoch=0)",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert!(preserved);
}

async fn append_late_event(writer: &mut PgConnection) {
    sqlx::raw_sql(
        "INSERT INTO checklist.event_ids VALUES ('late',6,'2020-01-05T00:00:00Z');
         INSERT INTO checklist.events (seq,occurred_at,id,project_id,actor,kind,visibility,payload)
            SELECT seq,occurred_at,id,'test-project','legacy-actor','legacy','project','{}'
            FROM checklist.event_ids WHERE id='late';
         UPDATE checklist.installation SET event_head=6;",
    )
    .execute(writer)
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn external_admission_checks_live_lease_and_quarantines_a_lost_reply() {
    let fixture = Fixture::open(identity(), &fresh_key(), InitialMode::Importing).await;
    let cutover = prepare_delivery_fixture(&fixture).await;
    let machine = Caller::Issuer {
        principal: "machine-principal",
        id: "fixture-machine",
        kind: IssuerKind::Machine,
        generation: 1,
        authority_epoch: 1,
    };
    queue_delivery(&fixture).await;
    let lane = WorkerLane {
        kind: "delivery",
        machine_id: Some("fixture-machine"),
        owner: Uuid::new_v4(),
    };
    let live = reclaim_delivery_lease(&fixture, &lane, machine).await;
    assert_machine_delivery_authorization(&fixture, machine, &live).await;
    assert_recipient_delivery_authorization(&fixture, machine, &live).await;
    assert_lost_delivery_reply(&fixture, machine, &live, &lane, cutover).await;
}

async fn prepare_historical_events(
    fixture: &Fixture,
    january: EventMonth,
    february: EventMonth,
) -> CutoverProof {
    let store = &fixture.store;
    store.prepare_historical_month(january).await.unwrap();
    store.prepare_historical_month(february).await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO checklist.event_ids VALUES
            ('legacy-a',1,'2020-01-05T00:00:00Z'),('legacy-b',2,'2020-02-05T00:00:00Z'),
            ('legacy-c',3,'2020-01-06T00:00:00Z');
         INSERT INTO checklist.events (seq,occurred_at,id,project_id,actor,kind,visibility,payload)
            SELECT seq,occurred_at,id,'test-project','legacy-actor','legacy','project','{}'
            FROM checklist.event_ids;
         UPDATE checklist.installation SET event_head = 3;",
    )
    .execute(&fixture.pool)
    .await
    .unwrap();
    let cutover = fixture.stage().await;
    store.promote(cutover).await.unwrap();
    cutover
}

async fn assert_event_bootstrap(store: &Store) -> Position {
    let (before, snapshot_value) = bootstrap_events(
        &store.primary,
        caller(1),
        PROJECT_SCOPE,
        &Policy,
        async |db| {
            let current: i64 = sqlx::query_scalar("SELECT applied FROM public.fixture_updates")
                .fetch_one(db)
                .await?;
            Ok(current)
        },
    )
    .await
    .unwrap();
    assert_cursor_reset(store, Scope::Installation, before).await;
    assert_eq!(snapshot_value, 0);
    assert_eq!(before.sequence, 3);
    before
}

async fn assert_cursor_reset(store: &Store, scope: Scope<'_>, position: Position) {
    error(
        read_events(&store.primary, caller(1), scope, position, &Policy, |_| {
            true
        })
        .await,
        "CURSOR_RESET",
    );
}

async fn assert_event_wakes(listener: &mut WakeListener) {
    for expected in [Wake::Changes, Wake::Jobs] {
        assert_wake(listener, expected).await;
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.next())
            .await
            .is_err()
    );
}

async fn assert_wake(listener: &mut WakeListener, expected: Wake) {
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), listener.next())
            .await
            .unwrap()
            .unwrap(),
        expected
    );
}

async fn assert_failed_duplicate_event(
    fixture: &Fixture,
    ids: [Uuid; 2],
    listener: &mut WakeListener,
) {
    let store = &fixture.store;
    let rejected = store.mint_command(caller(1), &Policy).await.unwrap();
    let rejected_id = rejected.command_id.to_string();
    let failure = store
        .submit(
            &command(&rejected_id, Some(&rejected), METHOD),
            &Policy,
            async |db| {
                let mut work = apply(db).await?;
                work.events.push(event(ids[0], json!({})));
                Ok(work)
            },
        )
        .await;
    assert!(matches!(failure, Err(Error::Database(_))));
    assert_eq!(fixture.applied().await, 1);
    let (after_failure, ()) = bootstrap_events(
        &store.primary,
        caller(1),
        PROJECT_SCOPE,
        &Policy,
        async |_| Ok(()),
    )
    .await
    .unwrap();
    assert_eq!(after_failure.sequence, 5);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.next())
            .await
            .is_err()
    );
}

async fn assert_nonprefix_retirement(
    fixture: &Fixture,
    january: EventMonth,
    february: EventMonth,
    next: Position,
    cutover: CutoverProof,
    listener: &mut WakeListener,
) {
    let store = &fixture.store;
    let backup = Uuid::new_v4();
    let mut approval = RetirementApproval {
        identity: store.identity(),
        month: january,
        verified_backup: backup,
        covered_head: 5,
    };
    error(
        store.retire_event_month(&approval).await,
        "RETENTION_UNPROVED",
    );
    seed_retirement_backup(&fixture.pool, backup).await;
    let today = OffsetDateTime::now_utc().date();
    approval.month = EventMonth::new(today.year(), today.month()).unwrap();
    error(
        store.retire_event_month(&approval).await,
        "RETENTION_UNPROVED",
    );
    approve_retirement(&fixture.pool, store.identity(), backup).await;
    approval.month = january;
    store.retire_event_month(&approval).await.unwrap();
    assert_wake(listener, Wake::Changes).await;
    assert_cursor_reset(store, PROJECT_SCOPE, next).await;
    assert_stream_fence(&fixture.pool, (1, 1)).await;
    approval.month = february;
    store.retire_event_month(&approval).await.unwrap();
    assert_stream_fence(&fixture.pool, (2, 1)).await;
    let reservations: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM checklist.event_ids WHERE seq <= 3")
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(reservations, 3);
    assert_eq!(
        fence_for_rollback(&store.primary, cutover).await.unwrap(),
        RollbackDecision::KeepBothFenced
    );
}

async fn assert_stream_fence(pool: &PgPool, expected: (i64, i64)) {
    let actual: (i64, i64) =
        sqlx::query_as("SELECT event_floor,event_window_epoch FROM checklist.installation")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(actual, expected);
}

async fn approve_retirement(pool: &PgPool, identity: Identity, backup: Uuid) {
    sqlx::query(
        "INSERT INTO checklist.event_partition_retirement_approvals
            (month_start,server_id,incarnation,backup_id,covered_head)
         VALUES ('2020-01-01',$1,$2,$3,5), ('2020-02-01',$1,$2,$3,5)",
    )
    .bind(identity.server_id)
    .bind(identity.incarnation)
    .bind(backup.to_string())
    .execute(pool)
    .await
    .unwrap();
}

async fn seed_retirement_backup(pool: &PgPool, backup: Uuid) {
    sqlx::query(
        "WITH manifest AS (
             INSERT INTO checklist.objects
                 (id,object_series_id,kind,revision,object_version,bucket,bucket_role,object_key,
                  display_name,size,sha256,state,created_at,updated_at)
             VALUES ($1,$1,'backup_manifest',1,1,'checklist-recovery','operator_recovery',$2,
                     'Synthetic manifest',64,decode(repeat('00',32),'hex'),'available',now(),now())
             RETURNING id,sha256
         )
         INSERT INTO checklist.backup_generations
             (id,revision,state,created_at,completed_at,verified_at,applied_event_head,manifest_object,manifest_sha256)
         SELECT $1::text,1,'complete',now(),now(),now(),5,id,sha256 FROM manifest",
    )
    .bind(backup)
    .bind(format!("system/backups/{backup}/manifest/{backup}"))
    .execute(pool)
    .await
    .unwrap();
}

async fn prepare_delivery_fixture(fixture: &Fixture) -> CutoverProof {
    let store = &fixture.store;
    let cutover = fixture.stage().await;
    store.promote(cutover).await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO checklist.issuer_bindings (id,principal,kind,generation,created_at)
             VALUES ('fixture-machine','machine-principal','machine',1,clock_timestamp()),
                    ('recipient-session','recipient-principal','agent_session',1,clock_timestamp());
         INSERT INTO checklist.workspace_grants
             (id,project_id,machine_id,revision,root_ref,root_fingerprint,binding_scope,permission)
             VALUES ('fixture-workspace','test-project','fixture-machine',1,'fixture-root',
                     decode(repeat('00',32),'hex'),'fixture-scope','write');
         INSERT INTO checklist.project_grants (project_id,issuer_id,generation,workspace_id,capabilities)
             VALUES ('test-project','fixture-machine',1,NULL,'[\"session_inbox\"]'),
                    ('test-project','recipient-session',1,'fixture-workspace','[\"session_inbox\"]');
         INSERT INTO checklist.sessions (id,revision,principal,machine_id,provider,authorization_generation,state)
             VALUES ('recipient-session',1,'recipient-principal','fixture-machine','codex',1,'active');
         INSERT INTO checklist.session_projects
             (project_id,session_id,workspace_id,generation,status,inbox_ordinal)
             VALUES ('test-project','recipient-session','fixture-workspace',1,'active',0);
         INSERT INTO checklist.identity_broker_sessions
             (session_id,machine_generation,workspace_id,workspace_revision,machine_grant_generation,attestation)
             VALUES ('recipient-session',1,'fixture-workspace',1,1,'{\"roles\":[\"worker\"],\"capabilities\":[\"session_inbox\"]}');
         INSERT INTO checklist.identity_workspace_capabilities (workspace_id,capabilities)
             VALUES ('fixture-workspace','[\"session_inbox\"]');
         INSERT INTO checklist.deliveries
             (project_id,id,revision,message_id,recipient_session_id,recipient_generation,state,created_at,
              external_outcome,details)
             VALUES ('test-project','fixture-delivery',1,'fixture-message','recipient-session',1,'queued',
                     clock_timestamp(),'never_dispatched',
                     '{\"recipient_grant\":{\"project_grant_generation\":1,\"designation\":null}}');",
    ).execute(&fixture.pool).await.unwrap();
    cutover
}

async fn queue_delivery(fixture: &Fixture) {
    let mut transaction = fixture.pool.begin().await.unwrap();
    enqueue_job(
        &mut transaction,
        &Job {
            kind: "delivery",
            dedupe_key: "fixture-dedupe",
            project_id: Some(PROJECT),
            machine_id: Some("fixture-machine"),
            target_id: "fixture-delivery",
            target_generation: Some(1),
        },
    )
    .await
    .unwrap();
    transaction.commit().await.unwrap();
}

async fn reclaim_delivery_lease(
    fixture: &Fixture,
    lane: &WorkerLane<'_>,
    machine: Caller<'_>,
) -> crate::queues::Lease {
    let store = &fixture.store;
    let mut old = store.claim_jobs(lane, 1).await.unwrap().pop().unwrap();
    store.renew_job(&mut old).await.unwrap();
    sqlx::query(
        "UPDATE checklist.worker_jobs SET lease_until = clock_timestamp() WHERE kind = 'delivery'",
    )
    .execute(&fixture.pool)
    .await
    .unwrap();
    let live = store
        .claim_jobs(
            &WorkerLane {
                owner: Uuid::new_v4(),
                ..*lane
            },
            1,
        )
        .await
        .unwrap()
        .pop()
        .unwrap();
    error(
        store
            .admission
            .admit_delivery(machine, PROJECT_SCOPE, &old, &Policy)
            .await,
        "LEASE_LOST",
    );
    live
}

async fn assert_machine_delivery_authorization(
    fixture: &Fixture,
    machine: Caller<'_>,
    live: &crate::queues::Lease,
) {
    let store = &fixture.store;
    sqlx::query("UPDATE checklist.sessions SET authorization_generation = 2")
        .execute(&fixture.pool)
        .await
        .unwrap();
    error(
        store
            .admission
            .admit_delivery(machine, PROJECT_SCOPE, live, &Policy)
            .await,
        "LEASE_LOST",
    );
    sqlx::query("UPDATE checklist.sessions SET authorization_generation = 1")
        .execute(&fixture.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE checklist.project_grants SET revoked_at = clock_timestamp() WHERE issuer_id = 'fixture-machine'")
        .execute(&fixture.pool).await.unwrap();
    error(
        store
            .admission
            .admit_delivery(machine, PROJECT_SCOPE, live, &Policy)
            .await,
        "FORBIDDEN",
    );
    sqlx::query(
        "UPDATE checklist.project_grants SET revoked_at = NULL WHERE issuer_id = 'fixture-machine'",
    )
    .execute(&fixture.pool)
    .await
    .unwrap();
}

async fn assert_recipient_delivery_authorization(
    fixture: &Fixture,
    machine: Caller<'_>,
    live: &crate::queues::Lease,
) {
    let store = &fixture.store;
    sqlx::query(
        "UPDATE checklist.project_grants SET revoked_at = clock_timestamp()
         WHERE issuer_id = 'recipient-session'",
    )
    .execute(&fixture.pool)
    .await
    .unwrap();
    error(
        store
            .admission
            .admit_delivery(machine, PROJECT_SCOPE, live, &Policy)
            .await,
        "LEASE_LOST",
    );
    sqlx::query(
        "UPDATE checklist.project_grants SET generation = 2, revoked_at = NULL
         WHERE issuer_id = 'recipient-session'",
    )
    .execute(&fixture.pool)
    .await
    .unwrap();
    error(
        store
            .admission
            .admit_delivery(machine, PROJECT_SCOPE, live, &Policy)
            .await,
        "LEASE_LOST",
    );
    sqlx::query(
        "UPDATE checklist.sessions SET state = 'disconnected' WHERE id = 'recipient-session'",
    )
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.deliveries SET details = jsonb_set(details,
         '{recipient_grant,project_grant_generation}', '2')",
    )
    .execute(&fixture.pool)
    .await
    .unwrap();
    error(
        store
            .admission
            .admit_delivery(machine, PROJECT_SCOPE, live, &Policy)
            .await,
        "LEASE_LOST",
    );
    sqlx::query("UPDATE checklist.sessions SET state = 'active' WHERE id = 'recipient-session'")
        .execute(&fixture.pool)
        .await
        .unwrap();
}

async fn assert_lost_delivery_reply(
    fixture: &Fixture,
    machine: Caller<'_>,
    live: &crate::queues::Lease,
    lane: &WorkerLane<'_>,
    cutover: CutoverProof,
) {
    let store = &fixture.store;
    let permit = store
        .admission
        .admit_delivery(machine, PROJECT_SCOPE, live, &Policy)
        .await
        .unwrap();
    assert_eq!(permit.recipient(), "recipient-session");
    let proof: (Uuid, String, bool, bool) = sqlx::query_as(
        "SELECT a.intent_id,a.outcome,p.external_effect_admitted,p.semantic_write_seen
         FROM checklist.delivery_effect_attempts a CROSS JOIN checklist.promotion_boundary p",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(proof, (permit.intent_id(), "unknown".into(), true, false));
    // Treat the external result as lost and let the lease be replaced.
    sqlx::query(
        "UPDATE checklist.project_grants SET revoked_at = clock_timestamp()
         WHERE issuer_id = 'recipient-session'",
    )
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.worker_jobs SET lease_until = clock_timestamp() WHERE kind = 'delivery'",
    )
    .execute(&fixture.pool)
    .await
    .unwrap();
    let next = store
        .claim_jobs(
            &WorkerLane {
                owner: Uuid::new_v4(),
                ..*lane
            },
            1,
        )
        .await
        .unwrap()
        .pop()
        .unwrap();
    error(
        store
            .admission
            .admit_delivery(machine, PROJECT_SCOPE, &next, &Policy)
            .await,
        "EFFECT_REQUIRES_RECONCILIATION",
    );
    let attempts: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM checklist.delivery_effect_attempts")
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(attempts, 1);
    assert_eq!(
        fence_for_rollback(&store.primary, cutover).await.unwrap(),
        RollbackDecision::KeepBothFenced
    );
}
