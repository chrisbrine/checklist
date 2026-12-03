use super::*;

pub(super) async fn consent(f: &Fixture, service: &BackupRecords) -> Value {
    let worker = enroll_retention_worker(f).await;
    seed_imported_answer(f).await;

    let ReceiptOutcome::Terminal(Terminal::Failure {
        code,
        body: Some(ReceiptBody::Inline(reason)),
    }) = apply_retention_answer(f, service, &worker, "imported").await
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

    let response_id = answer_retention_request(f).await;
    let ReceiptOutcome::Terminal(Terminal::Failure {
        code,
        body: Some(ReceiptBody::Inline(fresh)),
    }) = apply_retention_answer(f, service, &worker, &response_id).await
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

async fn enroll_retention_worker(f: &Fixture) -> String {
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
    worker.access_token
}

async fn seed_imported_answer(f: &Fixture) {
    let question = json!({"questions":[{"id":"rule","options":[{"id":"picked","label":"Newest 3, plus one per day for 3 days"}]}]});
    sqlx::query("UPDATE checklist.human_requests SET form=$2,state='answered',
        details=jsonb_build_object('form_identity','form-1'::text) WHERE project_id=$1 AND id='request'")
        .bind(PROJECT).bind(question).execute(&f.pool).await.unwrap();
    let answer = json!({"action":"answered","complete":true,"form_identity":"form-1",
        "answers":[{"question_id":"rule","option_ids":["picked"]}]});
    sqlx::query("INSERT INTO checklist.request_responses(project_id,id,request_id,revision,form_revision,origin,created_at,payload)
                  VALUES($1,'imported','request',1,1,'legacy_human',clock_timestamp(),$2)")
        .bind(PROJECT).bind(&answer).execute(&f.pool).await.unwrap();
}

async fn apply_retention_answer(
    f: &Fixture,
    service: &BackupRecords,
    worker: &str,
    response: &str,
) -> ReceiptOutcome {
    let admission = f.service.mint(worker, Audience::Agent).await.unwrap();
    api::submit(
        service,
        worker,
        Some(PROJECT),
        Method::ApplyAnswer,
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
}

async fn answer_retention_request(f: &Fixture) -> String {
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
        communication::owner_write_composed(
            &f.service,
            &f.owner.access_token,
            Some(PROJECT),
            &prepared,
            signed.mutation(),
            None,
        )
        .await
        .unwrap()
        .outcome,
    );
    let response = result["responses"].as_array().unwrap().last().unwrap();
    let response_id = response["id"].as_str().unwrap();
    assert_eq!(response["origin"], "human_ui");
    response_id.to_owned()
}
