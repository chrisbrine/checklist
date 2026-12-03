use crate::identity_fixture::{
    Fixture, Key, OWNER_ID, OWNER_PRINCIPAL, PROJECT, command_digest, error_code, machine_approval,
    native_binding, pair, sign_command,
};
use checklist_api::{backup_records as api, communication};
use checklist_domain::{
    backup_records::{Method, RestoreSource},
    identity::{Audience, Digest, EnrollmentPurpose, KeyPurpose, Permission},
};
use checklist_store::{
    Error,
    admission::{
        Access, Authorize, Caller, Interruption, IssuerKind, OperationRun, OperationState,
        ReceiptBody, ReceiptOutcome, Scope, Terminal, TransactionWork,
    },
    backup_records::{
        self as records, BackupRecords, PreviewProject, PreviewSummary, RestoreResult, Selection,
        UnavailableContent, VerifiedBackup, VerifiedRestore,
    },
    identity::{Mutation, OwnerHeaders},
    queues::{Lease, WorkerLane},
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use time::{Duration, OffsetDateTime};
use tokio::{sync::oneshot, time::timeout};
use uuid::Uuid;

struct Runner;

impl Authorize for Runner {
    async fn authorize(
        &self,
        _: &mut PgConnection,
        caller: Caller<'_>,
        scope: Scope<'_>,
        _: Access<'_>,
    ) -> Result<(), Error> {
        assert_eq!(caller.principal(), OWNER_PRINCIPAL);
        assert_eq!(scope, Scope::Installation);
        Ok(())
    }
}

fn owner() -> Caller<'static> {
    Caller::Issuer {
        id: OWNER_ID,
        principal: OWNER_PRINCIPAL,
        kind: IssuerKind::OwnerDevice,
        generation: 1,
        authority_epoch: 1,
    }
}

fn inline(result: Terminal) -> Value {
    match result {
        Terminal::Success(ReceiptBody::Inline(data)) => data,
        other => panic!("expected success, got {other:?}"),
    }
}

fn complete(outcome: ReceiptOutcome) -> Value {
    match outcome {
        ReceiptOutcome::Terminal(terminal) => inline(terminal),
        other => panic!("expected terminal result, got {other:?}"),
    }
}

async fn submit(
    f: &Fixture,
    service: &BackupRecords,
    method: Method,
    args: Value,
) -> ReceiptOutcome {
    let signed = sign_command(f, method.name(), None, &args).await;
    api::submit(
        service,
        &f.owner.access_token,
        None,
        method,
        &args,
        signed.mutation(),
    )
    .await
    .unwrap()
    .outcome
}

async fn start(f: &Fixture, outcome: ReceiptOutcome) -> (Uuid, Lease, OperationRun) {
    let ReceiptOutcome::Operation(operation) = outcome else {
        panic!("expected queued operation");
    };
    assert_eq!(operation.state, OperationState::Queued);
    let lane = WorkerLane {
        kind: "operation",
        machine_id: None,
        owner: Uuid::new_v4(),
    };
    let lease = f.store.claim_jobs(&lane, 1).await.unwrap().pop().unwrap();
    assert_eq!(lease.target_id, operation.id.to_string());
    let run = f
        .store
        .start_operation(owner(), Scope::Installation, operation.id, &lease, &Runner)
        .await
        .unwrap();
    (operation.id, lease, run)
}

async fn state(f: &Fixture, id: Uuid) -> OperationState {
    f.store
        .operation_get(owner(), Scope::Installation, id, &Runner)
        .await
        .unwrap()
        .state
}

async fn failed_backup(f: &Fixture, service: &BackupRecords) -> (Uuid, String, OffsetDateTime) {
    let args = json!({"reason":"synthetic backup"});
    let signed = sign_command(f, "backup_create", None, &args).await;
    let receipt = api::submit(
        service,
        &f.owner.access_token,
        None,
        Method::Create,
        &args,
        signed.mutation(),
    )
    .await
    .unwrap();
    let (id, lease, run) = start(f, receipt.outcome).await;
    f.store
        .finish_operation(
            owner(),
            Scope::Installation,
            &run,
            &lease,
            &Runner,
            async |_| {
                Ok(TransactionWork::new(Terminal::Failure {
                    code: "BACKUP_IO".into(),
                    body: Some(ReceiptBody::Inline(
                        json!({"message":"Synthetic first backup failure"}),
                    )),
                }))
            },
        )
        .await
        .unwrap();
    let terminal_at =
        sqlx::query_scalar("SELECT terminal_at FROM checklist.operations WHERE id=$1")
            .bind(id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let replay = api::submit(
        service,
        &f.owner.access_token,
        None,
        Method::Create,
        &args,
        signed.mutation(),
    )
    .await
    .unwrap();
    let ReceiptOutcome::Operation(operation) = replay.outcome else {
        panic!("expected operation");
    };
    assert_eq!(operation.id, id);
    assert!(matches!(operation.state, OperationState::Failed(_)));
    assert!(!operation.recoverable);
    (id, replay.command_id, terminal_at)
}

async fn recovery(f: &Fixture, service: &BackupRecords) -> (Value, Value) {
    let (won, command, _) = failed_backup(f, service).await;
    let (lost, _, first_at) = failed_backup(f, service).await;
    let (expired, expired_command, _) = failed_backup(f, service).await;
    let enclosing = f.store.identity().incarnation;
    let other = Uuid::new_v4();
    let foreign = Uuid::new_v4();
    let foreign_command = Uuid::new_v4().to_string();
    let foreign_digest = Digest::hash(b"foreign source");
    sqlx::query(
        "INSERT INTO checklist.commands(principal,command_id,method,digest,incarnation,state,
         semantic_committed,result,terminal_at,replay_until)
         VALUES($1,$2,'backup_create',$3,$4,'succeeded',true,'{}',clock_timestamp(),clock_timestamp()+interval '1 day')",
    ).bind(OWNER_PRINCIPAL).bind(&foreign_command).bind(foreign_digest.as_bytes()).bind(other)
        .execute(&f.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.operations(id,principal,command_id,method,revision,incarnation,intent_digest,
          state,outcome_unknown,interruption_code,interruption_replay_until,removal_scope,created_at,terminal_at)
         VALUES($1,$2,$3,'backup_create',1,$4,$5,'failed',true,'OPERATION_INTERRUPTED',
          clock_timestamp()+interval '1 day','store',clock_timestamp(),clock_timestamp())",
    ).bind(foreign).bind(OWNER_PRINCIPAL).bind(&foreign_command).bind(other).bind(foreign_digest.as_bytes())
        .execute(&f.pool).await.unwrap();
    for id in [&command, &expired_command] {
        sqlx::query(
            "UPDATE checklist.commands SET state=$2,semantic_committed=true,result=$3,
                     replay_until=$4,incarnation=$5 WHERE command_id=$1 AND receipt_kind='command'",
        )
        .bind(id)
        .bind(if id == &expired_command {
            "expired"
        } else {
            "succeeded"
        })
        .bind((id != &expired_command).then_some(json!({"status":"complete"})))
        .bind(
            OffsetDateTime::now_utc() + Duration::days(if id == &expired_command { -1 } else { 1 }),
        )
        .bind(enclosing)
        .execute(&f.pool)
        .await
        .unwrap();
    }
    f.store.restart_operations().await.unwrap();
    f.store.restart_operations().await.unwrap();
    assert!(matches!(
        self::state(f, foreign).await,
        OperationState::Interrupted(_)
    ));
    let result = f
        .store
        .operation_get(owner(), Scope::Installation, won, &Runner)
        .await
        .unwrap();
    assert!(
        matches!(result.state, OperationState::Succeeded(ReceiptBody::Inline(ref data))
        if data == &json!({"status":"complete"}))
    );
    let untouched = f
        .store
        .operation_get(owner(), Scope::Installation, lost, &Runner)
        .await
        .unwrap();
    let OperationState::Failed(Terminal::Failure { code, body }) = untouched.state else {
        panic!("missing original error");
    };
    assert_eq!(
        body,
        Some(ReceiptBody::Inline(
            json!({"message":"Synthetic first backup failure"})
        ))
    );
    let (state, terminal_at): (String, OffsetDateTime) =
        sqlx::query_as("SELECT state,terminal_at FROM checklist.operations WHERE id=$1")
            .bind(lost)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let (expired_state, retired_body, overdue): (String, Option<Value>, bool) = sqlx::query_as(
        "SELECT o.state,c.result::jsonb,c.replay_until<clock_timestamp()
         FROM checklist.operations o JOIN checklist.commands c USING(principal,command_id) WHERE o.id=$1",
    ).bind(expired).fetch_one(&f.pool).await.unwrap();
    error_code(
        f.store
            .operation_get(owner(), Scope::Installation, expired, &Runner)
            .await,
        "COMMAND_RESULT_EXPIRED",
    );
    let mut tx = f.pool.begin().await.unwrap();
    assert_eq!(
        records::reconcile_captured_backup_operations(&mut tx, enclosing)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        records::reconcile_captured_backup_operations(&mut tx, other)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        records::reconcile_captured_backup_operations(&mut tx, other)
            .await
            .unwrap(),
        0
    );
    tx.commit().await.unwrap();
    assert!(matches!(
        self::state(f, foreign).await,
        OperationState::Succeeded(_)
    ));
    let pending = f
        .store
        .claim_jobs(
            &WorkerLane {
                kind: "operation",
                machine_id: None,
                owner: Uuid::new_v4(),
            },
            1,
        )
        .await
        .unwrap();
    assert!(pending.is_empty());
    (
        json!({"state":"succeeded","operation_id_preserved":result.id==won,
        "expired_body_preserved":expired_state=="succeeded" && retired_body.is_none() && overdue}),
        json!({"state":state,"code":code,"recoverable":untouched.recoverable,"finished_at_preserved":terminal_at==first_at}),
    )
}

struct Capture {
    operation: Uuid,
    lease: Lease,
    run: OperationRun,
    verified: VerifiedBackup,
}

async fn stage_backup(f: &Fixture, service: &BackupRecords, age: i64) -> Capture {
    let outcome = submit(f, service, Method::Create, json!({})).await;
    let (operation, lease, run) = start(f, outcome).await;
    let id = operation.to_string();
    let manifest = Uuid::new_v4();
    let digest = Digest::hash(id.as_bytes());
    sqlx::query("INSERT INTO checklist.objects(id,object_series_id,kind,revision,object_version,bucket,bucket_role,
        object_key,display_name,size,sha256,state,created_at,updated_at)
        VALUES($1,$1,'backup_manifest',1,1,'checklist-recovery','operator_recovery',$2,'Synthetic manifest',64,$3,
           'available',clock_timestamp(),clock_timestamp())")
        .bind(manifest).bind(format!("system/backups/{id}/manifest/{manifest}")).bind(digest.as_bytes())
        .execute(&f.pool).await.unwrap();
    let captured = OffsetDateTime::now_utc() - Duration::days(age);
    sqlx::query("INSERT INTO checklist.backup_generations(id,revision,state,created_at) VALUES($1,1,'capturing',$2)")
        .bind(&id).bind(captured).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.backup_capture_barriers(backup_id,state,source_head,source_snapshot_digest)
                  VALUES($1,'capturing',0,$2)")
        .bind(&id).bind(digest.as_bytes()).execute(&f.pool).await.unwrap();
    Capture {
        operation,
        lease,
        run,
        verified: VerifiedBackup {
            manifest_object: manifest,
            manifest_sha256: digest,
            object_count: 0,
            logical_bytes: 0,
            captured_project_ids: vec![PROJECT.into()],
        },
    }
}

async fn backup(f: &Fixture, service: &BackupRecords, age: i64) -> (String, Digest) {
    let Capture {
        operation,
        lease,
        run,
        verified,
    } = stage_backup(f, service, age).await;
    let id = operation.to_string();
    let digest = verified.manifest_sha256;
    f.store
        .finish_operation(
            owner(),
            Scope::Installation,
            &run,
            &lease,
            &Runner,
            async |db| records::publish_verified_backup(db, operation, verified).await,
        )
        .await
        .unwrap();
    let protected: i32 = sqlx::query_scalar("SELECT c.protected_refcount FROM checklist.backup_generations g
        JOIN checklist.commands c ON (c.principal,c.command_id)=(g.receipt_principal,g.receipt_command_id) WHERE g.id=$1")
        .bind(&id).fetch_one(&f.pool).await.unwrap();
    assert_eq!(protected, 1);
    (id, digest)
}

async fn preview(f: &Fixture) -> Value {
    preview_selection(f, Selection::Complete).await
}

async fn preview_selection(f: &Fixture, selection: Selection) -> Value {
    let mut tx = f.pool.begin().await.unwrap();
    let reply = records::prune_preview(&mut tx, selection).await.unwrap();
    tx.commit().await.unwrap();
    reply
}

async fn wait_for_advisory_lock(f: &Fixture, pid: i32) {
    timeout(std::time::Duration::from_secs(5), async {
        loop {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT FROM pg_locks WHERE pid=$1 AND locktype='advisory' AND NOT granted)",
            ).bind(pid).fetch_one(&f.pool).await.unwrap();
            if waiting {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }).await.expect("other transaction must wait at the backup fence");
}

pub async fn backup_publication_and_prune_share_the_fence() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let service = BackupRecords::new(f.store.clone(), f.service.clone());
    let (old, _) = backup(&f, &service, 50).await;
    let old_lease = f
        .store
        .claim_jobs(
            &WorkerLane {
                kind: records::RETENTION_JOB_KIND,
                machine_id: None,
                owner: Uuid::new_v4(),
            },
            1,
        )
        .await
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(old_lease.target_id, old);
    complete(
        submit(
            &f,
            &service,
            Method::RetentionSet,
            json!({"backup_keep_count":1}),
        )
        .await,
    );
    let selection = Selection::Automatic(old.parse().unwrap());
    let reviewed: Digest =
        serde_json::from_value(preview_selection(&f, selection).await["preview_sha256"].clone())
            .unwrap();

    let Capture {
        operation: published_first,
        lease,
        run,
        verified,
    } = stage_backup(&f, &service, 49).await;
    let (staged, wait_staged) = oneshot::channel();
    let (commit, wait_commit) = oneshot::channel();
    let publish = f.store.finish_operation(
        owner(),
        Scope::Installation,
        &run,
        &lease,
        &Runner,
        async |db| {
            let result = records::publish_verified_backup(db, published_first, verified).await?;
            staged.send(()).unwrap();
            wait_commit.await.unwrap();
            Ok(result)
        },
    );
    let prune = async {
        wait_staged.await.unwrap();
        let mut tx = f.pool.begin().await.unwrap();
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let (result, ()) =
            tokio::join!(records::admit_prune(&mut tx, selection, reviewed), async {
                wait_for_advisory_lock(&f, pid).await;
                commit.send(()).unwrap();
            },);
        assert_eq!(result.err().unwrap().code(), "BACKUP_PRUNE_PREVIEW_CHANGED");
        tx.commit().await.unwrap();
    };
    let (published, ()) = tokio::join!(publish, prune);
    published.unwrap();

    let reviewed: Digest =
        serde_json::from_value(preview_selection(&f, selection).await["preview_sha256"].clone())
            .unwrap();
    let Capture {
        operation: published_second,
        lease,
        run,
        verified,
    } = stage_backup(&f, &service, 48).await;
    let mut tx = f.pool.begin().await.unwrap();
    assert_eq!(
        records::admit_prune(&mut tx, selection, reviewed)
            .await
            .err()
            .unwrap()
            .code(),
        "BACKUP_CAPTURE_ACTIVE",
    );
    let (started, wait_started) = oneshot::channel();
    let publish = f.store.finish_operation(
        owner(),
        Scope::Installation,
        &run,
        &lease,
        &Runner,
        async |db| {
            let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut *db)
                .await?;
            started.send(pid).unwrap();
            records::publish_verified_backup(db, published_second, verified).await
        },
    );
    let (published, ()) = tokio::join!(publish, async {
        wait_for_advisory_lock(&f, wait_started.await.unwrap()).await;
        tx.commit().await.unwrap();
    });
    published.unwrap();

    let reviewed =
        serde_json::from_value(preview_selection(&f, selection).await["preview_sha256"].clone())
            .unwrap();
    let mut tx = f.pool.begin().await.unwrap();
    let admitted = records::admit_prune(&mut tx, selection, reviewed)
        .await
        .unwrap();
    assert_eq!(admitted.len(), 2);
    assert_eq!(admitted[0].backup_id, published_first.to_string());
    assert_eq!(admitted[1].backup_id, old);
    tx.commit().await.unwrap();
    f.store.complete_job(&old_lease).await.unwrap();
    let newer: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.worker_jobs WHERE kind=$1 AND target_id=ANY($2) AND state='ready'",
    ).bind(records::RETENTION_JOB_KIND).bind([published_first.to_string(), published_second.to_string()])
        .fetch_one(&f.pool).await.unwrap();
    assert_eq!(newer, 2);
}

fn kept(value: &Value, backup: &str, reason: &str) -> bool {
    value["snapshots"].as_array().unwrap().iter().any(|row| {
        row["backup_id"] == backup
            && row["keep_reasons"]
                .as_array()
                .unwrap()
                .contains(&json!(reason))
    })
}

pub async fn accepted_restore_protects_source_before_claim() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let service = BackupRecords::new(f.store.clone(), f.service.clone());
    let (old, digest) = backup(&f, &service, 50).await;
    backup(&f, &service, 49).await;
    complete(
        submit(
            &f,
            &service,
            Method::RetentionSet,
            json!({"backup_keep_count":1}),
        )
        .await,
    );
    let reviewed: Digest =
        serde_json::from_value(preview(&f).await["preview_sha256"].clone()).unwrap();
    let args = json!({"backup_id":old,"manifest_sha256":digest});
    let admitted = submit(&f, &service, Method::RestoreCreate, args.clone()).await;
    let ReceiptOutcome::Operation(operation) = admitted else {
        panic!("expected queued restore")
    };
    assert!(
        kept(&preview(&f).await, &old, "in_use"),
        "a queued restore must hold its source"
    );
    let mut tx = f.pool.begin().await.unwrap();
    let failure = records::admit_prune(&mut tx, Selection::Complete, reviewed)
        .await
        .err()
        .expect("stale prune refused");
    assert_eq!(failure.code(), "BACKUP_PRUNE_PREVIEW_CHANGED");
    tx.commit().await.unwrap();
    let mut tx = f.pool.begin().await.unwrap();
    records::release_restore_hold(&mut tx, operation.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(
        kept(&preview(&f).await, &old, "in_use"),
        "a queued operation cannot release its source"
    );
    f.store.restart_operations().await.unwrap();
    assert!(
        kept(&preview(&f).await, &old, "in_use"),
        "interruption is not byte reconciliation"
    );
    let mut tx = f.pool.begin().await.unwrap();
    records::release_restore_hold(&mut tx, operation.id)
        .await
        .unwrap();
    let admitted = records::admit_prune(&mut tx, Selection::Complete, reviewed)
        .await
        .unwrap();
    assert_eq!(admitted.len(), 1);
    assert_eq!(admitted[0].backup_id, old);
    tx.commit().await.unwrap();
    assert!(matches!(
        submit(&f, &service, Method::RestoreCreate, args).await,
        ReceiptOutcome::Terminal(Terminal::Failure { code, .. }) if code == "BACKUP_INCOMPLETE"
    ));
}

pub async fn interrupted_restore_replay_is_receipt_only() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let service = BackupRecords::new(f.store.clone(), f.service.clone());
    replay_after_interruption(&f, &service, Method::RestoreCreate, false).await;
    replay_after_interruption(&f, &service, Method::RestorePreview, true).await;
}

async fn replay_after_interruption(
    f: &Fixture,
    service: &BackupRecords,
    method: Method,
    reclaim: bool,
) {
    let (backup_id, digest) = backup(f, service, 50).await;
    let args = if method == Method::RestorePreview {
        json!({"backup_id":backup_id})
    } else {
        json!({"backup_id":backup_id,"manifest_sha256":digest})
    };
    let signed = sign_command(f, method.name(), None, &args).await;
    let envelope = f
        .service
        .owner_challenge(
            &f.owner.access_token,
            method.name(),
            None,
            signed.mutation().command_id.parse().unwrap(),
            command_digest(method.name(), None, &args),
        )
        .await
        .unwrap()
        .envelope;
    let fresh = OwnerHeaders {
        device_id: f.owner.issuer_id.clone(),
        challenge_id: envelope.challenge_id,
        signature: f.owner_key.sign(&envelope),
    };
    let view = async |headers| {
        let mutation = Mutation {
            signature: Some(headers),
            ..signed.mutation()
        };
        api::submit(
            service,
            &f.owner.access_token,
            None,
            method,
            &args,
            mutation,
        )
        .await
    };
    let admitted = view(&signed.headers).await.unwrap().outcome;
    let ReceiptOutcome::Operation(queued) = &admitted else {
        panic!("operation")
    };
    assert_eq!(view(&fresh).await.unwrap().outcome, admitted);
    assert_eq!(view(&signed.headers).await.unwrap().outcome, admitted);
    let operation = queued.id;
    start(f, admitted).await;
    if reclaim {
        sqlx::query(
            "UPDATE checklist.worker_jobs SET lease_until=statement_timestamp()
                     WHERE kind='operation' AND target_id=$1",
        )
        .bind(operation.to_string())
        .execute(&f.pool)
        .await
        .unwrap();
        let lease = f
            .store
            .claim_jobs(
                &WorkerLane {
                    kind: "operation",
                    machine_id: None,
                    owner: Uuid::new_v4(),
                },
                1,
            )
            .await
            .unwrap()
            .pop()
            .unwrap();
        assert!(matches!(
            f.store
                .start_operation(owner(), Scope::Installation, operation, &lease, &Runner)
                .await,
            Err(Error::EffectRequiresReconciliation)
        ));
    } else {
        f.store.restart_operations().await.unwrap();
    }
    let (revision, terminal_at): (i64, OffsetDateTime) =
        sqlx::query_as("SELECT revision::bigint,terminal_at FROM checklist.operations WHERE id=$1")
            .bind(operation)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    for headers in [&fresh, &signed.headers] {
        let ReceiptOutcome::Operation(interrupted) = view(headers).await.unwrap().outcome else {
            panic!("expected original operation");
        };
        assert_eq!(interrupted.id, operation);
        assert_eq!(interrupted.revision, revision);
        assert!(!interrupted.recoverable);
        assert!(interrupted.outcome_unknown);
        assert_eq!(
            interrupted.state,
            OperationState::Interrupted(Interruption::Interrupted)
        );
    }
    assert_eq!(
        terminal_at,
        sqlx::query_scalar::<_, OffsetDateTime>(
            "SELECT terminal_at FROM checklist.operations WHERE id=$1",
        )
        .bind(operation)
        .fetch_one(&f.pool)
        .await
        .unwrap()
    );
    let pending = f
        .store
        .claim_jobs(
            &WorkerLane {
                kind: "operation",
                machine_id: None,
                owner: Uuid::new_v4(),
            },
            1,
        )
        .await
        .unwrap();
    assert!(pending.is_empty());
}

pub async fn retention_crosses_inventory_pages() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let service = BackupRecords::new(f.store.clone(), f.service.clone());
    let (old, _) = backup(&f, &service, 700).await;
    let (pinned, _) = backup(&f, &service, 699).await;
    complete(
        submit(
            &f,
            &service,
            Method::RetentionSet,
            json!({"backup_keep_count":1365}),
        )
        .await,
    );
    complete(
        submit(
            &f,
            &service,
            Method::Pin,
            json!({"backup_id":pinned,"pinned":true}),
        )
        .await,
    );
    sqlx::query(
        "INSERT INTO checklist.backup_generations(id,revision,state,created_at,verified_at,manifest_object,manifest_sha256)
         SELECT 'same-'||lpad(n::text,4,'0'),1,'complete',date_trunc('day',statement_timestamp()),statement_timestamp(),
                g.manifest_object,g.manifest_sha256
         FROM checklist.backup_generations g CROSS JOIN generate_series(1,1365) AS n WHERE g.id=$1",
    ).bind(&old).execute(&f.pool).await.unwrap();
    let planned = preview(&f).await;
    assert_eq!(planned["snapshot_count"], 1367);
    assert_eq!(planned["prune_count"], 1);
    assert!(kept(&planned, "same-1365", "newest"));
    assert!(kept(&planned, &pinned, "owner_pinned"));
    let mut tx = f.pool.begin().await.unwrap();
    let mut emitted = 0;
    let streamed = records::scan_prune_preview(&mut tx, Selection::Complete, async |_, _| {
        emitted += 1;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(emitted, 1367);
    assert_eq!(streamed["preview_sha256"], planned["preview_sha256"]);
    let stale = records::stage_prune(
        &mut tx,
        Selection::Complete,
        Digest::hash(b"stale review"),
        async |_, _| Ok(()),
    )
    .await
    .err()
    .unwrap();
    assert_eq!(stale.code(), "BACKUP_PRUNE_PREVIEW_CHANGED");
    assert!(records::retiring(&mut tx, &old).await.unwrap().is_none());
    let mut admitted = 0;
    records::stage_prune(
        &mut tx,
        Selection::Complete,
        serde_json::from_value(planned["preview_sha256"].clone()).unwrap(),
        async |_, retirement| {
            assert_eq!(retirement.backup_id, old);
            admitted += 1;
            Ok(())
        },
    )
    .await
    .unwrap();
    assert_eq!(admitted, 1);
    tx.rollback().await.unwrap();
}

pub async fn retention_counts_only_verified_usable_generations() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let service = BackupRecords::new(f.store.clone(), f.service.clone());
    let (old, _) = backup(&f, &service, 0).await;
    let (missing_object, _) = backup(&f, &service, 0).await;
    complete(
        submit(
            &f,
            &service,
            Method::RetentionSet,
            json!({"backup_keep_count":1}),
        )
        .await,
    );
    sqlx::query(
        "UPDATE checklist.backup_generations SET created_at=date_trunc('day',statement_timestamp()) WHERE id=$1",
    ).bind(&old).execute(&f.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.backup_generations(id,revision,state,created_at,verified_at,manifest_object,manifest_sha256)
         SELECT 'missing-verification',1,'complete',statement_timestamp(),NULL,manifest_object,manifest_sha256
         FROM checklist.backup_generations WHERE id=$1
         UNION ALL SELECT 'missing-manifest',1,'complete',statement_timestamp(),statement_timestamp(),NULL,NULL",
    ).bind(&old).execute(&f.pool).await.unwrap();
    sqlx::query(
        "UPDATE checklist.objects m SET state='missing'
         FROM checklist.backup_generations g WHERE g.id=$1 AND m.id=g.manifest_object",
    )
    .bind(&missing_object)
    .execute(&f.pool)
    .await
    .unwrap();
    let planned = preview(&f).await;
    assert!(kept(&planned, &old, "newest"));
    assert!(kept(
        &planned,
        "missing-verification",
        "verification_unavailable"
    ));
    assert!(kept(
        &planned,
        "missing-manifest",
        "verification_unavailable"
    ));
    assert!(kept(&planned, &missing_object, "verification_unavailable"));
    assert_eq!(planned["prune_count"], 0);
}

pub async fn retention_uses_signed_installation_count() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let service = BackupRecords::new(f.store.clone(), f.service.clone());
    let (old, _) = backup(&f, &service, 60).await;
    let (middle, _) = backup(&f, &service, 50).await;
    let (newest, _) = backup(&f, &service, 40).await;
    sqlx::query(
        "INSERT INTO checklist.backup_generations(id,revision,state,created_at)
                 VALUES('newer-unverified',1,'incomplete',clock_timestamp())",
    )
    .execute(&f.pool)
    .await
    .unwrap();

    let two = preview(&f).await;
    assert_eq!(two["backup_keep_count"], 2);
    assert_eq!(two["prune_count"], 1);
    assert!(kept(&two, &middle, "newest") && kept(&two, &newest, "newest"));
    assert!(!kept(&two, &old, "newest"));
    assert!(kept(&two, "newer-unverified", "unrecorded_or_incomplete"));
    for malformed in [
        br#"{"backup_keep_count":0}"#.as_slice(),
        br#"{"backup_keep_count":-1}"#,
        br#"{"backup_keep_count":1.5}"#,
        br#"{"backup_keep_count":"1"}"#,
        br#"{"backup_keep_count":2147483648}"#,
        br#"{"backup_keep_count":1,"backup_keep_count":2}"#,
        br#"{"newest_count":1,"daily_days":0}"#,
    ] {
        assert!(api::decode_arguments(Method::RetentionSet, malformed).is_err());
    }

    let args = json!({"backup_keep_count":1});
    let signed = sign_command(&f, Method::RetentionSet.name(), None, &args).await;
    let save = || {
        api::submit(
            &service,
            &f.owner.access_token,
            None,
            Method::RetentionSet,
            &args,
            signed.mutation(),
        )
    };
    assert!(
        api::submit(
            &service,
            &f.owner.access_token,
            None,
            Method::RetentionSet,
            &args,
            Mutation {
                signature: None,
                ..signed.mutation()
            }
        )
        .await
        .is_err()
    );
    assert!(
        api::submit(
            &service,
            &f.owner.access_token,
            None,
            Method::RetentionSet,
            &json!({"backup_keep_count":3}),
            signed.mutation(),
        )
        .await
        .is_err()
    );
    let receipt = save().await.unwrap().outcome;
    assert_eq!(save().await.unwrap().outcome, receipt);
    assert_eq!(complete(receipt)["backup_keep_count"], 1);
    let one = preview(&f).await;
    assert_eq!(one["backup_keep_count"], 1);
    assert_eq!(one["prune_count"], 2);
    assert!(kept(&one, &newest, "newest"));
    assert!(!kept(&one, &middle, "newest"));
}

pub async fn retention_protects_the_pre_upgrade_backup() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let service = BackupRecords::new(f.store.clone(), f.service.clone());
    let (pre_upgrade, _) = backup(&f, &service, 51).await;
    let (old, _) = backup(&f, &service, 50).await;
    let (newest, _) = backup(&f, &service, 49).await;
    complete(
        submit(
            &f,
            &service,
            Method::RetentionSet,
            json!({"backup_keep_count":1}),
        )
        .await,
    );
    let release = json!({"backup_id":pre_upgrade,"pinned":false,"retire_upgrade_protection":true});
    for protection in ["prepared", "current", "historical"] {
        sqlx::query("UPDATE checklist.backup_generations SET upgrade_protection=$2 WHERE id=$1")
            .bind(&pre_upgrade)
            .bind(protection)
            .execute(&f.pool)
            .await
            .unwrap();
        let planned = preview(&f).await;
        assert!(kept(&planned, &pre_upgrade, "protected_upgrade"));
        assert!(kept(&planned, &newest, "newest"));
        let mut tx = f.pool.begin().await.unwrap();
        let admitted = records::admit_prune(
            &mut tx,
            Selection::Complete,
            serde_json::from_value(planned["preview_sha256"].clone()).unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(admitted.len(), 1);
        assert_eq!(admitted[0].backup_id, old);
        tx.rollback().await.unwrap();
        let result = complete(submit(&f, &service, Method::Pin, release.clone()).await);
        if protection == "historical" {
            assert!(result["upgrade_protection"].is_null());
        } else {
            assert_eq!(result["upgrade_protection"], protection);
        }
    }
    assert_eq!(preview(&f).await["prune_count"], 2);
}

pub async fn large_restore_preview_preserves_the_owner_projection() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let service = BackupRecords::new(f.store.clone(), f.service.clone());
    let (backup_id, digest) = backup(&f, &service, 50).await;
    let outcome = submit(
        &f,
        &service,
        Method::RestorePreview,
        json!({"backup_id":backup_id}),
    )
    .await;
    let (id, lease, run) = start(&f, outcome).await;
    let name = "🧪".repeat(200);
    let projects = (0..200)
        .map(|index| PreviewProject {
            id: format!("fixture-{index:03}"),
            name: name.clone(),
            archived: false,
        })
        .collect();
    let verified = VerifiedRestore {
        source: RestoreSource::BackupId(backup_id.clone()),
        manifest_sha256: digest,
        result: RestoreResult::Preview(PreviewSummary {
            schema: 5,
            store_id: f.store.identity().server_id,
            captured_at: None,
            verified_at: OffsetDateTime::UNIX_EPOCH,
            record_families: [("project".into(), 201)].into(),
            project_count: 201,
            projects,
            managed_files: 0,
            managed_bytes: 0,
            unavailable_count: 0,
            unavailable: Vec::new(),
            external_reference_count: 0,
        }),
    };
    f.store
        .finish_operation(
            owner(),
            Scope::Installation,
            &run,
            &lease,
            &Runner,
            async |db| records::finish_restore(db, &run, &lease, &verified).await,
        )
        .await
        .unwrap();
    let OperationState::Succeeded(ReceiptBody::Payload(payload)) = state(&f, id).await else {
        panic!("large restore preview should have a detached receipt");
    };
    let body: Value = sqlx::query_scalar(
        "SELECT convert_from(string_agg(data,''::bytea ORDER BY ordinal),'UTF8')::jsonb
         FROM checklist.payload_parts WHERE payload_id=$1",
    )
    .bind(payload)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(body["project_count"], 201);
    assert_eq!(body["projects"].as_array().unwrap().len(), 200);
    assert_eq!(
        body["projects"][199],
        json!({"id":"fixture-199","name":name,"archived":false})
    );
    assert_eq!(body["backup_id"], json!(backup_id));
}

async fn restore_and_retention(f: &Fixture, service: &BackupRecords) -> (Value, Value) {
    let (old, digest) = backup(f, service, 50).await;
    let (newest, newest_digest) = backup(f, service, 49).await;
    let receipt = api::receipt(service, &f.owner.access_token, &old)
        .await
        .unwrap();
    assert_eq!(receipt["manifest_sha256"], json!(digest));
    assert!(receipt.get("key").is_none() && receipt.get("path").is_none());
    // Automatic prune jobs are durable and independent of backup receipts.
    let jobs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.worker_jobs
        WHERE kind=$1 AND target_id=ANY($2) AND state='ready'",
    )
    .bind(records::RETENTION_JOB_KIND)
    .bind([old.as_str(), newest.as_str()])
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(jobs, 2);
    let original_ordinal: i64 = sqlx::query_scalar(
        "SELECT cleanup_proof_order FROM checklist.backup_generations WHERE id=$1",
    )
    .bind(&old)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.commands c SET replay_until=clock_timestamp()-interval '1 day'
         FROM checklist.backup_generations g WHERE g.id=$1
           AND (c.principal,c.command_id)=(g.receipt_principal,g.receipt_command_id)",
    )
    .bind(&old)
    .execute(&f.pool)
    .await
    .unwrap();
    let old_operation: Uuid = old.parse().unwrap();
    assert!(matches!(
        state(f, old_operation).await,
        OperationState::Succeeded(_)
    ));
    complete(
        submit(
            f,
            service,
            Method::RetentionSet,
            json!({"backup_keep_count":1}),
        )
        .await,
    );
    complete(
        submit(
            f,
            service,
            Method::Pin,
            json!({"backup_id":old,"pinned":true}),
        )
        .await,
    );
    let reviewed = preview(f).await;
    let newest_kept = kept(&reviewed, &newest, "newest");
    let pin_kept = kept(&reviewed, &old, "owner_pinned");
    complete(
        submit(
            f,
            service,
            Method::Pin,
            json!({"backup_id":old,"pinned":false}),
        )
        .await,
    );
    let before_hold: Digest =
        serde_json::from_value(preview(f).await["preview_sha256"].clone()).unwrap();

    let args = json!({"backup_id":old});
    let signed = sign_command(f, "restore_preview", None, &args).await;
    error_code(
        api::submit(
            service,
            &f.owner.access_token,
            None,
            Method::RestorePreview,
            &json!({"backup_id":newest}),
            signed.mutation(),
        )
        .await,
        "OWNER_PROOF_REFUSED",
    );
    error_code(
        api::submit(
            service,
            &f.owner.access_token,
            None,
            Method::RestorePreview,
            &args,
            Mutation {
                signature: None,
                ..signed.mutation()
            },
        )
        .await,
        "FORBIDDEN",
    );
    assert!(
        api::decode_arguments(
            Method::RestorePreview,
            br#"{"backup_id":"x","backup_id":"y"}"#
        )
        .is_err()
    );
    assert!(api::decode_arguments(Method::RestoreCreate, br#"{"path":"/synthetic"}"#).is_err());
    let outcome = api::submit(
        service,
        &f.owner.access_token,
        None,
        Method::RestorePreview,
        &args,
        signed.mutation(),
    )
    .await
    .unwrap()
    .outcome;
    let (id, lease, run) = start(f, outcome).await;
    let mut tx = f.pool.begin().await.unwrap();
    assert!(
        records::begin_restore(&mut tx, &run, &lease)
            .await
            .unwrap()
            .is_ok()
    );
    tx.commit().await.unwrap();
    let hold_kept = kept(&preview(f).await, &old, "in_use");
    let mut tx = f.pool.begin().await.unwrap();
    assert!(
        records::admit_prune(&mut tx, Selection::Complete, before_hold)
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();
    f.store
        .finish_operation(
            owner(),
            Scope::Installation,
            &run,
            &lease,
            &Runner,
            async |db| {
                records::finish_restore(
                    db,
                    &run,
                    &lease,
                    &VerifiedRestore {
                        source: RestoreSource::BackupId(old.clone()),
                        manifest_sha256: digest,
                        result: RestoreResult::Preview(PreviewSummary {
                            schema: 5,
                            store_id: f.store.identity().server_id,
                            captured_at: None,
                            verified_at: OffsetDateTime::UNIX_EPOCH,
                            record_families: [("project".into(), 1)].into(),
                            project_count: 1,
                            projects: vec![PreviewProject {
                                id: PROJECT.into(),
                                name: "Synthetic backup".into(),
                                archived: false,
                            }],
                            managed_files: 0,
                            managed_bytes: 0,
                            unavailable_count: 1,
                            unavailable: vec![UnavailableContent {
                                authority: format!("project:{PROJECT}:icon"),
                                reason: "outside_store_root".into(),
                            }],
                            external_reference_count: 0,
                        }),
                    },
                )
                .await
            },
        )
        .await
        .unwrap();
    let OperationState::Succeeded(ReceiptBody::Inline(observed)) = state(f, id).await else {
        panic!("expected preview");
    };
    assert_eq!(
        observed,
        json!({"state":"complete","backup_id":old,"manifest_sha256":digest,"schema":5,
            "store_id":f.store.identity().server_id,"record_families":{"project":1},
            "captured_at":null,"verified_at":"1970-01-01T00:00:00Z","managed_files":0,"managed_bytes":0,
            "unavailable_count":1,"unavailable":[{"authority":format!("project:{PROJECT}:icon"),"reason":"outside_store_root"}],
            "projects":[{"id":PROJECT,"name":"Synthetic backup","archived":false}],"project_count":1,
            "external_reference_count":0,"existing_store_preserved":true,
            "authority":"new_incarnation_recovery_required"})
    );

    let outcome = submit(
        f,
        service,
        Method::RestoreCreate,
        json!({"backup_id":old,"manifest_sha256":newest_digest}),
    )
    .await;
    let ReceiptOutcome::Terminal(Terminal::Failure { code: changed, .. }) = outcome else {
        panic!("expected refusal");
    };

    let outcome = submit(
        f,
        service,
        Method::RestoreCreate,
        json!({"backup_id":old,"manifest_sha256":digest}),
    )
    .await;
    let (id, lease, run) = start(f, outcome).await;
    let mut tx = f.pool.begin().await.unwrap();
    assert!(
        records::begin_restore(&mut tx, &run, &lease)
            .await
            .unwrap()
            .is_ok()
    );
    tx.commit().await.unwrap();
    let isolated = Uuid::new_v4();
    let target = Uuid::new_v4();
    f.store
        .finish_operation(
            owner(),
            Scope::Installation,
            &run,
            &lease,
            &Runner,
            async |db| {
                records::finish_restore(
                    db,
                    &run,
                    &lease,
                    &VerifiedRestore {
                        source: RestoreSource::BackupId(old.clone()),
                        manifest_sha256: digest,
                        result: RestoreResult::Created {
                            restore_id: target,
                            store_incarnation: isolated,
                        },
                    },
                )
                .await
            },
        )
        .await
        .unwrap();
    let OperationState::Succeeded(ReceiptBody::Inline(restored)) = state(f, id).await else {
        panic!("expected restore");
    };
    assert_eq!(
        restored,
        json!({"status":"complete","restore_id":target,"backup_id":old,"manifest_sha256":digest,
            "store_incarnation":isolated,"existing_store_preserved":true,"dispatch":"quarantined"})
    );

    let mut tx = f.pool.begin().await.unwrap();
    let mut retirements = records::admit_prune(&mut tx, Selection::Complete, before_hold)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(retirements.len(), 1);
    assert_eq!(retirements[0].backup_id, old);
    error_code(
        api::receipt(service, &f.owner.access_token, &old).await,
        "NOT_FOUND",
    );
    let retirement = retirements.pop().unwrap();
    let outcome = submit(f, service, Method::RestorePreview, json!({"backup_id":old})).await;
    assert!(
        matches!(outcome, ReceiptOutcome::Terminal(Terminal::Failure { code, .. }) if code=="BACKUP_INCOMPLETE")
    );
    let mut tx = f.pool.begin().await.unwrap();
    assert!(records::retiring(&mut tx, &old).await.unwrap().is_some());
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM checklist.cleanup_backup_generations WHERE id=$1"
        )
        .bind(&old)
        .fetch_one(&mut *tx)
        .await
        .unwrap(),
        0
    );
    records::finish_retirement(&mut tx, &retirement)
        .await
        .unwrap();
    records::finish_retirement(&mut tx, &retirement)
        .await
        .unwrap();
    let (retired, ordinal, redacted): (String, i64, bool) = sqlx::query_as("SELECT state,cleanup_proof_order,
        manifest_object IS NULL AND NOT (retirement ? 'manifest') FROM checklist.backup_generations WHERE id=$1")
        .bind(&old).fetch_one(&mut *tx).await.unwrap();
    assert_eq!(retired, "retired");
    assert_eq!(ordinal, original_ordinal);
    assert!(redacted);
    tx.commit().await.unwrap();

    let staged_upload_id = Uuid::new_v4();
    let args = json!({"staged_upload_id":staged_upload_id,"manifest_sha256":digest});
    let signed = sign_command(f, "restore_create", None, &args).await;
    error_code(
        api::submit(
            service,
            &f.owner.access_token,
            None,
            Method::RestoreCreate,
            &json!({"staged_upload_id":Uuid::new_v4(),"manifest_sha256":digest}),
            signed.mutation(),
        )
        .await,
        "OWNER_PROOF_REFUSED",
    );
    let refusal = api::submit(
        service,
        &f.owner.access_token,
        None,
        Method::RestoreCreate,
        &args,
        signed.mutation(),
    )
    .await
    .unwrap()
    .outcome;
    assert!(
        matches!(refusal, ReceiptOutcome::Terminal(Terminal::Failure { code, .. })
        if code == "RESTORE_SOURCE_UNSUPPORTED")
    );
    let outcome = submit(
        f,
        service,
        Method::RestoreCreate,
        json!({"backup_id":newest,"manifest_sha256":newest_digest}),
    )
    .await;
    let (id, lease, run) = start(f, outcome).await;
    let mut tx = f.pool.begin().await.unwrap();
    let selected = records::begin_restore(&mut tx, &run, &lease)
        .await
        .unwrap()
        .ok()
        .unwrap();
    assert_eq!(selected.source, RestoreSource::BackupId(newest.clone()));
    tx.commit().await.unwrap();
    f.store
        .finish_operation(
            owner(),
            Scope::Installation,
            &run,
            &lease,
            &Runner,
            async |db| {
                records::finish_restore(
                    db,
                    &run,
                    &lease,
                    &VerifiedRestore {
                        source: RestoreSource::BackupId(old.clone()),
                        manifest_sha256: newest_digest,
                        result: RestoreResult::Created {
                            restore_id: Uuid::new_v4(),
                            store_incarnation: Uuid::new_v4(),
                        },
                    },
                )
                .await
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(state(f,id).await, OperationState::Failed(Terminal::Failure { code,.. })
        if code=="RESTORE_TARGET_MISMATCH")
    );

    error_code(
        f.store
            .operation_get(owner(), Scope::Installation, old_operation, &Runner)
            .await,
        "COMMAND_RESULT_EXPIRED",
    );

    (
        json!({"newest_kept":newest_kept,"owner_pin_kept":pin_kept,"restore_hold_kept":hold_kept}),
        json!({"preview_state":observed["state"],"project_count":observed["project_count"],
         "projects":[{"id":{"$ref":"source-project"},"name":observed["projects"][0]["name"],"archived":observed["projects"][0]["archived"]}],
         "unavailable":[{"authority":{"$ref":"source-project-icon"},"reason":observed["unavailable"][0]["reason"]}],
         "digest_bound":restored["manifest_sha256"]==json!(digest),
         "changed_digest":changed,"status":restored["status"],"isolated_incarnation":isolated!=f.store.identity().incarnation,
         "existing_store_preserved":restored["existing_store_preserved"],"dispatch":restored["dispatch"]}),
    )
}

async fn consent(f: &Fixture, service: &BackupRecords) -> Value {
    let method = Method::ApplyAnswer;
    let key = Key::new();
    let target = key.target("backup-fixture-machine", KeyPurpose::MachineAttestation);
    let mut approval = machine_approval(Permission::Write);
    approval.workspaces[0]
        .capabilities
        .insert(method.name().into());
    let purpose = EnrollmentPurpose::MachineEnroll;
    let args = json!({"purpose":purpose,"target":target,"machine":approval});
    let signed = sign_command(f, "POST /v1/auth/machines/enrollments", None, &args).await;
    let enrollment = f
        .service
        .approve_enrollment(
            &f.owner.access_token,
            signed.mutation(),
            target,
            Some(approval),
            purpose,
        )
        .await
        .unwrap()
        .1
        .unwrap();
    let machine = pair(&f.service, Audience::Machine, &enrollment, &key).await;
    let mut binding = native_binding();
    binding.capabilities.insert(method.name().into());
    let worker = f.agent(&key, &machine, &binding).await;

    let question = json!({"questions":[{"id":"rule","options":[{"id":"picked","label":"Newest 3, plus one per day for 3 days"}]}]});
    sqlx::query("UPDATE checklist.human_requests SET form=$2,state='answered',
        details=jsonb_build_object('form_identity','form-1'::text) WHERE project_id=$1 AND id='request'")
        .bind(PROJECT).bind(question).execute(&f.pool).await.unwrap();
    let answer = json!({"action":"answered","complete":true,"form_identity":"form-1",
        "answers":[{"question_id":"rule","option_ids":["picked"]}]});
    sqlx::query("INSERT INTO checklist.request_responses(project_id,id,request_id,revision,form_revision,origin,created_at,payload)
                  VALUES($1,'imported','request',1,1,'legacy_human',clock_timestamp(),$2)")
        .bind(PROJECT).bind(&answer).execute(&f.pool).await.unwrap();

    let apply = async |response: &str| {
        let admission = f
            .service
            .mint(&worker.access_token, Audience::Agent)
            .await
            .unwrap();
        api::submit(
            service,
            &worker.access_token,
            Some(PROJECT),
            method,
            &json!({"request_id":"request","response_id":response}),
            Mutation {
                command_id: &admission.command_id.to_string(),
                admission: Some(admission.proof()),
                signature: None,
            },
        )
        .await
        .unwrap()
        .outcome
    };
    let ReceiptOutcome::Terminal(Terminal::Failure {
        code,
        body: Some(ReceiptBody::Inline(reason)),
    }) = apply("imported").await
    else {
        panic!("foreign consent allowed");
    };
    assert_eq!(code, "BACKUP_RETENTION_ANSWER_REFUSED");
    assert_eq!(
        api::read(service, &f.owner.access_token, None, Method::RetentionGet)
            .await
            .unwrap()["automatic_prune"],
        true
    );

    let mut tx = f.pool.begin().await.unwrap();
    for statement in [
        "INSERT INTO checklist.project_work_fences(project_id) VALUES($1)",
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
         VALUES($1,'backup-epic','ID-E1',1,'Synthetic backups')",
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         VALUES($1,'queued',1,'Queued','queued',1)",
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness)
         VALUES($1,'backup-ticket','ID-1',1,'backup-epic','queued','Backup retention','ready')",
    ] {
        sqlx::query(sqlx::AssertSqlSafe(statement)).bind(PROJECT).execute(&mut *tx).await.unwrap();
    }
    let form = json!({"title":"Retention", "questions":[{"id":"rule","type":"choice","prompt":"Retention",
        "options":[{"id":"picked","label":"Newest 3, plus one per day for 3 days"}]}]});
    sqlx::query(
        "UPDATE checklist.human_requests SET form=$2,state='pending',task_id='backup-ticket',
         details=jsonb_build_object('form_identity',$3::text) WHERE project_id=$1 AND id='request'",
    )
    .bind(PROJECT)
    .bind(&form)
    .bind(Digest::canonical(&form).unwrap().to_string())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let method = "human_request_answer";
    let args = json!({"request_id":"request","expected_revision":1,"answers":[{"question_id":"rule","option_ids":["picked"]}]});
    let prepared =
        communication::decode_command_args(method, &serde_json::to_vec(&args).unwrap()).unwrap();
    let signed = sign_command(f, method, Some(PROJECT), prepared.normalized()).await;
    let result = complete(
        communication::owner_write(
            &f.service,
            &f.owner.access_token,
            Some(PROJECT),
            &prepared,
            signed.mutation(),
        )
        .await
        .unwrap()
        .outcome,
    );
    let response = result["responses"].as_array().unwrap().last().unwrap();
    let response_id = response["id"].as_str().unwrap();
    assert_eq!(response["origin"], "human_ui");
    let ReceiptOutcome::Terminal(Terminal::Failure {
        code,
        body: Some(ReceiptBody::Inline(fresh)),
    }) = apply(response_id).await
    else {
        panic!("a Human Request answer changed installation settings");
    };
    assert_eq!(code, "BACKUP_RETENTION_ANSWER_REFUSED");
    assert_eq!(fresh["details"]["reason"], "owner_settings_required");
    let settings = api::read(service, &f.owner.access_token, None, Method::RetentionGet)
        .await
        .unwrap();
    assert_eq!(settings["backup_keep_count"], 2);
    let confirmations: i64 =
        sqlx::query_scalar("SELECT count(*) FROM checklist.backup_retention_confirmations")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(confirmations, 0);
    json!({"foreign_answer":reason["details"]["reason"],"fresh_answer":fresh["details"]["reason"],"backup_keep_count":settings["backup_keep_count"]})
}

pub async fn run() -> Value {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let service = BackupRecords::new(f.store.clone(), f.service.clone());
    let (committed, first_error) = recovery(&f, &service).await;
    let consent = consent(&f, &service).await;
    let (retention, restore) = restore_and_retention(&f, &service).await;
    json!({"committed":committed,"first_error":first_error,"retention":retention,"consent":consent,"restore":restore})
}
