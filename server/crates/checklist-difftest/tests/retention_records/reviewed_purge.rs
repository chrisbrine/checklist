use super::*;

type RunningOperation = (Uuid, Lease, OperationRun);

struct PurgeReceipts {
    scoped_error: Uuid,
    store_error: Uuid,
    foreign_error: Uuid,
    scoped_large: Uuid,
    foreign_large: Uuid,
}

pub(super) async fn paired_preview_graph(f: &Fixture, service: &Retention) -> Value {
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
    seed_paired_preview_payloads(f).await;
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

pub(super) async fn purge(f: &Fixture, service: &Retention) -> Value {
    let (stale, pending) = assert_purge_preconditions(f, service).await;
    let receipts = publish_purge_receipts(f).await;
    let unrelated_snapshot = seed_purge_snapshots(f).await;
    let (named, scoped, store, foreign) = start_pending_purge_operations(f).await;
    let result = purge_after_releasing_protected_receipt(f, service).await;
    let task = result["task"].as_object().unwrap();
    assert_eq!(task.len(), 10);
    let purge_preview_retired = assert_receipts_retired(f).await;
    assert_shared_receipts_survive(f, receipts, unrelated_snapshot).await;
    assert_named_preview_retired(f, named.0, named.1, named.2).await;
    assert_publication_barriers(
        f,
        [
            (PROJECT, scoped, true),
            (OTHER_PROJECT, store, true),
            (OTHER_PROJECT, foreign, false),
        ],
    )
    .await;
    json!({"stale":stale,"pending":pending,"minimal_tombstone":task["title"]=="Purged ticket",
        "private_records_removed":scalar(f,"SELECT NOT EXISTS(SELECT FROM checklist.messages WHERE task_id='purge-ticket')").await,
        "incoming_preserved":scalar(f,"SELECT EXISTS(SELECT FROM checklist.relations WHERE id='incoming')").await,
        "shared_preserved":scalar(f,"SELECT EXISTS(SELECT FROM checklist.workflow_records WHERE id='shared-evidence')").await,
        "external_not_targeted":result["byte_deletion"]["selected_logical_original_bytes"]==0,
        "old_receipt_retired":purge_preview_retired, "publication_barriers":[true,true,false]})
}

async fn seed_paired_preview_payloads(f: &Fixture) {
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
}

async fn assert_purge_preconditions(f: &Fixture, service: &Retention) -> (String, String) {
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
    (stale, pending)
}

async fn publish_purge_receipts(f: &Fixture) -> PurgeReceipts {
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
    PurgeReceipts {
        scoped_error,
        store_error,
        foreign_error,
        scoped_large,
        foreign_large,
    }
}

async fn seed_purge_snapshots(f: &Fixture) -> Uuid {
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
    unrelated_snapshot
}

async fn purge_after_releasing_protected_receipt(f: &Fixture, service: &Retention) -> Value {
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
    success(command(f,service,Method::Purge,json!({"task_id":"purge-ticket","expected_revision":1,"preview_digest":preview["digest"]})).await)
}

async fn assert_receipts_retired(f: &Fixture) -> bool {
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
    purge_preview_retired
}

async fn assert_shared_receipts_survive(
    f: &Fixture,
    receipts: PurgeReceipts,
    unrelated_snapshot: Uuid,
) {
    let PurgeReceipts {
        scoped_error,
        store_error,
        foreign_error,
        scoped_large,
        foreign_large,
    } = receipts;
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
}

async fn assert_named_preview_retired(
    f: &Fixture,
    named_id: Uuid,
    named_lease: Lease,
    named_run: OperationRun,
) {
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
}

async fn assert_publication_barriers(f: &Fixture, operations: [(&str, RunningOperation, bool); 3]) {
    for (project, (id, lease, run), expired) in operations {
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
}

async fn start_pending_purge_operations(
    f: &Fixture,
) -> (
    RunningOperation,
    RunningOperation,
    RunningOperation,
    RunningOperation,
) {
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
    (
        (named_id, named_lease, named_run),
        (scoped_id, scoped_lease, scoped_run),
        (store_id, store_lease, store_run),
        (foreign_id, foreign_lease, foreign_run),
    )
}
