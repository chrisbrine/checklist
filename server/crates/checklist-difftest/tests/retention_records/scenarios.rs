use super::identity_fixture::{
    Fixture, OTHER_PROJECT, OWNER_ID, OWNER_PRINCIPAL, PROJECT, sign_command,
};
use checklist_api::retention_records as api;
use checklist_domain::{
    identity::Audience,
    retention_records::{ClosedPolicy, Method},
};
use checklist_store::{
    Error, Store,
    admission::{
        Access, Authorize, Caller, Command, CommandDigest, CommandOutcome, IssuerKind,
        OperationRun, OperationState, Receipt, ReceiptBody, ReceiptOutcome, RemovalScope, Scope,
        Terminal, TransactionWork,
    },
    queues::{Lease, WorkerLane},
    retention_records::{self as store, Retention},
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use tokio::sync::{Mutex, MutexGuard};
use uuid::Uuid;

// Serialize disposable fixtures in this gate.
static RETENTION_GATE: Mutex<()> = Mutex::const_new(());

// Only synthetic background-operation methods use this fixture policy.
// Real purge and archive admission below use signed owner challenges.
struct Runner;

impl Authorize for Runner {
    async fn authorize(
        &self,
        _: &mut PgConnection,
        caller: Caller<'_>,
        _: Scope<'_>,
        _: Access<'_>,
    ) -> Result<(), Error> {
        assert_eq!(caller.principal(), OWNER_PRINCIPAL);
        Ok(())
    }
}

fn caller() -> Caller<'static> {
    Caller::Issuer {
        principal: OWNER_PRINCIPAL,
        id: OWNER_ID,
        kind: IssuerKind::OwnerDevice,
        generation: 1,
        authority_epoch: 1,
    }
}

fn scope(project: &str) -> Scope<'_> {
    Scope::Project {
        id: project,
        grant_generation: 1,
    }
}

fn queued(receipt: Receipt) -> Uuid {
    let ReceiptOutcome::Operation(op) = receipt.outcome else {
        panic!("expected queued operation, got {:?}", receipt.outcome)
    };
    assert_eq!(op.state, OperationState::Queued);
    op.id
}

#[track_caller]
fn success(outcome: ReceiptOutcome) -> Value {
    let body = match outcome {
        ReceiptOutcome::Terminal(Terminal::Success(body)) => body,
        ReceiptOutcome::Operation(op) => match op.state {
            OperationState::Succeeded(body) => body,
            other => panic!("unexpected operation state {other:?}"),
        },
        other => panic!("unexpected outcome {other:?}"),
    };
    let ReceiptBody::Inline(data) = body else {
        panic!("expected inline fixture reply")
    };
    data
}

#[track_caller]
fn failure(outcome: ReceiptOutcome) -> String {
    match outcome {
        ReceiptOutcome::Operation(op) => match op.state {
            OperationState::Failed(Terminal::Failure { code, .. }) => code,
            other => panic!("unexpected operation state {other:?}"),
        },
        ReceiptOutcome::Terminal(Terminal::Failure { code, .. }) => code,
        other => panic!("unexpected outcome {other:?}"),
    }
}

async fn command(f: &Fixture, service: &Retention, method: Method, args: Value) -> ReceiptOutcome {
    command_with_finish_policy(f, service, method, args, &Runner).await
}

async fn command_with_finish_policy(
    f: &Fixture,
    service: &Retention,
    method: Method,
    args: Value,
    finish_policy: &impl Authorize,
) -> ReceiptOutcome {
    let signed = sign_command(f, method.name(), Some(PROJECT), &args).await;
    let first = api::submit(
        service,
        &f.owner.access_token,
        PROJECT,
        method,
        &args,
        signed.mutation(),
    )
    .await
    .unwrap();
    if !method.queued() {
        return first.outcome;
    }
    let operation = queued(first);
    let (lease, run) = start(f, PROJECT, operation).await;
    service
        .finish_queued(
            method,
            caller(),
            scope(PROJECT),
            &run,
            &lease,
            finish_policy,
        )
        .await
        .unwrap_or_else(|error| panic!("{} operation finish: {error:?}", method.name()));
    f.service
        .owner_receipt(
            &f.owner.access_token,
            Some(PROJECT),
            signed.mutation().command_id,
        )
        .await
        .unwrap()
        .outcome
}

async fn start(f: &Fixture, project: &str, id: Uuid) -> (Lease, OperationRun) {
    let lane = WorkerLane {
        kind: "operation",
        machine_id: None,
        owner: Uuid::new_v4(),
    };
    let mut leases = f.store.claim_jobs(&lane, 1).await.unwrap();
    let lease = leases.pop().unwrap();
    assert_eq!(lease.target_id, id.to_string());
    let run = f
        .store
        .start_operation(caller(), scope(project), id, &lease, &Runner)
        .await
        .unwrap();
    (lease, run)
}

async fn background(
    f: &Fixture,
    project: &str,
    removal_scope: RemovalScope,
) -> (Uuid, Lease, OperationRun) {
    background_with(
        f,
        project,
        removal_scope,
        "media_intake_preview",
        json!({"fixture":true}),
    )
    .await
}

async fn background_with(
    f: &Fixture,
    project: &str,
    removal_scope: RemovalScope,
    method: &str,
    intent: Value,
) -> (Uuid, Lease, OperationRun) {
    let proof = f
        .service
        .mint(&f.owner.access_token, Audience::Owner)
        .await
        .unwrap();
    let wire_id = proof.command_id.to_string();
    let cmd = Command {
        caller: caller(),
        scope: scope(project),
        method,
        wire_id: &wire_id,
        proof: Some(proof.proof()),
        digest: CommandDigest::from_normalized(method, Some(project), &intent).unwrap(),
        legacy_digest: None,
        removal_scope,
        removes_content: false,
    };
    let first = f
        .store
        .submit(&cmd, &Runner, async |_| {
            Ok(TransactionWork::new(CommandOutcome::Queue {
                intent: ReceiptBody::Inline(intent.clone()),
            }))
        })
        .await
        .unwrap();
    let id = queued(first);
    let (lease, run) = start(f, project, id).await;
    (id, lease, run)
}

async fn seed(f: &Fixture) {
    f.store.prepare_event_window().await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO checklist.project_work_fences(project_id) SELECT id FROM checklist.projects;
         INSERT INTO checklist.epics(project_id,id,key,revision,name) SELECT id,'epic','EP-1',1,'Fixture' FROM checklist.projects;
         INSERT INTO checklist.statuses(project_id,id,name,category,revision,sort_order)
             SELECT p.id,v.id,v.id,v.category,1,v.pos
             FROM checklist.projects p CROSS JOIN (VALUES ('open','queued',1),('done','done',2),('canceled','canceled',3))
                 v(id,category,pos);"
    ).execute(&f.pool).await.unwrap();
}

async fn ticket(f: &Fixture, id: &str, n: i32, status: &str, trashed: bool, age: i32) {
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,archived,trashed,
             created_at,updated_at,closed_at,close_activity_at)
         VALUES ($1,$2,'RT-'||$3::int,1,'epic',$4,'Synthetic ticket','ready',$5,$5,
               clock_timestamp()-$6*interval '24 hours',clock_timestamp()-$6*interval '24 hours',
               CASE WHEN $4<>'open' THEN clock_timestamp()-$6*interval '24 hours' END,
               CASE WHEN $4<>'open' THEN clock_timestamp()-$6*interval '24 hours' END)",
    ).bind(PROJECT).bind(id).bind(n).bind(status).bind(trashed).bind(age).execute(&f.pool).await.unwrap();
}

async fn note(f: &Fixture, id: &str, task: &str) {
    sqlx::query(
        "INSERT INTO checklist.messages(project_id,id,revision,task_id,author,author_kind,origin,kind,
             effective_audience,body,created_at)
         VALUES ($1,$2,1,$3,'fixture','system','historical','note','all','fixture note',clock_timestamp())",
    ).bind(PROJECT).bind(id).bind(task).execute(&f.pool).await.unwrap();
}

async fn scalar(f: &Fixture, sql: &'static str) -> bool {
    sqlx::query_scalar(sql).fetch_one(&f.pool).await.unwrap()
}

async fn payload(f: &Fixture, text: &str) -> Uuid {
    let key = Uuid::new_v4();
    let data = text.as_bytes();
    let parts: Vec<&[u8]> = data.chunks(256 * 1024).collect();
    let mut tx = f.pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.payloads(id,bytes,sha256,part_count) VALUES($1,$2,sha256($3),$4)",
    )
    .bind(key)
    .bind(data.len() as i64)
    .bind(data)
    .bind(parts.len() as i32)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.payload_parts(payload_id,ordinal,data)
        SELECT $1,part.ordinality-1,part.data FROM unnest($2::bytea[]) WITH ORDINALITY part(data,ordinality)")
        .bind(key).bind(parts).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    key
}

async fn background_receipt(
    f: &Fixture,
    project: &str,
    scope_kind: RemovalScope,
    terminal: Terminal,
) -> Uuid {
    let (id, lease, run) = background(f, project, scope_kind).await;
    f.store
        .finish_operation(
            caller(),
            scope(project),
            &run,
            &lease,
            &Runner,
            async |_| Ok(TransactionWork::new(terminal)),
        )
        .await
        .unwrap();
    id
}

pub async fn run() -> Value {
    let _serial = RETENTION_GATE.lock().await;
    let f = Fixture::new().await;
    seed(&f).await;
    let service = Retention::new(f.store.clone(), f.service.clone(), &[51; 32]);
    let purge = purge(&f, &service).await;
    let closed = closed(&f).await;
    let archive = archive(&f, &service).await;
    done_and_routine_retention(&f, &service).await;
    let preview_graph = paired_preview_graph(&f, &service).await;
    json!({"purge":purge,"archive":archive,"closed":closed,"preview_graph":preview_graph})
}

async fn paired_preview_graph(f: &Fixture, service: &Retention) -> Value {
    ticket(f, "paired-target", 20, "open", true, 0).await;
    ticket(f, "paired-local", 21, "open", false, 0).await;
    for id in [
        "paired-inline-note",
        "paired-linked-note",
        "paired-private-note",
    ] {
        note(f, id, "paired-target").await;
    }
    sqlx::raw_sql(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness)
         VALUES ('other-project','paired-foreign','RT-20',1,'epic','open','Foreign source','ready');
         INSERT INTO checklist.cleanup_previews(project_id,id,preview_id,task_id,revision,task_revision,
             settings_revision,plan_fingerprint,created_at,historical,details)
         SELECT 'project-identity',id,id,'paired-target',1,1,1,'fixture',clock_timestamp(),true,details
         FROM (VALUES ('paired-inline','{}'::jsonb),('paired-detached','{\"note_id\":\"paired-linked-note\"}'),
               ('paired-private','{}')) v(id,details);",
    ).execute(&f.pool).await.unwrap();
    let preview_args = json!({"task_id":"paired-target","expected_revision":1});
    let reviewed = success(command(f, service, Method::PurgePreview, preview_args.clone()).await);
    let deep = format!(
        "{}\"paired-private-note-longer\"{}",
        "[".repeat(128),
        "]".repeat(128)
    );
    let unrelated = payload(
        f,
        &format!(r#"{{"pad":"{}","deep":{deep}}}"#, "x".repeat(2_100_000)),
    )
    .await;
    let foreign = payload(f, r#"{"nested":[{"paired-detached":true}]}"#).await;
    sqlx::query(
        "INSERT INTO checklist.cleanup_previews(project_id,id,preview_id,task_id,revision,task_revision,
             settings_revision,plan_fingerprint,created_at,historical,details,payload_id)
         SELECT project,id,id,task,1,1,1,'fixture',clock_timestamp(),true,details,payload
         FROM (VALUES
            ('project-identity','paired-local-source','paired-local','{\"preview\":\"paired-inline\",\"note\":\"paired-inline-note\"}'::jsonb,NULL::uuid),
            ('other-project','paired-foreign-source','paired-foreign','{}',$1),
            ('other-project','paired-unrelated-source','paired-foreign','{}',$2)
         ) v(project,id,task,details,payload)",
    ).bind(foreign).bind(unrelated).execute(&f.pool).await.unwrap();

    let apply_args = |plan: &Value| json!({"task_id":"paired-target","expected_revision":1,"preview_digest":plan["digest"]});
    let stale = failure(command(f, service, Method::Purge, apply_args(&reviewed)).await);
    let revised = success(command(f, service, Method::PurgePreview, preview_args).await);
    let applied = success(command(f, service, Method::Purge, apply_args(&revised)).await);
    let remaining: Vec<String> = sqlx::query_scalar(
        "SELECT id::text FROM checklist.cleanup_previews WHERE task_id='paired-target'
         UNION ALL SELECT id::text FROM checklist.messages WHERE task_id='paired-target'
         ORDER BY 1",
    )
    .fetch_all(&f.pool)
    .await
    .unwrap();
    json!({
        "stale":stale, "removed":applied["counts"]["removed_records"],
        "shared":applied["counts"]["retained_shared_records"],
        "record_counts":revised["impact"]["record_counts"], "kept":remaining,
        "counts_match":applied["counts"]["removed_records"]==revised["impact"]["removed_record_count"]
            && applied["counts"]["retained_shared_records"]==revised["impact"]["shared_record_count"],
    })
}

async fn purge(f: &Fixture, service: &Retention) -> Value {
    ticket(f, "purge-ticket", 1, "open", true, 0).await;
    ticket(f, "dependent", 2, "open", false, 0).await;
    note(f, "private-note", "purge-ticket").await;
    sqlx::raw_sql(
        "INSERT INTO checklist.relations(project_id,id,revision,source_task_id,target_task_id,relation,required,state)
           VALUES ('project-identity','incoming',1,'dependent','purge-ticket','depends_on',true,'active');
         INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,details) VALUES
           ('shared-evidence','project-identity','purge-ticket','checkpoint',1,'{}'),
           ('dependent-evidence','project-identity','dependent','checkpoint',1,'{\"shared\":\"shared-evidence\"}');
         INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability,size,details)
           VALUES ('project-identity','external',1,'purge-ticket','fixture.txt','reference','available',12,'{}');",
    ).execute(&f.pool).await.unwrap();
    let first = success(
        command(
            f,
            service,
            Method::PurgePreview,
            json!({"task_id":"purge-ticket","expected_revision":1}),
        )
        .await,
    );
    note(f, "late-note", "purge-ticket").await;
    let stale = failure(command(f,service,Method::Purge,json!({"task_id":"purge-ticket","expected_revision":1,"preview_digest":first["digest"]})).await);

    sqlx::query(
        "INSERT INTO checklist.human_requests
          (project_id,id,revision,requester_kind,requester_label,form_revision,task_id,blocking,state,created_at,updated_at,form)
         VALUES ($1,'purge-pending',1,'system','fixture',1,'purge-ticket',true,'open',clock_timestamp(),clock_timestamp(),'{}')",
    ).bind(PROJECT).execute(&f.pool).await.unwrap();
    let pending = failure(
        command(
            f,
            service,
            Method::PurgePreview,
            json!({"task_id":"purge-ticket","expected_revision":1}),
        )
        .await,
    );
    sqlx::query("UPDATE checklist.human_requests SET state='answered' WHERE id='purge-pending'")
        .execute(&f.pool)
        .await
        .unwrap();

    let private_code = "FIXTURE_PRIVATE_ERROR";
    let private_error = || Terminal::Failure {
        code: private_code.into(),
        body: Some(ReceiptBody::Inline(json!({"summary":"no named ID"}))),
    };
    let scoped_error = background_receipt(f, PROJECT, RemovalScope::Project, private_error()).await;
    let store_error =
        background_receipt(f, OTHER_PROJECT, RemovalScope::Store, private_error()).await;
    let foreign_error =
        background_receipt(f, OTHER_PROJECT, RemovalScope::Project, private_error()).await;

    let large_value = format!(r#"{{"fixture":"{}"}}"#, "x".repeat(4 * 1024 * 1024));
    let large = payload(f, &large_value).await;
    let large_result = || Terminal::Success(ReceiptBody::Payload(large));
    let scoped_large = background_receipt(f, PROJECT, RemovalScope::Project, large_result()).await;
    let foreign_large =
        background_receipt(f, OTHER_PROJECT, RemovalScope::Project, large_result()).await;

    let exact_payload = payload(f, r#"{"nested":[{"private-note":0}]}"#).await;
    let unrelated_payload = payload(f, r#"{"nested":[{"private-note-longer":0}]}"#).await;
    let matching_snapshot = Uuid::new_v4();
    let unrelated_snapshot = Uuid::new_v4();
    for (id, key) in [
        (matching_snapshot, exact_payload),
        (unrelated_snapshot, unrelated_payload),
    ] {
        sqlx::query("INSERT INTO checklist.query_snapshots(id,scope_sha256,query_sha256,expires_at,payload_id)
            VALUES ($1,sha256('scope'::bytea),sha256('query'::bytea),clock_timestamp()+interval '30 minutes',$2)")
            .bind(id).bind(key).execute(&f.pool).await.unwrap();
    }
    sqlx::query(
        "INSERT INTO checklist.commands
          (principal,command_id,method,legacy_digest,state,payload_id,semantic_committed)
          VALUES ('fixture-import','chunk-key','historical','hash','succeeded',$1,true)",
    )
    .bind(exact_payload)
    .execute(&f.pool)
    .await
    .unwrap();
    let (named_id, named_lease, named_run) = background_with(
        f,
        OTHER_PROJECT,
        RemovalScope::Store,
        "media_intake_preview",
        json!({"input_attachment":"private-note"}),
    )
    .await;
    let (scoped_id, scoped_lease, scoped_run) = background(f, PROJECT, RemovalScope::Project).await;
    let (store_id, store_lease, store_run) =
        background(f, OTHER_PROJECT, RemovalScope::Store).await;
    let (foreign_id, foreign_lease, foreign_run) =
        background(f, OTHER_PROJECT, RemovalScope::Project).await;

    sqlx::query(
        "INSERT INTO checklist.commands
           (principal,command_id,method,legacy_digest,state,result,semantic_committed,protected_refcount)
         VALUES ('fixture-import','exact-key','historical','hash','succeeded','{\"nested\":[{\"private-note\":0}]}',true,1),
                ('fixture-import','substring','historical','hash','succeeded','{\"note\":\"private-note-old\"}',true,0)",
    ).execute(&f.pool).await.unwrap();
    let protected = failure(
        command(
            f,
            service,
            Method::PurgePreview,
            json!({"task_id":"purge-ticket","expected_revision":1}),
        )
        .await,
    );
    assert_eq!(protected, "PURGE_RECEIPT_PROTECTED");
    sqlx::query("UPDATE checklist.commands SET protected_refcount=0 WHERE command_id='exact-key'")
        .execute(&f.pool)
        .await
        .unwrap();
    let preview = success(
        command(
            f,
            service,
            Method::PurgePreview,
            json!({"task_id":"purge-ticket","expected_revision":1}),
        )
        .await,
    );
    let result = success(command(f,service,Method::Purge,json!({"task_id":"purge-ticket","expected_revision":1,"preview_digest":preview["digest"]})).await);
    let task = result["task"].as_object().unwrap();
    assert_eq!(task.len(), 10);
    let purge_preview_retired = scalar(f,"SELECT count(*)>=1 FROM checklist.commands WHERE method='task_purge_preview' AND state='expired' AND result IS NULL AND payload_id IS NULL").await;
    let exact = scalar(f,"SELECT state='expired' AND digest IS NULL AND legacy_digest='hash' AND result IS NULL FROM checklist.commands WHERE command_id='exact-key'").await;
    assert!(
        exact
            && scalar(
                f,
                "SELECT state='succeeded' FROM checklist.commands WHERE command_id='substring'"
            )
            .await
    );
    let retired = scalar(f,"SELECT count(*)=2 FROM checklist.commands WHERE receipt_kind='operation_error' AND outcome_code='FIXTURE_PRIVATE_ERROR' AND state='expired' AND result IS NULL").await;
    assert!(retired && purge_preview_retired);

    for (project, id) in [
        (PROJECT, scoped_error),
        (OTHER_PROJECT, store_error),
        (PROJECT, scoped_large),
    ] {
        assert!(matches!(
            f.store
                .operation_get(caller(), scope(project), id, &Runner)
                .await,
            Err(Error::ResultExpired)
        ));
    }
    assert!(matches!(
        f.store
            .operation_get(caller(), scope(OTHER_PROJECT), foreign_error, &Runner)
            .await
            .unwrap()
            .state,
        OperationState::Failed(_)
    ));
    assert!(matches!(
        f.store
            .operation_get(caller(), scope(OTHER_PROJECT), foreign_large, &Runner)
            .await
            .unwrap()
            .state,
        OperationState::Succeeded(_)
    ));
    assert!(scalar(f,"SELECT state='expired' AND payload_id IS NULL FROM checklist.commands WHERE command_id='chunk-key'").await);
    let remaining: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM checklist.query_snapshots ORDER BY id")
            .fetch_all(&f.pool)
            .await
            .unwrap();
    assert_eq!(remaining, vec![unrelated_snapshot]);

    let named_finish = f
        .store
        .finish_operation(
            caller(),
            scope(OTHER_PROJECT),
            &named_run,
            &named_lease,
            &Runner,
            async |_| panic!("a retired named preview cannot reach its callback"),
        )
        .await;
    assert!(matches!(
        named_finish,
        Err(Error::LeaseLost | Error::ResultExpired)
    ));
    assert!(matches!(
        f.store
            .operation_get(caller(), scope(OTHER_PROJECT), named_id, &Runner)
            .await,
        Err(Error::ResultExpired)
    ));
    assert!(sqlx::query_scalar::<_,bool>("SELECT intent IS NULL AND intent_payload_id IS NULL FROM checklist.operations WHERE id=$1")
        .bind(named_id).fetch_one(&f.pool).await.unwrap());
    for (project, id, lease, run, expired) in [
        (PROJECT, scoped_id, scoped_lease, scoped_run, true),
        (OTHER_PROJECT, store_id, store_lease, store_run, true),
        (OTHER_PROJECT, foreign_id, foreign_lease, foreign_run, false),
    ] {
        let finish = f
            .store
            .finish_operation(
                caller(),
                scope(project),
                &run,
                &lease,
                &Runner,
                async |_| {
                    Ok(TransactionWork::new(Terminal::Success(
                        ReceiptBody::Inline(json!({"published":true})),
                    )))
                },
            )
            .await;
        let observed = f
            .store
            .operation_get(caller(), scope(project), id, &Runner)
            .await;
        if expired {
            assert!(matches!(finish, Err(Error::ResultExpired)));
            assert!(matches!(observed, Err(Error::ResultExpired)));
        } else {
            finish.unwrap();
            assert!(matches!(
                observed.unwrap().state,
                OperationState::Succeeded(_)
            ));
        }
    }
    json!({"stale":stale,"pending":pending,"minimal_tombstone":task["title"]=="Purged ticket",
        "private_records_removed":scalar(f,"SELECT NOT EXISTS(SELECT FROM checklist.messages WHERE task_id='purge-ticket')").await,
        "incoming_preserved":scalar(f,"SELECT EXISTS(SELECT FROM checklist.relations WHERE id='incoming')").await,
        "shared_preserved":scalar(f,"SELECT EXISTS(SELECT FROM checklist.workflow_records WHERE id='shared-evidence')").await,
        "external_not_targeted":result["byte_deletion"]["selected_logical_original_bytes"]==0,
        "old_receipt_retired":purge_preview_retired, "publication_barriers":[true,true,false]})
}

async fn archive(f: &Fixture, service: &Retention) -> Value {
    let object = archive_original(f, service).await;
    let args = json!({"task_id":"archive-ticket"});
    let preview = success(command(f, service, Method::ArchivePreview, args.clone()).await);
    assert_eq!(preview["attachment_ids"], json!(["live-managed-original"]));
    assert_eq!(preview["clean_bytes"], 8);
    sqlx::query("UPDATE checklist.objects SET hold=true WHERE id=$1")
        .bind(object)
        .execute(&f.pool)
        .await
        .unwrap();
    let archive_args = json!({"task_id":"archive-ticket","expected_revision":1,"cleanup":true,
        "cleanup_preview_id":preview["cleanup_preview_id"]});
    let stale =
        failure(command(f, service, Method::ArchiveWithCleanup, archive_args.clone()).await);
    assert_eq!(stale, "CLEANUP_PREVIEW_REQUIRED");
    assert!(
        scalar(
            f,
            "SELECT NOT archived FROM checklist.tickets WHERE id='archive-ticket'"
        )
        .await
    );
    sqlx::query("UPDATE checklist.objects SET hold=false WHERE id=$1")
        .bind(object)
        .execute(&f.pool)
        .await
        .unwrap();
    let repeat = success(command(f, service, Method::ArchivePreview, args).await);
    assert_eq!(repeat["cleanup_preview_id"], preview["cleanup_preview_id"]);
    let applied = success(command(f, service, Method::ArchiveWithCleanup, archive_args).await);
    let job = applied["cleanup_job"]["id"].as_str().unwrap();
    let mut tx = f.pool.begin().await.unwrap();
    assert!(
        store::recheck_archive_item(&mut tx, PROJECT, job, object, None)
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();
    archive_admission_ready(f, job, object).await;
    sqlx::query(
        "INSERT INTO checklist.workflow_records(id,project_id,family,revision,details)
        VALUES ('new-foreign-user',$1,'source_capture',1,jsonb_build_object('artifact',$2::text))",
    )
    .bind(OTHER_PROJECT)
    .bind(object.to_string())
    .execute(&f.pool)
    .await
    .unwrap();
    let mut tx = f.pool.begin().await.unwrap();
    assert!(matches!(
        store::recheck_archive_item(&mut tx, PROJECT, job, object, None).await,
        Err(Error::RetentionUnproved)
    ));
    tx.rollback().await.unwrap();
    sqlx::query("UPDATE checklist.workflow_records SET details='{}' WHERE id='new-foreign-user'")
        .execute(&f.pool)
        .await
        .unwrap();
    let mut tx = f.pool.begin().await.unwrap();
    assert_eq!(
        store::recheck_archive_item(&mut tx, PROJECT, job, object, None)
            .await
            .unwrap()
            .object_id,
        object
    );
    tx.rollback().await.unwrap();

    let canceled = success(
        command(
            f,
            service,
            Method::CleanupCancel,
            json!({"cleanup_job_id":job,"expected_revision":1}),
        )
        .await,
    );
    assert_eq!(canceled["items"][0]["state"], "canceled");
    let mut tx = f.pool.begin().await.unwrap();
    assert!(
        store::recheck_archive_item(&mut tx, PROJECT, job, object, None)
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();
    let count = canceled["selected_logical_original_bytes"]
        .as_i64()
        .unwrap();
    json!({"selected_bytes":count,"stale":stale,"canceled":canceled["state"]=="canceled",
        "original_preserved":scalar(f,"SELECT state='available' FROM checklist.objects WHERE ticket_id='archive-ticket'").await,
        "external_excluded":canceled["items"].as_array().unwrap().len()==1})
}

async fn archive_original(f: &Fixture, service: &Retention) -> Uuid {
    ticket(f, "archive-ticket", 3, "open", false, 0).await;
    let settings = json!({"expected_revision":1,"settings_revision":1,"archive_storage":{
        "preset":"clean_large_managed_on_archive","large_original_bytes":1,"retained_budget_bytes":0}});
    success(command(f, service, Method::ArchiveSettings, settings).await);
    let object = Uuid::new_v4();
    for (id, mode) in [
        ("live-managed-original", "managed"),
        ("external-archive", "reference"),
    ] {
        sqlx::query(
            "INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability,size,sha256)
             VALUES ($1,$2,1,'archive-ticket','fixture.txt',$3,'available',8,sha256('fixture'::bytea))"
        ).bind(PROJECT).bind(id).bind(mode).execute(&f.pool).await.unwrap();
    }
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,
         object_key,display_name,size,sha256,state,created_at,updated_at)
         VALUES ($1,$1,$2,'archive-ticket','attachment_original',1,1,'fixture','fixture/original','fixture',8,
                 sha256('fixture'::bytea),'available',clock_timestamp(),clock_timestamp())",
    ).bind(object).bind(PROJECT).execute(&f.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.object_references VALUES ($1,'attachment','live-managed-original','original',$2,'archive-ticket',true)",
    ).bind(object).bind(PROJECT).execute(&f.pool).await.unwrap();
    object
}

async fn archive_admission_ready(f: &Fixture, job: &str, object: Uuid) {
    sqlx::query(
        "UPDATE checklist.storage_jobs SET details=jsonb_set(details::jsonb,'{not_before}',
        to_jsonb(clock_timestamp()-interval '1 second')) WHERE id=$1",
    )
    .bind(job)
    .execute(&f.pool)
    .await
    .unwrap();
    let proof = "fixture-backup";
    sqlx::query("INSERT INTO checklist.backup_generations(id,revision,state,created_at,completed_at,verified_at,cleanup_proof_order)
        VALUES ($1,1,'complete',clock_timestamp(),clock_timestamp(),clock_timestamp(),1)")
        .bind(proof).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.backup_objects(backup_id,object_id,sha256,size,locator,verified_at)
        SELECT $1,id,sha256,size,'fixture/backup',clock_timestamp() FROM checklist.objects WHERE id=$2")
        .bind(proof).bind(object).execute(&f.pool).await.unwrap();
}

async fn closed(f: &Fixture) -> Value {
    for (id, n, status, trashed, age) in [
        ("aged", 4, "done", false, 5),
        ("recent", 5, "canceled", false, 2),
        ("old-open", 6, "open", true, 20),
        ("old-note", 7, "done", false, 7),
        ("pending-check", 8, "done", false, 8),
    ] {
        ticket(f, id, n, status, trashed, age).await;
    }
    note(f, "activity", "old-note").await;
    sqlx::query(
        "INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,state,details)
         VALUES ('pending-exec',$1,'pending-check','source_execution',1,'running','{}')",
    ).bind(PROJECT).execute(&f.pool).await.unwrap();
    let mut tx = f.pool.begin().await.unwrap();
    store::save_closed_policy(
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
    let due = store::due_tickets(&f.store, PROJECT, None).await.unwrap();
    assert_eq!(
        due.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        ["aged", "pending-check"]
    );
    for row in due {
        let outcome = store::closed_turn(&f.store, PROJECT, &row.id)
            .await
            .unwrap();
        if row.id == "aged" {
            assert_eq!(outcome["task"]["purged"], true, "{outcome}");
        }
    }
    json!({"aged_purged":scalar(f,"SELECT purged FROM checklist.tickets WHERE id='aged'").await,
        "recent_kept":scalar(f,"SELECT NOT purged FROM checklist.tickets WHERE id='recent'").await,
        "open_kept":scalar(f,"SELECT NOT purged FROM checklist.tickets WHERE id='old-open'").await,
        "note_resets_age":scalar(f,"SELECT NOT purged FROM checklist.tickets WHERE id='old-note'").await,
        "pending_check_kept":scalar(f,"SELECT NOT purged FROM checklist.tickets WHERE id='pending-check'").await})
}

async fn done_and_routine_retention(f: &Fixture, service: &Retention) {
    ticket(f, "done-evidence", 9, "done", false, 0).await;
    let mut tx = f.pool.begin().await.unwrap();
    store::save_closed_policy(&mut tx, PROJECT, ClosedPolicy::default())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let object = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,
         object_key,display_name,size,sha256,state,created_at,updated_at)
         VALUES ($1,$1,$2,'done-evidence','source_capture',1,1,'fixture','fixture/capture','fixture',8,
                 sha256('fixture'::bytea),'available',clock_timestamp(),clock_timestamp())",
    ).bind(object).bind(PROJECT).execute(&f.pool).await.unwrap();

    let list_args = json!({"limit":1});
    let list = api::read(
        service,
        &f.owner.access_token,
        PROJECT,
        Method::CleanupReceipts,
        &list_args,
    )
    .await
    .unwrap();
    let old_cursor = list["next_cursor"].as_str().unwrap();
    assert!(list["first_pass_receipt_id"].is_string());
    let held = store::closed_turn(&f.store, PROJECT, "done-evidence")
        .await
        .unwrap();
    assert_eq!(held["state"], "completed", "Done evidence outcome: {held}");
    let same_route = |args| {
        api::read(
            service,
            &f.owner.access_token,
            PROJECT,
            Method::CleanupReceipts,
            args,
        )
    };
    let stale_args = json!({"limit":1,"cursor":old_cursor});
    assert_eq!(
        same_route(&stale_args).await.unwrap_err().code(),
        "CURSOR_RESET"
    );
    let page = same_route(&list_args).await.unwrap();
    let receipt = page["receipts"][0]["id"].as_str().unwrap();
    let object_args = json!({"receipt_id":receipt,"section":"objects"});
    let page = same_route(&object_args).await.unwrap();
    assert_eq!(
        page["objects"][0]["object"]["object_id"],
        object.to_string()
    );
    let id = held["id"].as_str().unwrap();
    assert_eq!(
        held["summary"]["retained_reasons"]["backup_required"]["count"],
        1
    );
    assert!(
        scalar(
            f,
            "SELECT NOT purged FROM checklist.tickets WHERE id='done-evidence'"
        )
        .await
    );
    assert_eq!(
        store::closed_turn(&f.store, PROJECT, "done-evidence")
            .await
            .unwrap()["state"],
        "skipped"
    );

    sqlx::query("INSERT INTO checklist.backup_generations(id,revision,state,created_at,completed_at,verified_at,cleanup_proof_order)
        VALUES ('newer-backup',1,'complete',clock_timestamp(),clock_timestamp(),clock_timestamp(),2)")
        .execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.backup_objects(backup_id,object_id,sha256,size,locator,verified_at)
        SELECT 'newer-backup',id,sha256,size,'fixture/done-copy',clock_timestamp() FROM checklist.objects WHERE id=$1")
        .bind(object).execute(&f.pool).await.unwrap();
    assert_eq!(
        store::requeue_backup_waiters(&f.store, 2, 16)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        store::requeue_backup_waiters(&f.store, 2, 16)
            .await
            .unwrap(),
        0
    );

    let mut tx = f.pool.begin().await.unwrap();
    assert_eq!(
        store::recheck_ticket_item(&mut tx, PROJECT, id, object, None)
            .await
            .unwrap()
            .object_id,
        object
    );
    tx.rollback().await.unwrap();
    sqlx::query("UPDATE checklist.tickets SET status_id='open',closed_at=NULL,revision=revision+1 WHERE id='done-evidence'")
        .execute(&f.pool).await.unwrap();
    let mut tx = f.pool.begin().await.unwrap();
    assert!(matches!(
        store::recheck_ticket_item(&mut tx, PROJECT, id, object, None).await,
        Err(Error::RetentionUnproved)
    ));
    tx.rollback().await.unwrap();
    assert!(
        scalar(
            f,
            "SELECT state='available' FROM checklist.objects WHERE ticket_id='done-evidence'"
        )
        .await
    );
}

async fn regression_fixture() -> (MutexGuard<'static, ()>, Fixture, Retention) {
    let serial = RETENTION_GATE.lock().await;
    let f = Fixture::new().await;
    seed(&f).await;
    let service = Retention::new(f.store.clone(), f.service.clone(), &[51; 32]);
    (serial, f, service)
}

#[tokio::test]
async fn closed_ticket_with_unknown_change_time_is_kept() {
    let (_serial, f, _) = regression_fixture().await;
    ticket(&f, "unknown-change", 1, "canceled", false, 40).await;
    sqlx::query("UPDATE checklist.tickets SET updated_at=NULL WHERE id='unknown-change'")
        .execute(&f.pool)
        .await
        .unwrap();
    let mut tx = f.pool.begin().await.unwrap();
    store::save_closed_policy(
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

    assert!(
        store::due_tickets(&f.store, PROJECT, None)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store::closed_turn(&f.store, PROJECT, "unknown-change")
            .await
            .unwrap()["state"],
        "skipped"
    );
    assert!(
        scalar(
            &f,
            "SELECT NOT purged FROM checklist.tickets WHERE id='unknown-change'"
        )
        .await
    );
}

async fn archive_preview(f: &Fixture, service: &Retention) -> Value {
    success(
        command(
            f,
            service,
            Method::ArchivePreview,
            json!({"task_id":"archive-ticket"}),
        )
        .await,
    )
}

async fn confirm_archive(
    f: &Fixture,
    service: &Retention,
    revision: i64,
    preview: &Value,
) -> ReceiptOutcome {
    command(
        f,
        service,
        Method::ArchiveWithCleanup,
        json!({
            "task_id":"archive-ticket","expected_revision":revision,"cleanup":true,
            "cleanup_preview_id":preview["cleanup_preview_id"],
        }),
    )
    .await
}

#[tokio::test]
async fn archive_preview_and_cleanup_succeed_after_an_unrelated_commit() {
    let (_serial, f, service) = regression_fixture().await;
    let object = archive_original(&f, &service).await;
    let run = async |method: Method, args: Value| {
        let signed = sign_command(&f, method.name(), Some(PROJECT), &args).await;
        let receipt = api::submit(
            &service,
            &f.owner.access_token,
            PROJECT,
            method,
            &args,
            signed.mutation(),
        )
        .await
        .unwrap();
        let (lease, run) = start(&f, PROJECT, queued(receipt)).await;
        while_unrelated_commits(
            &f,
            service.finish_queued(method, caller(), scope(PROJECT), &run, &lease, &Runner),
        )
        .await
        .unwrap();
        success(
            f.service
                .owner_receipt(
                    &f.owner.access_token,
                    Some(PROJECT),
                    signed.mutation().command_id,
                )
                .await
                .unwrap()
                .outcome,
        )
    };
    let preview = run(Method::ArchivePreview, json!({"task_id":"archive-ticket"})).await;
    assert_eq!(preview["attachment_ids"], json!(["live-managed-original"]));
    let applied = run(
        Method::ArchiveWithCleanup,
        json!({"task_id":"archive-ticket","expected_revision":1,"cleanup":true,
               "cleanup_preview_id":preview["cleanup_preview_id"]}),
    )
    .await;
    assert_eq!(applied["task"]["archived"], true);
    let queued_object: Uuid =
        sqlx::query_scalar("SELECT object_id FROM checklist.storage_job_items WHERE job_id=$1")
            .bind(applied["cleanup_job"]["id"].as_str().unwrap())
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(queued_object, object);
}

#[tokio::test]
async fn archive_preview_and_admission_use_the_active_attachment() {
    let (_serial, f, service) = regression_fixture().await;
    let object = archive_original(&f, &service).await;
    sqlx::raw_sql(
        "UPDATE checklist.attachments SET revision=7 WHERE id='live-managed-original';
         INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability,size,sha256,unlinked)
         VALUES ('project-identity','inactive-original',99,'archive-ticket','inactive.txt',
                 'managed','available',8,sha256('fixture'::bytea),true)"
    ).execute(&f.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.object_references VALUES
         ($1,'attachment','inactive-original','original',$2,'archive-ticket',false)",
    )
    .bind(object)
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();

    let preview = archive_preview(&f, &service).await;
    assert_eq!(preview["attachment_ids"], json!(["live-managed-original"]));
    assert_eq!(preview["clean_bytes"], 8);
    let applied = success(confirm_archive(&f, &service, 1, &preview).await);
    let job = applied["cleanup_job"]["id"].as_str().unwrap();
    archive_admission_ready(&f, job, object).await;
    let hash: String = sqlx::query_scalar("SELECT encode(sha256('fixture'::bytea),'hex')")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let exact = json!({
        "object_id":object,"revision":1,"size":8,"sha256":hash,"kind":"attachment_original",
        "attachment_id":"live-managed-original","attachment_revision":7,"reason":null,
    });
    let queued: Value = sqlx::query_scalar(
        "SELECT descriptor::jsonb FROM checklist.storage_job_items WHERE job_id=$1 AND object_id=$2"
    ).bind(job).bind(object).fetch_one(&f.pool).await.unwrap();
    assert_eq!(queued, exact);
    let mut tx = f.pool.begin().await.unwrap();
    let admitted = store::recheck_archive_item(&mut tx, PROJECT, job, object, None)
        .await
        .unwrap();
    assert_eq!(serde_json::to_value(admitted).unwrap(), exact);
    tx.rollback().await.unwrap();

    foreign_preview_ticket(&f).await;
    let body = payload(&f, &json!({"object_id":object}).to_string()).await;
    sqlx::query(
        "INSERT INTO checklist.cleanup_previews(project_id,id,preview_id,task_id,revision,task_revision,
          settings_revision,plan_fingerprint,created_at,historical,details,payload_id)
         VALUES ($1,'source-preview','source-token','preview-source-ticket',1,1,1,'fixture',
                 clock_timestamp(),true,'{}',$2)",
    )
    .bind(OTHER_PROJECT)
    .bind(body)
    .execute(&f.pool)
    .await
    .unwrap();
    let mut tx = f.pool.begin().await.unwrap();
    assert!(matches!(
        store::recheck_archive_item(&mut tx, PROJECT, job, object, None).await,
        Err(Error::RetentionUnproved)
    ));
    tx.rollback().await.unwrap();
}

async fn purge_preview(f: &Fixture, service: &Retention) -> ReceiptOutcome {
    command(
        f,
        service,
        Method::PurgePreview,
        json!({"task_id":"regression-purge","expected_revision":1}),
    )
    .await
}

async fn confirm_purge(f: &Fixture, service: &Retention, preview: &Value) -> ReceiptOutcome {
    command(
        f,
        service,
        Method::Purge,
        json!({
            "task_id":"regression-purge","expected_revision":1,"preview_digest":preview["digest"],
        }),
    )
    .await
}

#[tokio::test]
async fn unknown_delivery_blocks_purge_with_or_without_attempt_evidence() {
    let (_serial, f, service) = regression_fixture().await;
    ticket(&f, "regression-purge", 1, "open", true, 0).await;
    note(&f, "unresolved-note", "regression-purge").await;
    let before_delivery = success(purge_preview(&f, &service).await);
    sqlx::query(
        "INSERT INTO checklist.deliveries(project_id,id,revision,message_id,recipient_session_id,
             recipient_generation,state,created_at,external_outcome)
         VALUES ($1,'unresolved-delivery',1,'unresolved-note','historical-recipient',1,
             'quarantined',clock_timestamp(),'unknown')",
    )
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();

    assert_eq!(failure(purge_preview(&f, &service).await), "CLAIM_CONFLICT");
    assert_eq!(
        failure(confirm_purge(&f, &service, &before_delivery).await),
        "CLAIM_CONFLICT"
    );
    sqlx::raw_sql(
        "UPDATE checklist.deliveries SET external_outcome='delivered' WHERE id='unresolved-delivery';
         WITH job AS (
             INSERT INTO checklist.worker_jobs(id,kind,dedupe_key,project_id,target_id,state,available_at)
             VALUES (gen_random_uuid(),'delivery_push','unresolved-fixture','project-identity',
                     'unresolved-delivery','complete',clock_timestamp()) RETURNING id
         )
         INSERT INTO checklist.delivery_effect_attempts(project_id,delivery_id,ordinal,intent_id,
             job_id,lease_epoch,recipient_generation,admitted_at,outcome)
         SELECT 'project-identity','unresolved-delivery',0,gen_random_uuid(),id,1,1,
             clock_timestamp(),'unknown' FROM job"
    ).execute(&f.pool).await.unwrap();

    assert_eq!(failure(purge_preview(&f, &service).await), "CLAIM_CONFLICT");
    assert!(
        scalar(
            &f,
            "SELECT EXISTS(SELECT FROM checklist.deliveries WHERE id='unresolved-delivery')
        AND EXISTS(SELECT FROM checklist.messages WHERE id='unresolved-note')"
        )
        .await
    );
    sqlx::query("UPDATE checklist.delivery_effect_attempts SET outcome='delivered' WHERE delivery_id='unresolved-delivery'")
        .execute(&f.pool).await.unwrap();
    let preview = success(purge_preview(&f, &service).await);
    assert_eq!(
        success(confirm_purge(&f, &service, &preview).await)["task"]["purged"],
        true
    );
}

#[tokio::test]
async fn current_archive_preview_remains_usable_after_thirty_minutes() {
    let (_serial, f, service) = regression_fixture().await;
    archive_original(&f, &service).await;
    let preview = archive_preview(&f, &service).await;
    sqlx::query(
        "UPDATE checklist.cleanup_previews
         SET created_at=created_at-interval '31 minutes',expires_at=expires_at-interval '31 minutes'
         WHERE preview_id=$1",
    )
    .bind(preview["cleanup_preview_id"].as_str())
    .execute(&f.pool)
    .await
    .unwrap();

    let applied = success(confirm_archive(&f, &service, 1, &preview).await);
    assert_eq!(applied["cleanup_job"]["state"], "queued");
}

#[tokio::test]
async fn stale_and_day_old_native_previews_remain_unusable() {
    let (_serial, f, service) = regression_fixture().await;
    archive_original(&f, &service).await;
    let stale = archive_preview(&f, &service).await;
    sqlx::query("UPDATE checklist.tickets SET revision=2 WHERE id='archive-ticket'")
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        failure(confirm_archive(&f, &service, 2, &stale).await),
        "CLEANUP_PREVIEW_REQUIRED"
    );
    let current = archive_preview(&f, &service).await;
    let id = current["cleanup_preview_id"].as_str().unwrap();
    sqlx::query(
        "UPDATE checklist.cleanup_previews SET created_at=created_at-interval '23 hours',
          expires_at=expires_at-interval '23 hours' WHERE preview_id=$1",
    )
    .bind(id)
    .execute(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        archive_preview(&f, &service).await["cleanup_preview_id"],
        id
    );

    sqlx::query(
        "UPDATE checklist.cleanup_previews SET created_at=created_at-interval '2 hours',
         expires_at=expires_at-interval '2 hours' WHERE preview_id=$1",
    )
    .bind(id)
    .execute(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        failure(confirm_archive(&f, &service, 2, &current).await),
        "CLEANUP_PREVIEW_REQUIRED"
    );
    let (retired, next) = store::retire_cleanup_previews(&f.store, PROJECT, None)
        .await
        .unwrap();
    assert_eq!(retired, 2);
    let (retired, end) = store::retire_cleanup_previews(&f.store, PROJECT, next.as_deref())
        .await
        .unwrap();
    assert_eq!((retired, end), (0, None));
    assert!(scalar(&f, "SELECT count(*)=0 FROM checklist.cleanup_previews").await);
}

#[tokio::test]
async fn purge_review_covers_cleanup_preview_content_and_shared_references() {
    let (_serial, f, service) = regression_fixture().await;
    ticket(&f, "regression-purge", 1, "open", true, 0).await;
    let initial = success(purge_preview(&f, &service).await);
    sqlx::query(
        "INSERT INTO checklist.cleanup_previews(project_id,id,preview_id,task_id,revision,task_revision,
          settings_revision,plan_fingerprint,created_at,expires_at,historical,details)
         SELECT $1,v.id,v.preview_id,'regression-purge',1,1,1,'fixture',
           clock_timestamp(),clock_timestamp()+interval '24 hours',v.historical,'{}'
         FROM (VALUES ('late-preview','late-preview',false),('shared-preview','share-token',true))
           v(id,preview_id,historical)"
    ).bind(PROJECT).execute(&f.pool).await.unwrap();
    assert_eq!(
        failure(confirm_purge(&f, &service, &initial).await),
        "PURGE_PREVIEW_STALE"
    );

    sqlx::raw_sql(
        "INSERT INTO checklist.workflow_records(id,project_id,family,revision,details)
         VALUES ('independent','other-project','checkpoint',1,'{\"preview\":\"share-token\"}');
         INSERT INTO checklist.storage_jobs
             (id,project_id,task_id,revision,kind,state,created_at,updated_at,details,summary)
         VALUES ('shared-job','project-identity','regression-purge',1,'archive_cleanup','canceled',
                 clock_timestamp(),clock_timestamp(),'{\"cleanup_preview_id\":\"share-token\"}','{}'),
                ('late-job','project-identity','regression-purge',1,'archive_cleanup','completed',
                 clock_timestamp(),clock_timestamp(),'{\"cleanup_preview_id\":\"late-preview\"}','{}');
         UPDATE checklist.cleanup_previews SET applied_job_id='shared-job' WHERE id='shared-preview';
         UPDATE checklist.cleanup_previews SET applied_job_id='late-job' WHERE id='late-preview';"
    ).execute(&f.pool).await.unwrap();
    note(&f, "preview-dependency", "regression-purge").await;
    let body = payload(&f, "{\"note_id\":\"preview-dependency\"}").await;
    sqlx::query("UPDATE checklist.cleanup_previews SET payload_id=$1 WHERE id='shared-preview'")
        .bind(body)
        .execute(&f.pool)
        .await
        .unwrap();
    let before_edit = success(purge_preview(&f, &service).await);
    assert_eq!(
        before_edit["impact"]["record_counts"],
        json!({"cleanup_job":1,"cleanup_preview":1})
    );
    assert_eq!(before_edit["impact"]["removed_record_count"], 2);
    assert_eq!(before_edit["impact"]["shared_record_count"], 3);
    sqlx::query("UPDATE checklist.cleanup_previews SET details='{\"changed\":true}' WHERE id='late-preview'")
        .execute(&f.pool).await.unwrap();
    assert_eq!(
        failure(confirm_purge(&f, &service, &before_edit).await),
        "PURGE_PREVIEW_STALE"
    );
    let current = success(purge_preview(&f, &service).await);
    let applied = success(confirm_purge(&f, &service, &current).await);
    assert_eq!(
        applied["counts"]["removed_records"],
        current["impact"]["removed_record_count"]
    );
    assert!(
        scalar(
            &f,
            "SELECT EXISTS(SELECT FROM checklist.cleanup_previews WHERE id='shared-preview')
        AND EXISTS(SELECT FROM checklist.storage_jobs WHERE id='shared-job')
        AND EXISTS(SELECT FROM checklist.messages WHERE id='preview-dependency')
        AND NOT EXISTS(SELECT FROM checklist.cleanup_previews WHERE id='late-preview')
        AND NOT EXISTS(SELECT FROM checklist.storage_jobs WHERE id='late-job')"
        )
        .await
    );
}

#[tokio::test]
async fn purge_keeps_previews_referenced_by_another_tickets_preview() {
    purge_keeps_cleanup_previews(PROJECT).await;
}

#[tokio::test]
async fn purge_keeps_previews_referenced_by_another_project() {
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
    let body = payload(
        &f,
        r#"{"previous_preview_id":"detached-token","note_id":"shared-note"}"#,
    )
    .await;
    note(&f, "shared-note", "regression-purge").await;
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

    assert_eq!(
        failure(confirm_purge(&f, &service, &signed_preview).await),
        "PURGE_PREVIEW_STALE"
    );
    let current = success(purge_preview(&f, &service).await);
    assert_eq!(
        current["impact"]["record_counts"],
        json!({"cleanup_preview":1,"note":1})
    );
    assert_eq!(current["impact"]["shared_record_count"], 3);
    let applied = success(confirm_purge(&f, &service, &current).await);
    assert_eq!(
        applied["counts"]["removed_records"],
        current["impact"]["removed_record_count"]
    );
    assert_eq!(
        applied["counts"]["retained_shared_records"],
        current["impact"]["shared_record_count"]
    );
    assert!(
        scalar(
            &f,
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

#[tokio::test]
async fn purge_preserves_another_tickets_inline_note_reference() {
    purge_preserves_note_reference(false).await;
}

#[tokio::test]
async fn purge_preserves_another_tickets_detached_note_reference() {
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
    let revised = success(purge_preview(&f, &service).await);
    assert_eq!(revised["impact"]["record_counts"], json!({}));
    assert_eq!(revised["impact"]["shared_record_count"], 1);
    let applied = success(confirm_purge(&f, &service, &revised).await);
    assert_eq!(applied["counts"]["removed_records"], 0);
    assert_eq!(applied["counts"]["retained_shared_records"], 1);
    assert!(
        scalar(
            &f,
            "SELECT EXISTS(SELECT FROM checklist.messages WHERE id='referenced-note')
                AND EXISTS(SELECT FROM checklist.cleanup_previews WHERE id='source-preview')
                AND (SELECT purged FROM checklist.tickets WHERE id='regression-purge')"
        )
        .await
    );
}

#[tokio::test]
async fn a_preview_writer_that_wins_the_corpus_fence_invalidates_confirmation() {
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
    let current = success(purge_preview(&f, &service).await);
    assert_eq!(current["impact"]["shared_record_count"], 1);
    assert_eq!(
        success(confirm_purge(&f, &service, &current).await)["counts"]["removed_records"],
        0
    );
    assert!(
        scalar(
            &f,
            "SELECT EXISTS(SELECT FROM checklist.messages WHERE id='racing-note')"
        )
        .await
    );
}

async fn insert_other_preview(f: &Fixture, details: Value, payload: Option<Uuid>) {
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

async fn foreign_preview_ticket(f: &Fixture) {
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness)
         VALUES ($1,'preview-source-ticket','RT-2',1,'epic','open','Foreign source','ready')",
    ).bind(OTHER_PROJECT).execute(&f.pool).await.unwrap();
}

#[tokio::test]
async fn routine_expiry_keeps_previews_named_by_a_foreign_retained_body() {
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
            wait_for_blocked_query(&f, &[pid], &["%epic_reference_fence%FOR UPDATE%"], None).await;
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

#[tokio::test]
async fn retained_preview_protects_an_archive_page_job_and_item_dependency() {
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

#[tokio::test]
async fn retained_preview_protects_an_attachment_through_a_large_detached_manifest() {
    let (_serial, f, service) = regression_fixture().await;
    ticket(&f, "regression-purge", 1, "open", true, 0).await;
    ticket(&f, "preview-source-ticket", 2, "open", false, 0).await;
    ticket(&f, "unrelated-ticket", 4, "open", true, 0).await;
    foreign_preview_ticket(&f).await;
    note(&f, "unrelated-note", "unrelated-ticket").await;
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
    let relevant = payload(&f, &text).await;
    let suffix = r#"","attachment_id":"foreign-manifest-attachment","previous_preview_id":"large-manifest-expired-token","note_id":"unrelated-note-longer"}"#;
    // The two bytes of é straddle the first boundary. Matches are at the end.
    let first = "x".repeat(256 * 1024 - prefix.len() - 1);
    let last = "x".repeat(16 * 1024 * 1024 - prefix.len() - first.len() - "é".len() - suffix.len());
    let text = format!("{prefix}{first}é{last}{suffix}");
    assert_eq!(text.len(), 16 * 1024 * 1024);
    let foreign = payload(&f, &text).await;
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

    insert_other_preview(&f, json!({"manifest_id":"large-manifest"}), None).await;
    let reviewed = success(purge_preview(&f, &service).await);
    assert_eq!(reviewed["impact"]["shared_record_count"], 3);
    let applied = success(confirm_purge(&f, &service, &reviewed).await);
    assert_eq!(applied["counts"]["retained_shared_records"], 3);
    assert_eq!(applied["counts"]["removed_records"], 0);
    assert!(
        scalar(
            &f,
            "SELECT (SELECT count(*)=2 FROM checklist.attachments WHERE task_id='regression-purge')
                    AND EXISTS(SELECT FROM checklist.manifests WHERE id='large-manifest')"
        )
        .await
    );

    let unrelated = success(
        command(
            &f,
            &service,
            Method::PurgePreview,
            json!({"task_id":"unrelated-ticket","expected_revision":1}),
        )
        .await,
    );
    assert_eq!(unrelated["impact"]["record_counts"], json!({"note":1}));
    let applied = success(command(&f, &service, Method::Purge,
        json!({"task_id":"unrelated-ticket","expected_revision":1,"preview_digest":unrelated["digest"]})).await);
    assert_eq!(applied["counts"]["removed_records"], 1);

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
    assert!(scalar(&f, "SELECT EXISTS(SELECT FROM checklist.cleanup_previews WHERE id='large-manifest-expired-preview')").await);

    archive_original(&f, &service).await;
    let archive = archive_preview(&f, &service).await;
    assert_eq!(archive["attachment_ids"], json!(["live-managed-original"]));
    let suffix = r#"","attachment_id":"live-managed-original"}"#;
    let with_archive_ref = format!(
        "{prefix}{}{suffix}",
        "x".repeat(2_100_000 - prefix.len() - suffix.len())
    );
    let with_archive_ref = payload(&f, &with_archive_ref).await;
    sqlx::query("UPDATE checklist.manifests SET payload_id=$1 WHERE id='large-manifest'")
        .bind(with_archive_ref)
        .execute(&f.pool)
        .await
        .unwrap();
    let archive = archive_preview(&f, &service).await;
    assert_eq!(archive["attachment_ids"], json!([]));
    assert_eq!(archive["held_bytes"], 8);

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

#[tokio::test]
async fn purge_and_routine_expiry_reclaim_only_unowned_preview_payloads() {
    let (_serial, f, service) = regression_fixture().await;
    ticket(&f, "regression-purge", 1, "open", true, 0).await;
    ticket(&f, "preview-source-ticket", 2, "open", false, 0).await;
    foreign_preview_ticket(&f).await;
    let exclusive_purge = payload(&f, r#"{"private":"purge"}"#).await;
    let exclusive_expiry = payload(&f, r#"{"private":"expiry"}"#).await;
    let co_deleted = payload(&f, r#"{"private":"preview and manifest"}"#).await;
    let shared = payload(&f, r#"{"shared":"preview"}"#).await;
    let non_preview = payload(&f, r#"{"shared":"manifest"}"#).await;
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

    let ids = [
        exclusive_purge,
        exclusive_expiry,
        co_deleted,
        shared,
        non_preview,
    ];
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
            &f,
            "SELECT array_agg(id::text ORDER BY id)=ARRAY['retained-preview']
                         FROM checklist.cleanup_previews"
        )
        .await
    );
}

#[tokio::test]
async fn retention_migration_keeps_preview_with_retired_event_token() {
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
    let mut migrator = sqlx::migrate!("../checklist-store/migrations");
    migrator.dangerous_set_table_name("public._sqlx_migrations");
    let mut connection = pool.acquire().await.unwrap();
    migrator
        .run_direct(Some(30809), &mut *connection, false)
        .await
        .unwrap();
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
    .execute(&mut *connection)
    .await
    .unwrap();
    drop(connection);

    Store::migrate(&pool).await.unwrap();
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

#[tokio::test]
async fn large_detached_preview_only_keeps_its_exact_targets() {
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

#[tokio::test]
async fn oversized_detached_preview_validates_surrogate_pairs() {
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

#[tokio::test]
async fn nested_detached_preview_only_keeps_its_exact_targets() {
    let text = format!(
        r#"{}{{"referenced-\u0074oken":true}}{}"#,
        "[".repeat(8192),
        "]".repeat(8192),
    );
    purge_with_detached_preview(&text).await;
}

async fn purge_with_detached_preview(text: &str) {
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

    let relevant = success(purge_preview(&f, &service).await);
    assert_eq!(relevant["impact"]["shared_record_count"], 1);
    assert_eq!(
        success(confirm_purge(&f, &service, &relevant).await)["counts"]["removed_records"],
        0
    );
    let finish_policy = UnrelatedTransaction(&f.pool);
    let unrelated = success(
        command_with_finish_policy(
            &f,
            &service,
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
            &f,
            &service,
            Method::Purge,
            json!({"task_id":"unrelated-ticket","expected_revision":1,"preview_digest":unrelated["digest"]}),
            &finish_policy,
        )
        .await,
    );
    assert_eq!(applied["counts"]["removed_records"], 2);
    assert!(
        scalar(
            &f,
            "SELECT (SELECT count(*)=2 FROM checklist.cleanup_previews)
                AND EXISTS(SELECT FROM checklist.cleanup_previews WHERE id='referenced-preview')
                AND NOT EXISTS(SELECT FROM checklist.messages WHERE id='unrelated-note')
                AND (SELECT purged FROM checklist.tickets WHERE id='unrelated-ticket')"
        )
        .await
    );
}

#[tokio::test]
async fn purge_succeeds_with_no_cleanup_previews() {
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

#[tokio::test]
async fn automatic_purge_retires_unreferenced_stale_and_historical_previews() {
    let (_serial, f, _) = regression_fixture().await;
    ticket(&f, "aged-ticket", 1, "done", false, 5).await;
    let mut tx = f.pool.begin().await.unwrap();
    store::save_closed_policy(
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

#[tokio::test]
async fn automatic_purge_keeps_only_referenced_owned_records() {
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
    store::save_closed_policy(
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

    let outcome = store::closed_turn(&f.store, PROJECT, "aged-ticket")
        .await
        .unwrap();
    assert_eq!(outcome["counts"]["removed_records"], 1);
    assert_eq!(outcome["counts"]["retained_shared_records"], 1);
    assert!(
        scalar(
            &f,
            "SELECT (SELECT purged FROM checklist.tickets WHERE id='aged-ticket')
                AND EXISTS(SELECT FROM checklist.messages WHERE id='retained-note')
                AND NOT EXISTS(SELECT FROM checklist.messages WHERE id='removed-note')"
        )
        .await
    );
    let list = api::read(
        &service,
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
        &service,
        &f.owner.access_token,
        PROJECT,
        Method::CleanupReceipts,
        &json!({"receipt_id":list["first_pass_receipt_id"]}),
    )
    .await
    .unwrap();
    assert_eq!(receipt["items"][0]["action"], "purge");
}

#[tokio::test]
async fn cancel_archive_settles_held_and_suspended_items_and_preserves_outcomes() {
    let (_serial, f, service) = regression_fixture().await;
    let object = archive_original(&f, &service).await;
    let preview = archive_preview(&f, &service).await;
    let applied = success(confirm_archive(&f, &service, 1, &preview).await);
    let job = applied["cleanup_job"]["id"].as_str().unwrap();
    sqlx::query(
        "INSERT INTO checklist.object_removal_intents
             (id,object_id,live_revision,live_locator,trash_locator,state,admitted_at)
         VALUES (gen_random_uuid(),$1,1,'{}','{}','admitted',clock_timestamp())",
    )
    .bind(object)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.storage_job_items(job_id,section,ordinal,state,reason,descriptor)
         VALUES ($1,'originals',1,'held','fixture','{}'),($1,'originals',2,'suspended','fixture','{}'),
                ($1,'originals',3,'removed',NULL,'{}'),($1,'originals',4,'already_missing',NULL,'{}'),
                ($1,'originals',5,'retained','fixture','{}')"
    ).bind(job).execute(&f.pool).await.unwrap();

    let canceled = success(
        command(
            &f,
            &service,
            Method::CleanupCancel,
            json!({
                "cleanup_job_id":job,"expected_revision":1
            }),
        )
        .await,
    );
    assert_eq!(canceled["state"], "canceled");
    let items = canceled["items"].as_array().unwrap();
    assert_eq!(
        items
            .iter()
            .map(|item| item["state"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "pending",
            "canceled",
            "canceled",
            "removed",
            "already_missing",
            "retained"
        ]
    );
    assert!(items[1]["reason"].is_null() && items[2]["reason"].is_null());
}

async fn wait_for_blocked_query(
    f: &Fixture,
    blockers: &[i32],
    query_patterns: &[&str],
    exclude: Option<i32>,
) -> i32 {
    use std::time::Duration;
    tokio::time::timeout(Duration::from_millis(375), async {
        loop {
            if let Some(pid) = sqlx::query_scalar(
                "SELECT pid FROM pg_stat_activity WHERE datname=current_database()
                 AND pid IS DISTINCT FROM $3 AND query LIKE ANY($2)
                 AND pg_blocking_pids(pid) && $1::integer[]",
            )
            .bind(blockers)
            .bind(query_patterns)
            .bind(exclude)
            .fetch_optional(&f.pool)
            .await
            .unwrap()
            {
                break pid;
            }
            tokio::time::sleep(Duration::from_millis(3)).await;
        }
    })
    .await
    .expect("expected PostgreSQL blocker was not observed")
}

async fn while_unrelated_commits<T>(f: &Fixture, work: impl Future<Output = T>) -> T {
    use std::cell::Cell;

    let mut first = f.pool.begin().await.unwrap();
    let first_pid: i32 = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM checklist.epic_reference_fence WHERE singleton FOR SHARE",
    )
    .fetch_one(&mut *first)
    .await
    .unwrap();
    let mut second = f.pool.begin().await.unwrap();
    let first_interleave = Cell::new(false);
    let wait = async {
        let corpus_lock = ["%epic_reference_fence%FOR UPDATE%"];
        let worker = wait_for_blocked_query(f, &[first_pid], &corpus_lock, None).await;
        // Queue a second barrier behind the worker to catch the old retry as well.
        let (second_pid, ()) = tokio::join!(
            async {
                sqlx::query_scalar::<_, i32>(
                    "SELECT pg_backend_pid() FROM checklist.epic_reference_fence
                     WHERE singleton FOR UPDATE /* second retention test barrier */",
                )
                .fetch_one(&mut *second)
                .await
                .unwrap()
            },
            async {
                let barrier = ["%second retention test barrier%"];
                wait_for_blocked_query(f, &[worker], &barrier, None).await;
                commit_unrelated(f).await;
                first_interleave.set(true);
                first.commit().await.unwrap();
            }
        );
        wait_for_blocked_query(f, &[second_pid], &corpus_lock, Some(second_pid)).await;
        commit_unrelated(f).await;
        second.commit().await.unwrap();
    };
    tokio::pin!(work);
    tokio::select! {
        result = &mut work => {
            assert!(first_interleave.get(), "work finished before the unrelated commit");
            result
        }
        () = wait => work.await,
    }
}

async fn commit_unrelated(f: &Fixture) {
    // Commit an assigned transaction ID without changing any Checklist rows.
    sqlx::query("SELECT pg_current_xact_id()")
        .execute(&f.pool)
        .await
        .unwrap();
}

async fn project_command(f: &Fixture, method: &'static str, args: &Value) -> ReceiptOutcome {
    let signature = sign_command(f, method, Some(PROJECT), args).await;
    f.service
        .write_project_resource(
            &f.owner.access_token,
            method,
            Some(PROJECT),
            args,
            signature.mutation(),
        )
        .await
        .unwrap()
        .outcome
}

fn reopen_args(task: &str) -> Value {
    json!({"task_id":task,"expected_revision":1,"action":"reopen","reason":"Ordering test"})
}

async fn owner_note(f: &Fixture, task: &str) -> ReceiptOutcome {
    use checklist_api::communication::{decode_command_args, owner_write};
    let wire = serde_json::to_vec(&json!({"task_id":task,"body":"Ordering note"})).unwrap();
    let args = decode_command_args("message_send", &wire).unwrap();
    let signature = sign_command(f, "message_send", Some(PROJECT), args.normalized()).await;
    owner_write(
        &f.service,
        &f.owner.access_token,
        Some(PROJECT),
        &args,
        signature.mutation(),
    )
    .await
    .unwrap()
    .outcome
}

async fn closed_turn_after_writer<T>(
    f: &Fixture,
    task: &str,
    writer: impl std::future::Future<Output = T>,
) -> (Value, T) {
    let mut barrier = f.pool.begin().await.unwrap();
    let pid: i32 =
        sqlx::query_scalar("SELECT pg_backend_pid() FROM checklist.store_removal_fence FOR SHARE")
            .fetch_one(&mut *barrier)
            .await
            .unwrap();
    let (result, written) = tokio::join!(store::closed_turn(&f.store, PROJECT, task), async {
        wait_for_blocked_query(f, &[pid], &["%store_removal_fence FOR UPDATE%"], None).await;
        let written = writer.await;
        barrier.commit().await.unwrap();
        written
    });
    (result.unwrap(), written)
}

async fn publish_attachment_rows(f: &Fixture, task: &str) {
    // Replay the successful upload publication's database effects, with the
    // project removal lock from its driver. Byte/receipt transport is outside
    // this fixture. Like the real path, there is no ticket-row update or event.
    let mut tx = f.pool.begin().await.unwrap();
    sqlx::query("SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$1 FOR SHARE")
        .bind(PROJECT)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "SELECT revision FROM checklist.tickets
                 WHERE project_id=$1 AND id=$2 AND NOT purged AND NOT trashed FOR SHARE",
    )
    .bind(PROJECT)
    .bind(task)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let attachment = Uuid::new_v4();
    let object = Uuid::new_v4();
    let hash = [23_u8; 32].to_vec();
    sqlx::query(
        "INSERT INTO checklist.objects
         (id,object_series_id,object_version,project_id,ticket_id,kind,bucket,object_key,bucket_role,state,display_name,size,sha256,revision,created_at,updated_at,retain_until)
         SELECT $3,$4,1,t.project_id,t.id,'attachment','fixture-managed','synthetic/ordered/original',
                'managed','available','Synthetic ordered attachment',8,$5,1,
                clock_timestamp(),clock_timestamp(),t.closed_at + make_interval(days=>p.closed_days)
         FROM checklist.tickets t JOIN checklist.projects p ON p.id=t.project_id
         WHERE (t.project_id,t.id)=($1,$2)",
    ).bind(PROJECT).bind(task).bind(object).bind(attachment).bind(&hash)
     .execute(&mut *tx).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.attachments (project_id,id,revision,task_id,artifact_id,name,mode,availability,sha256,size,created_at)
         VALUES ($1,$2,1,$3,$2,'Synthetic ordered attachment','managed','available',$4,8,clock_timestamp())",
    ).bind(PROJECT).bind(attachment.to_string()).bind(task).bind(hash)
     .execute(&mut *tx).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.object_references
         (object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
         VALUES ($1,'attachment',$2,'original',$3,$4,true),($1,'object_series',$2,'current',$3,$4,true)",
    ).bind(object).bind(attachment.to_string()).bind(PROJECT).bind(task)
     .execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn closed_purge_rechecks_writers_in_commit_order() {
    let (_serial, f, _) = regression_fixture().await;
    sqlx::query(
        "UPDATE checklist.projects
                 SET closed_days=3,closed_purge_enabled=true,done_evidence_enabled=false
                 WHERE id=$1",
    )
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
    for (i, task) in ["race-reopen", "race-note", "race-ref", "race-attachment"]
        .iter()
        .enumerate()
    {
        ticket(&f, task, i as i32 + 1, "canceled", false, 40).await;
    }
    ticket(&f, "race-source", 5, "open", false, 0).await;

    let args = reopen_args("race-reopen");
    let (reopened, result) = closed_turn_after_writer(
        &f,
        "race-reopen",
        project_command(&f, "task_transition", &args),
    )
    .await;
    success(result);
    assert_eq!(reopened["state"], "skipped");
    assert!(
        scalar(
            &f,
            "SELECT NOT purged AND status_id='open' AND closed_at IS NULL
                          FROM checklist.tickets WHERE id='race-reopen'"
        )
        .await
    );
    println!("writer first: reopened ticket survives");

    let (noted, result) =
        closed_turn_after_writer(&f, "race-note", owner_note(&f, "race-note")).await;
    success(result);
    assert_eq!(noted["state"], "skipped");
    assert!(
        scalar(
            &f,
            "SELECT NOT purged AND EXISTS (
        SELECT FROM checklist.messages WHERE task_id='race-note' AND body='Ordering note')
        FROM checklist.tickets WHERE id='race-note'"
        )
        .await
    );
    println!("writer first: note and its ticket survive");

    let link = json!({"task_id":"race-source","expected_revision":1,"target_task_id":"race-ref",
                      "relation":"depends_on"});
    let (referenced, result) =
        closed_turn_after_writer(&f, "race-ref", project_command(&f, "task_link", &link)).await;
    success(result);
    assert_eq!(referenced["task"]["purged"], true);
    assert!(
        scalar(
            &f,
            "SELECT EXISTS (SELECT FROM checklist.relations WHERE source_task_id='race-source'
                                      AND target_task_id='race-ref' AND state='active')"
        )
        .await
    );
    assert_eq!(failure(owner_note(&f, "race-ref").await), "NOT_FOUND");
    assert_eq!(
        failure(project_command(&f, "task_transition", &reopen_args("race-ref")).await),
        "NOT_FOUND"
    );
    println!(
        "writer first: inbound prerequisite survives on tombstone; purge first: later note and reopen are refused"
    );

    let (attached, ()) = closed_turn_after_writer(
        &f,
        "race-attachment",
        publish_attachment_rows(&f, "race-attachment"),
    )
    .await;
    let actual: (bool, bool) = sqlx::query_as(
        "SELECT purged, EXISTS (SELECT FROM checklist.attachments WHERE task_id='race-attachment')
         FROM checklist.tickets WHERE id='race-attachment'",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    println!(
        "writer first: attachment outcome purged={}, attachment_exists={}",
        actual.0, actual.1
    );
    assert_eq!(
        actual,
        (false, true),
        "fresh attachment must reset closed-ticket age; retention={attached}"
    );
}

#[tokio::test]
async fn closed_purge_keeps_a_new_live_link_to_an_old_object() {
    let (_serial, f, _) = regression_fixture().await;
    sqlx::query(
        "UPDATE checklist.projects SET closed_days=3,closed_purge_enabled=true WHERE id=$1",
    )
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
    let task = "race-live-link";
    ticket(&f, task, 1, "canceled", false, 40).await;
    let object = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO checklist.objects
         (id,object_series_id,object_version,project_id,kind,bucket,object_key,state,display_name,
          size,sha256,revision,created_at,updated_at)
         VALUES ($1,$1,1,$2,'capture','fixture-managed','synthetic/old/capture','available',
                 'Synthetic old capture',8,$3,1,now()-interval '40 days',now()-interval '40 days')",
    )
    .bind(object)
    .bind(PROJECT)
    .bind([24_u8; 32].as_slice())
    .execute(&f.pool)
    .await
    .unwrap();

    let (cleanup, ()) = closed_turn_after_writer(&f, task, async {
        let mut tx = f.pool.begin().await.unwrap();
        sqlx::query(
            "SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$1 FOR SHARE",
        )
        .bind(PROJECT)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.object_references
             (object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
             VALUES ($1,'capture','synthetic-link','original',$2,$3,true)",
        )
        .bind(object)
        .bind(PROJECT)
        .bind(task)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    })
    .await;
    assert_eq!(cleanup["state"], "skipped");
    assert!(
        scalar(
            &f,
            "SELECT NOT purged FROM checklist.tickets WHERE id='race-live-link'"
        )
        .await
    );
    assert!(
        store::due_tickets(&f.store, PROJECT, None)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn done_evidence_succeeds_after_an_unrelated_commit() {
    let (_serial, f, _) = regression_fixture().await;
    ticket(&f, "done-evidence", 1, "done", false, 0).await;
    let mut tx = f.pool.begin().await.unwrap();
    store::save_closed_policy(&mut tx, PROJECT, ClosedPolicy::default())
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let result =
        while_unrelated_commits(&f, store::closed_turn(&f.store, PROJECT, "done-evidence"))
            .await
            .unwrap();
    assert_eq!(result["cause"], "done_evidence", "{result}");
    assert_eq!(result["state"], "completed");
    assert!(result["id"].is_string());
}

#[tokio::test]
async fn done_evidence_and_reopen_share_lock_order() {
    let (_serial, f, _) = regression_fixture().await;
    sqlx::query(
        "UPDATE checklist.projects SET closed_purge_enabled=false,done_evidence_enabled=true
                 WHERE id=$1",
    )
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
    ticket(&f, "done-lock-order", 1, "done", false, 0).await;
    let args = reopen_args("done-lock-order");
    let signature = sign_command(&f, "task_transition", Some(PROJECT), &args).await;
    let mut barrier = f.pool.begin().await.unwrap();
    let blocker: i32 = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM checklist.project_work_fences WHERE project_id=$1 FOR UPDATE",
    )
    .bind(PROJECT)
    .fetch_one(&mut *barrier)
    .await
    .unwrap();
    let work_lock = ["%project_work_fences WHERE project_id=% FOR UPDATE%"];
    let writer_locks = ["%project_removal_fences%FOR SHARE%"];
    let (cleanup, reopened) = tokio::join!(
        store::closed_turn(&f.store, PROJECT, "done-lock-order"),
        async {
            let retention_pid = wait_for_blocked_query(&f, &[blocker], &work_lock, None).await;
            println!("Done evidence is queued for the project lock");
            let (_, reopened) = tokio::join!(
                async {
                    wait_for_blocked_query(
                        &f,
                        &[blocker, retention_pid],
                        &writer_locks,
                        Some(retention_pid),
                    )
                    .await;
                    println!("Signed reopen is blocked by the barrier or by Done evidence");
                    barrier.commit().await.unwrap();
                },
                f.service.write_project_resource(
                    &f.owner.access_token,
                    "task_transition",
                    Some(PROJECT),
                    &args,
                    signature.mutation(),
                )
            );
            reopened
        },
    );
    println!(
        "done-evidence retention sqlstate={:?}; reopen returned={}",
        cleanup.as_ref().err().and_then(Error::sqlstate),
        reopened.is_ok()
    );
    let receipt = reopened.expect("project writer failed while ordering against Done evidence");
    success(receipt.outcome);
    assert!(
        scalar(
            &f,
            "SELECT NOT purged AND status_id='open' AND closed_at IS NULL
                         FROM checklist.tickets WHERE id='done-lock-order'"
        )
        .await
    );
    assert!(
        cleanup.is_ok(),
        "Done evidence blocked while holding the project lock: {cleanup:?}"
    );
}
