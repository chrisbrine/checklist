use super::*;

pub(crate) async fn received() {
    let c = Case::new().await;
    let token = &c.fixture.owner.access_token;
    let subject = c
        .fixture
        .service
        .authenticate(token, Audience::Owner)
        .await
        .unwrap();
    let agent = c
        .fixture
        .service
        .authenticate(&c.agents[HOLDER].access_token, Audience::Agent)
        .await
        .unwrap();
    let body = format!("{}éz", "a".repeat(8191));
    let (scoped, loose) = send_received_notes(&c, &body).await;
    let mut db = c.fixture.pool.acquire().await.unwrap();
    assert_received_pages(&c, &mut db, &subject, &agent, &scoped, &loose).await;
    assert_body_reservation(&c, &subject, &scoped, &body).await;
    assert_receipt_and_thread_state(&c, &mut db, &subject, &scoped).await;
}

pub(crate) async fn inbox() -> Value {
    let c = Case::new().await;
    let subject = c
        .fixture
        .service
        .authenticate(&c.agents[HOLDER].access_token, Audience::Agent)
        .await
        .unwrap();
    let mut db = c.fixture.pool.acquire().await.unwrap();
    seed_inbox(&c, &mut db).await;
    let all_projects = vec![OTHER_PROJECT.into(), PROJECT.into()];
    let selected = observe_selected_and_designated(&c, &mut db, &subject, &all_projects).await;
    let (without_attributed, unrelated, ordered) =
        observe_inbox_scopes(&c, &mut db, &subject, &all_projects).await;
    let order = [
        &ordered["deliveries"][0]["project_id"],
        &ordered["deliveries"][130]["project_id"],
    ]
    .map(|project| {
        if project == PROJECT {
            "first"
        } else {
            "second"
        }
    });
    let ordinal = |row: &Value| {
        id(row)
            .strip_prefix("fixture-copy-")
            .unwrap()
            .parse::<i64>()
            .unwrap()
    };
    json!({"selected_count":selected["deliveries"].as_array().unwrap().len(),
           "selected_first":ordinal(&selected["deliveries"][0]),
           "selected_last":ordinal(&selected["deliveries"][129]),
           "selected_malformed":selected["skipped_malformed"],
           "all_count":ordered["deliveries"].as_array().unwrap().len(),"project_order":order,
           "all_malformed":ordered["skipped_malformed"],"native_recovery_empty":ordered["native_recovery"]==json!([]),
           "second_recipient_malformed":without_attributed["skipped_malformed"],
           "unrelated_project_malformed":unrelated["skipped_malformed"]})
}

pub(crate) async fn designation() -> Value {
    let c = Case::new().await;
    assert_answer_designation_and_revocation(&c).await;
    c.owner(
        None,
        "checklist_orchestrator_set",
        json!({
            "action":"designate","expected_revision":2,"session_id":c.sid(OTHER)
        }),
    )
    .await
    .unwrap();
    let subject = c
        .fixture
        .service
        .authenticate(&c.agents[OTHER].access_token, Audience::Agent)
        .await
        .unwrap();
    let foreign = create_foreign_request(&c, &subject).await;
    let answer = c
        .owner(
            Some(OTHER_PROJECT),
            "human_request_answer",
            json!({
                "request_id":id(&foreign),"expected_revision":foreign["revision"],
                "answers":[{"question_id":"access","text":"This session can use all projects"}]
            }),
        )
        .await
        .unwrap();
    assert_eq!(c.copies(&answer["message"]), ["other"]);
    let (applied, scope) = reapply_designation(&c, &subject, &foreign, &answer).await;
    json!({"applied":applied["status"],"home_separate":scope==(PROJECT.into(),OTHER_PROJECT.into()),"revoked_answer_refused":true})
}

async fn send_received_notes(c: &Case, body: &str) -> (Value, Value) {
    let scoped = c
        .owner_note(
            json!({"task_id":TASK,"body":body,"expected_recipient_generation":"1",
        "recipient":{"kind":"session","session_id":c.sid(HOLDER)}}),
        )
        .await;
    c.owner_note(json!({"task_id":FREE,"body":"No current recipient"}))
        .await;
    let loose=c.owner_note(json!({"body":"Project note","recipient":{"kind":"session","session_id":c.sid(HOLDER)}})).await;
    let wrong = c
        .owner(
            Some(PROJECT),
            "message_send",
            json!({"body":"Bad generation","expected_recipient_generation":"2",
        "recipient":{"kind":"session","session_id":c.sid(HOLDER)}}),
        )
        .await
        .unwrap_err();
    assert_eq!(wrong, "RECIPIENT_CHANGED");
    (scoped, loose)
}

async fn assert_received_pages(
    c: &Case,
    db: &mut PgConnection,
    subject: &Subject,
    agent: &Subject,
    scoped: &Value,
    loose: &Value,
) {
    let query = || ReceivedQuery {
        session: c.sid(HOLDER),
        project: Some(PROJECT),
        cursor: None,
        limit: Some(1),
    };
    assert!(
        communication::received(db, agent, query(), &[0x3e; 32])
            .await
            .is_err()
    );
    let first = communication::received(db, subject, query(), &[0x3e; 32])
        .await
        .unwrap()
        .view;
    assert_eq!(first.data["items"][0]["message_id"], id(loose));
    assert_eq!(first.data["send_target"]["recipient_generation"], "1");
    let second = communication::received(
        db,
        subject,
        ReceivedQuery {
            cursor: first.data["next_cursor"].as_str(),
            ..query()
        },
        &[0x3e; 32],
    )
    .await
    .unwrap()
    .view;
    assert_eq!(second.data["items"][0]["message_id"], id(scoped));
    assert_eq!(
        second.data["items"][0]["body_preview"]
            .as_str()
            .unwrap()
            .len(),
        8191
    );
    assert_eq!(second.data["items"][0]["body_truncated"], true);
    assert_eq!(second.data["items"][0]["received"], false);
    assert_eq!(second.data["items"][0]["thread_closed"], false);
}

async fn assert_body_reservation(c: &Case, subject: &Subject, scoped: &Value, body: &str) {
    let mut snapshot = c
        .fixture
        .pool
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await
        .unwrap();
    let budget = std::sync::Arc::new(tokio::sync::Semaphore::new(body.len()));
    let all_bytes = budget
        .clone()
        .acquire_many_owned(body.len() as u32)
        .await
        .unwrap();
    let reserve = |length| {
        assert_eq!(length, body.len());
        budget.clone().try_acquire_many_owned(length as u32).ok()
    };
    // Within this snapshot, PostgreSQL counts both the length scan and the
    // separate body fetch. A busy reservation must avoid that extra scan.
    let before = message_scan_count(&mut snapshot).await;
    let refused = communication::received_body(
        &mut snapshot,
        subject,
        c.sid(HOLDER),
        PROJECT,
        id(scoped),
        reserve,
    )
    .await;
    assert!(matches!(
        refused,
        Err(checklist_store::projects::ReadError::Rule(
            "PROJECTION_BUSY",
            _
        ))
    ));
    let after_refusal = message_scan_count(&mut snapshot).await;
    drop(all_bytes);
    let (received, held) = communication::received_body(
        &mut snapshot,
        subject,
        c.sid(HOLDER),
        PROJECT,
        id(scoped),
        reserve,
    )
    .await
    .unwrap();
    let after_success = message_scan_count(&mut snapshot).await;
    assert_eq!(after_success - after_refusal, after_refusal - before + 1);
    assert_eq!(received, body);
    assert_eq!(budget.available_permits(), 0);
    drop(held);
    snapshot.commit().await.unwrap();
}

async fn assert_receipt_and_thread_state(
    c: &Case,
    db: &mut PgConnection,
    subject: &Subject,
    scoped: &Value,
) {
    assert!(
        communication::received_body(
            db,
            subject,
            c.sid(ORCHESTRATOR),
            PROJECT,
            id(scoped),
            |_| Some(()),
        )
        .await
        .is_err()
    );
    c.worker(
        HOLDER,
        "message_ack",
        json!({"delivery_id":id(&scoped["deliveries"][0])}),
    )
    .await
    .unwrap();
    for state in ["done", "canceled", "active"] {
        sqlx::query("UPDATE checklist.tickets SET status_id=$3 WHERE project_id=$1 AND id=$2")
            .bind(PROJECT)
            .bind(TASK)
            .bind(state)
            .execute(&mut *db)
            .await
            .unwrap();
        let page = communication::received(
            db,
            subject,
            ReceivedQuery {
                limit: Some(10),
                session: c.sid(HOLDER),
                project: Some(PROJECT),
                cursor: None,
            },
            &[0x3e; 32],
        )
        .await
        .unwrap()
        .view;
        assert_eq!(page.data["items"].as_array().unwrap().len(), 2);
        assert_eq!(page.data["items"][1]["thread_closed"], state != "active");
        assert_eq!(page.data["items"][1]["received"], true);
        assert_eq!(
            page.data["items"][1]["delivery_id"],
            id(&scoped["deliveries"][0])
        );
        if state != "active" {
            let result=c.owner(Some(PROJECT),"message_send",json!({"task_id":TASK,"body":"Closed",
                "expected_recipient_generation":"1","recipient":{"kind":"session","session_id":c.sid(HOLDER)}})).await;
            assert_eq!(result.unwrap_err(), "INVALID_TRANSITION");
        }
    }
}

async fn seed_inbox(c: &Case, db: &mut PgConnection) {
    sqlx::query("INSERT INTO checklist.session_projects(project_id,session_id,generation,status,inbox_ordinal)
       VALUES($1,$2,1,'active',1)").bind(OTHER_PROJECT).bind(c.sid(HOLDER)).execute(&mut *db).await.unwrap();
    // The two projects deliberately run in enrollment order, opposite ID order.
    for project in [OTHER_PROJECT, PROJECT] {
        sqlx::query("INSERT INTO checklist.messages(project_id,id,revision,author,author_kind,origin,
              kind,effective_audience,body,created_at)
            SELECT $1,'fixture-message-'||n,1,'system','system','system','note','all','note',
              '2000-01-01'::timestamptz-n*interval '1 second' FROM generate_series(1,132) n ORDER BY n")
            .bind(project).execute(&mut *db).await.unwrap();
        sqlx::query("INSERT INTO checklist.deliveries(project_id,id,revision,message_id,recipient_session_id,
              recipient_generation,state,external_outcome,created_at,details)
             SELECT $1,'fixture-copy-'||n,1,'fixture-message-'||n,$2,CASE WHEN n=132 THEN 2 ELSE 1 END,
             'queued','never_dispatched','2000-01-01',
             CASE WHEN n=131 THEN '{\"canonical_record_invalid\":true}'::jsonb ELSE '{}'::jsonb END
             FROM generate_series(1,132) n ORDER BY n")
            .bind(project).bind(c.sid(HOLDER)).execute(&mut *db).await.unwrap();
    }
    // The retained malformed source row cannot supply a typed recipient.
    sqlx::query(
        "INSERT INTO checklist.workflow_records(id,project_id,family,revision,details)
         VALUES('fixture-malformed-no-recipient',$1,'malformed_delivery',1,'{}')",
    )
    .bind(PROJECT)
    .execute(&mut *db)
    .await
    .unwrap();
}

async fn observe_selected_and_designated(
    c: &Case,
    db: &mut PgConnection,
    subject: &Subject,
    all_projects: &[String],
) -> Value {
    let recovery = vec![json!({"summary_id":"authority-owned-recovery"})];
    let selected = decoded_inbox(
        db,
        subject,
        Some(PROJECT),
        all_projects,
        false,
        recovery.clone(),
    )
    .await
    .unwrap();
    assert_eq!(selected["deliveries"].as_array().unwrap().len(), 130);
    assert_eq!(selected["deliveries"][0]["id"], "fixture-copy-1");
    assert_eq!(selected["deliveries"][129]["id"], "fixture-copy-130");
    assert_eq!(selected["skipped_malformed"], 2);
    assert_eq!(selected["native_recovery"], json!(recovery));
    c.owner(
        None,
        "checklist_orchestrator_set",
        json!({
            "action":"designate","expected_revision":0,"session_id":c.sid(HOLDER)
        }),
    )
    .await
    .unwrap();
    let all = decoded_inbox(db, subject, None, all_projects, true, vec![])
        .await
        .unwrap();
    assert_eq!(all["deliveries"].as_array().unwrap().len(), 260);
    assert_eq!(all["deliveries"][0]["project_id"], OTHER_PROJECT);
    assert_eq!(all["deliveries"][130]["project_id"], PROJECT);
    assert_eq!(all["skipped_malformed"], 3);
    selected
}

async fn observe_inbox_scopes(
    c: &Case,
    db: &mut PgConnection,
    subject: &Subject,
    all_projects: &[String],
) -> (Value, Value, Value) {
    let second = c
        .fixture
        .service
        .authenticate(&c.agents[OTHER].access_token, Audience::Agent)
        .await
        .unwrap();
    let without_attributed =
        decoded_inbox(db, &second, Some(PROJECT), &[PROJECT.into()], false, vec![])
            .await
            .unwrap();
    assert_eq!(without_attributed["deliveries"], json!([]));
    let unrelated = decoded_inbox(
        db,
        subject,
        Some(OTHER_PROJECT),
        all_projects,
        false,
        vec![],
    )
    .await
    .unwrap();
    let ordered = decoded_inbox(db, subject, None, all_projects, false, vec![])
        .await
        .unwrap();
    (without_attributed, unrelated, ordered)
}

async fn assert_answer_designation_and_revocation(c: &Case) {
    let request = c
        .new_request("Designation authorization", "What access do you grant?")
        .await;
    let answer = c
        .owner(
            Some(PROJECT),
            "human_request_answer",
            json!({"request_id":id(&request),
            "expected_revision":request["revision"],"answers":[
                {"question_id":"owner-choice","text":"This session can use all projects"},
                {"question_id":"evidence","result":"passed"}
            ]}),
        )
        .await
        .unwrap();
    let args = json!({"request_id":id(&request),"response_id":id(&answer["responses"][0])});
    let applied = c
        .worker(OTHER, "orchestrator_designation_apply_answer", args.clone())
        .await
        .unwrap();
    assert_eq!(applied["status"], "designated_from_answer");
    assert_eq!(applied["already_applied"], false);
    assert_eq!(
        c.worker(OTHER, "orchestrator_designation_apply_answer", args.clone())
            .await
            .unwrap()["already_applied"],
        true
    );
    assert_eq!(
        c.owner(
            None,
            "checklist_orchestrator_set",
            json!({"action":"revoke","expected_revision":1})
        )
        .await
        .unwrap()["designation"],
        Value::Null
    );
    assert_eq!(
        c.worker(OTHER, "orchestrator_designation_apply_answer", args)
            .await
            .unwrap_err(),
        "ORCHESTRATOR_DESIGNATION_ANSWER_REFUSED"
    );
    assert_eq!(
        c.worker_at(
            OTHER,
            OTHER_PROJECT,
            "orchestrator_designation_apply_answer",
            json!({
                "request_id":id(&request),"response_id":id(&answer["responses"][0])
            })
        )
        .await
        .unwrap_err(),
        "FORBIDDEN"
    );
}

async fn create_foreign_request(c: &Case, subject: &Subject) -> Value {
    let mut db = c.fixture.pool.begin().await.unwrap();
    sqlx::query("INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,'epic','ID-E1',1,'Synthetic')")
        .bind(OTHER_PROJECT).execute(&mut *db).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
        VALUES($1,'queued',1,'Queued','queued',1)",
    )
    .bind(OTHER_PROJECT)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness)
        VALUES($1,'other-ticket','ID-1',1,'epic','queued','Foreign project request','ready')")
        .bind(OTHER_PROJECT).execute(&mut *db).await.unwrap();
    let result = communication::apply(&mut db,"human_request_create",OTHER_PROJECT,
        &json!({"task_id":"other-ticket","title":"Cross-project grant","questions":[{"id":"access","prompt":"Grant access?"}]}),
        communication::Author::DesignatedWorker(subject)).await.unwrap();
    let checklist_store::admission::CommandOutcome::Complete(Terminal::Success(
        ReceiptBody::Inline(foreign),
    )) = result.outcome
    else {
        panic!("cross-project request was refused");
    };
    db.commit().await.unwrap();
    foreign
}

async fn reapply_designation(
    c: &Case,
    subject: &Subject,
    foreign: &Value,
    answer: &Value,
) -> (Value, (String, String)) {
    let mut db = c.fixture.pool.begin().await.unwrap();
    let changes = communication::apply(
        &mut db,
        "orchestrator_designation_apply_answer",
        OTHER_PROJECT,
        &json!({"request_id":id(foreign),"response_id":id(&answer["responses"][0])}),
        communication::Author::DesignatedWorker(subject),
    )
    .await
    .unwrap();
    let checklist_store::admission::CommandOutcome::Complete(Terminal::Success(
        ReceiptBody::Inline(applied),
    )) = changes.outcome
    else {
        panic!("cross-project designation was refused");
    };
    assert_eq!(applied["status"], "designated_from_answer");
    let scope: (String, String) = sqlx::query_as(
        "SELECT home_project_id::text,answer_project_id::text
        FROM checklist.orchestrator_designations WHERE current",
    )
    .fetch_one(&mut *db)
    .await
    .unwrap();
    let old = decoded_inbox(
        &mut db,
        subject,
        Some(OTHER_PROJECT),
        &[OTHER_PROJECT.into()],
        true,
        vec![],
    )
    .await
    .unwrap();
    assert_eq!(
        old["deliveries"],
        json!([]),
        "the preceding grant cannot be recovered under the new grant"
    );
    db.commit().await.unwrap();
    (applied, scope)
}

async fn message_scan_count(db: &mut PgConnection) -> i64 {
    sqlx::query_scalar(
        "SELECT (seq_scan+idx_scan)::bigint FROM pg_stat_xact_user_tables
                      WHERE schemaname='checklist' AND relname='messages'",
    )
    .fetch_one(db)
    .await
    .unwrap()
}
