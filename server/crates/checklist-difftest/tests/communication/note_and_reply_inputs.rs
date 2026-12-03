use super::*;

pub(crate) async fn note_inputs() -> Value {
    let c = Case::new().await;
    let content = json!({"schema_version":1,"blocks":[
        {"block_id":"summary","type":"markdown","fallback":"**Review**"}
    ]});
    let rich = c
        .worker(
            OTHER,
            "message_send",
            json!({"task_id":TASK,"body":"**Review**","content":content}),
        )
        .await
        .unwrap();
    let (triage, epic, foreign, two, mismatch) = check_note_group_inputs(&c, &content).await;
    let copies = triage["deliveries"].as_array().unwrap();
    let orchestrator = copies
        .iter()
        .find(|copy| copy["recipient_session_id"] == c.sid(ORCHESTRATOR))
        .unwrap();
    let holder = copies
        .iter()
        .find(|copy| copy["recipient_session_id"] == c.sid(HOLDER))
        .unwrap();
    let (mixed_note, invalid_html) = check_mixed_content(&c).await;
    let (media, media_note, media_refusal) = check_media_scope(&c).await;
    let db_group: (Option<String>,Option<String>) = sqlx::query_as(
        "SELECT triage_id::text,epic_id::text FROM checklist.messages WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(id(&triage)).fetch_one(&c.fixture.pool).await.unwrap();
    assert_eq!(db_group, (None, None));
    json!({"content_preserved":rich["content"]==content,"content_schema_version":rich["content_schema_version"],
        "content_digest":rich["content_digest"],"triage_keeps_ticket":triage["task_id"]==TASK && triage["triage_id"]=="subject-triage",
        "epic_keeps_ticket":epic["task_id"]==TASK && epic["epic_id"]=="epic",
        "ticket_route":c.copies(&triage),"foreign_group_refused":foreign=="NOT_FOUND",
        "two_groups_refused":two=="INVALID_INPUT","fallback_mismatch":mismatch,
        "routing_labels":orchestrator["triage_id"]=="triage"
            && orchestrator["label"].as_str().is_some_and(|label| label.contains("which holds"))
            && holder["label"].as_str().is_some_and(|label| label.contains("which orchestrates Communication")),
        "mixed_content_digest":mixed_note["content_digest"], "invalid_html":invalid_html,
        "valid_media":media_note["content"]==media,"cross_ticket_media":media_refusal})
}

pub(crate) async fn receipt_privacy() -> Value {
    let c = Case::new().await;
    let note = c
        .owner_note(json!({"task_id":TASK,"body":"Receipt projection",
        "recipient":{"kind":"session","session_id":c.sid(HOLDER)}}))
        .await;
    let transport = json!({"route":"codex_app_queue","result":"provider_accepted","source":"vscode",
         "queued_item_id":"synthetic-queue-item","open_exit_status":0,"reason_code":"synthetic-private-marker",
         "provider_path":"synthetic-private-marker"});
    sqlx::query("UPDATE checklist.deliveries SET details=details || $3::jsonb WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(id(&note["deliveries"][0]))
        .bind(json!({"transport_receipt":transport,"future_adapter_private_field":"synthetic-private-marker"}))
        .execute(&c.fixture.pool).await.unwrap();
    let subject = c
        .fixture
        .service
        .authenticate(&c.agents[HOLDER].access_token, Audience::Agent)
        .await
        .unwrap();
    let mut db = c.fixture.pool.acquire().await.unwrap();
    let listed =
        communication::delivery_list(&mut db, PROJECT, id(&note), Some(TASK), None, &subject)
            .await
            .unwrap();
    let receipt = &listed["deliveries"][0];
    json!({"private_absent":!receipt.to_string().contains("synthetic-private-marker") && receipt.get("transport_receipt").is_none(),
        "recipient_exact":receipt["recipient_session_id"]==c.sid(HOLDER), "state":receipt["state"],
        "route_receipt":receipt["route_receipt"]})
}

pub(crate) async fn reply_designation() {
    let c = Case::new().await;
    let subject = c
        .fixture
        .service
        .authenticate(&c.agents[OTHER].access_token, Audience::Agent)
        .await
        .unwrap();
    let (old, old_sender, fresh) = replace_designation(&c, &subject).await;
    assert_designated_sender_generation(&c, &subject, &old_sender).await;
    assert_reply_uses_current_designation(&c, &subject, &old, &fresh).await;
}

pub(crate) async fn paged_earlier_answers() {
    let c = Case::new().await;
    let request = c
        .new_request("Unrelated current title", "Unrelated prompt")
        .await;
    sqlx::query(
        "UPDATE checklist.human_requests SET form_revision=2,state='answered',
        details=details || $3::jsonb WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(id(&request))
    .bind(
        json!({"form_history":[{"form_revision":1,"title":"Earlier title","questions":[
            {"id":"old","prompt":"Covered before revision?"}
        ]}]}),
    )
    .execute(&c.fixture.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.request_responses(project_id,id,request_id,revision,form_revision,origin,created_at,payload)
        SELECT $1,'history-' || lpad(n::text,3,'0'),$2,1,CASE WHEN n IN (1,128,130) THEN 1 ELSE 2 END,
               'legacy_human','2000-01-01', $3
        FROM generate_series(1,130) n")
        .bind(PROJECT).bind(id(&request))
        .bind(json!({"action":"answered","answers":[{"question_id":"old","text":"Earlier proof"}]}))
        .execute(&c.fixture.pool).await.unwrap();
    let mut db = c.fixture.pool.begin().await.unwrap();
    let candidate = communication::apply(&mut db,"human_request_create",PROJECT,
        &json!({"task_id":TASK,"title":"New title","questions":[{"id":"now","prompt":"Covered before revision?"}]}),
        communication::Author::Worker(c.sid(OTHER))).await.unwrap();
    let checklist_store_admission::CommandOutcome::Complete(Terminal::Failure {
        code,
        body: Some(ReceiptBody::Inline(data)),
    }) = candidate.outcome
    else {
        panic!("earlier answers should prevent duplicate work");
    };
    assert_eq!(code, "COVERED_BY_EARLIER_ANSWER");
    let matches = data["matches"].as_array().unwrap();
    assert_eq!(
        matches
            .iter()
            .map(|m| m["answer_id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["history-001", "history-128", "history-130"]
    );
    assert!(
        matches
            .iter()
            .all(|m| m["title"] == "Earlier title" && m["answers"][0]["text"] == "Earlier proof")
    );
    db.rollback().await.unwrap();
}

pub(crate) async fn chart_numbers() -> Value {
    let c = Case::new().await;
    let fixture: Value =
        serde_json::from_str(include_str!("../../fixtures/3E/chart-numbers.json")).unwrap();
    let template = fixture["wire"].as_str().unwrap().replace("$TICKET", TASK);
    let mut observations = serde_json::Map::new();
    for (label, token) in fixture["numbers"].as_object().unwrap() {
        let wire = template.replace("$NUMBER", token.as_str().unwrap());
        observations.insert(label.clone(), observe_chart_token(&c, label, &wire).await);
    }
    assert_chart_inbox_contents(&c, &observations).await;
    Value::Object(observations)
}

pub(crate) async fn large_rich_note() {
    let c = Case::new().await;
    let body = "\u{7}".repeat(32_000);
    let args = json!({"task_id":TASK,"body":body,"content":{"schema_version":1,"blocks":[
        {"block_id":"summary","type":"markdown","fallback":body}
    ]}});
    let wire = serde_json::to_vec(&args).unwrap();
    assert!(wire.len() > 256 * 1024);
    let decoded = api::decode_command_args("message_send", &wire).unwrap();
    let access = &c.agents[OTHER].access_token;
    let admission = c
        .fixture
        .service
        .mint(access, Audience::Agent)
        .await
        .unwrap();
    let command_id = admission.command_id.to_string();
    let mutation = || Mutation {
        command_id: &command_id,
        admission: Some(admission.proof()),
        signature: None,
    };
    let save = api::worker_write_composed(
        &c.fixture.service,
        access,
        PROJECT,
        &decoded,
        mutation(),
        None,
    )
    .await
    .unwrap();
    let ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Payload(payload))) = save.outcome
    else {
        panic!("rich note should receive a durable large reply");
    };
    let replay = api::worker_write_composed(
        &c.fixture.service,
        access,
        PROJECT,
        &decoded,
        mutation(),
        None,
    )
    .await
    .unwrap();
    assert!(
        matches!(replay.outcome, ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Payload(id))) if id==payload)
    );
    let bytes = payload_bytes(&c.fixture.pool, payload).await;
    let message: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(message["body"], args["body"]);
    assert_eq!(message["content"], args["content"]);
    assert_large_note_inbox(&c, &args).await;
}

pub(crate) async fn reply_project_grant() {
    let c = Case::new().await;
    let clear_sender = json!({"body":"Are you there?","expects_reply":true,
        "recipient":{"kind":"session","session_id":c.sid(HOLDER)}});
    let old_recipient = c
        .worker(OTHER, "message_send", clear_sender.clone())
        .await
        .unwrap();
    sqlx::query("UPDATE checklist.project_grants SET generation=generation+1 WHERE project_id=$1 AND issuer_id=$2")
        .bind(PROJECT).bind(c.sid(HOLDER)).execute(&c.fixture.pool).await.unwrap();
    let old_sender = c
        .worker(OTHER, "message_send", clear_sender.clone())
        .await
        .unwrap();
    sqlx::query("UPDATE checklist.project_grants SET generation=generation+1 WHERE project_id=$1 AND issuer_id=$2")
        .bind(PROJECT).bind(c.sid(OTHER)).execute(&c.fixture.pool).await.unwrap();
    let fresh = c.worker(OTHER, "message_send", clear_sender).await.unwrap();
    for old in [&old_recipient, &old_sender] {
        assert_eq!(
            old["deliveries"][0]["recipient_authorization_generation"],
            fresh["deliveries"][0]["recipient_authorization_generation"]
        );
        assert_eq!(c.worker(HOLDER,"message_send",
            json!({"body":"Answer","reply_to":id(old),"recipient":{"kind":"session","session_id":c.sid(OTHER)}}))
            .await.unwrap_err(),"FORBIDDEN");
    }
    let reply = c.worker(HOLDER,"message_send",
        json!({"body":"Answer","reply_to":id(&fresh),"recipient":{"kind":"session","session_id":c.sid(OTHER)}})).await.unwrap();
    assert_eq!(c.copies(&reply), ["other"]);
}

async fn check_note_group_inputs(
    c: &Case,
    content: &Value,
) -> (Value, Value, String, String, String) {
    sqlx::query(
        "INSERT INTO checklist.triages(project_id,id,key,revision,name)
         VALUES($1,'subject-triage','ID-T2',1,'Related Triage')",
    )
    .bind(PROJECT)
    .execute(&c.fixture.pool)
    .await
    .unwrap();
    let triage = c
        .worker(
            OTHER,
            "message_send",
            json!({"task_id":TASK,"triage_id":"subject-triage","body":"Triage context"}),
        )
        .await
        .unwrap();
    let epic = c
        .owner_note(json!({"task_id":TASK,"epic_id":"epic","body":"Epic context"}))
        .await;
    sqlx::query(
        "INSERT INTO checklist.triages(project_id,id,key,revision,name)
         VALUES($1,'foreign-triage','ID-T2',1,'Unrelated')",
    )
    .bind(OTHER_PROJECT)
    .execute(&c.fixture.pool)
    .await
    .unwrap();
    let foreign = c
        .worker(
            OTHER,
            "message_send",
            json!({"task_id":TASK,"triage_id":"foreign-triage","body":"Wrong scope"}),
        )
        .await
        .unwrap_err();
    let two = c
        .worker(
            OTHER,
            "message_send",
            json!({"task_id":TASK,"triage_id":"triage","epic_id":"epic","body":"Two groups"}),
        )
        .await
        .unwrap_err();
    let mismatch = c
        .worker(
            OTHER,
            "message_send",
            json!({"task_id":TASK,"body":"Different","content":content}),
        )
        .await
        .unwrap_err();
    (triage, epic, foreign, two, mismatch)
}

async fn check_mixed_content(c: &Case) -> (Value, String) {
    let mixed = json!({"schema_version":1,"blocks":[
        {"block_id":"table","type":"table","fallback":"Table / café",
         "columns":[{"id":"name","label":"Name"}],"rows":[["Café"]]},
        {"block_id":"chart","type":"chart","fallback":"Chart","chart_kind":"line",
         "x_label":"X","y_label":"Y","series":[{"label":"One","points":[{"x":1e-7,"y":1e20}]}]},
        {"block_id":"html","type":"html","fallback":"HTML",
         "html":"<p class='sample'>Hello &amp; <a href='https://example.com/safe'>link</a></p>",
         "css":"/* safe */ p.sample { color: #123; margin: 1px 0; }"}
    ]});
    let mixed_note = c
        .worker(
            OTHER,
            "message_send",
            json!({"task_id":TASK,"body":"Table / café\n\nChart\n\nHTML","content":mixed}),
        )
        .await
        .unwrap();
    let invalid_html = c.worker(OTHER,"message_send",json!({"task_id":TASK,"body":"Unsafe","content":{
        "schema_version":1,"blocks":[{"block_id":"html","type":"html","fallback":"Unsafe","html":"<p onclick='x'>Text</p>","css":""}]
    }})).await.unwrap_err();
    (mixed_note, invalid_html)
}

async fn check_media_scope(c: &Case) -> (Value, Value, String) {
    let sha = checklist_domain::identity::Digest::hash(b"Synthetic media fixture");
    sqlx::query("INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability,sha256)
        VALUES($1,'rich-fixture-attachment',1,$2,'Synthetic media fixture','managed','available',$3)")
        .bind(PROJECT).bind(TASK).bind(sha.as_bytes()).execute(&c.fixture.pool).await.unwrap();
    let media = json!({"schema_version":1,"blocks":[{"block_id":"media","type":"media","fallback":"Media","media_kind":"text",
        "attachment_ref":{"attachment_id":"rich-fixture-attachment","sha256":sha,"representation":"original"}}]});
    let media_note = c
        .worker(
            OTHER,
            "message_send",
            json!({"task_id":TASK,"body":"Media","content":media}),
        )
        .await
        .unwrap();
    let media_refusal = c
        .worker(
            OTHER,
            "message_send",
            json!({"task_id":FREE,"body":"Media","content":media}),
        )
        .await
        .unwrap_err();
    (media, media_note, media_refusal)
}

async fn designated_sender_note(c: &Case, subject: &Subject) -> Value {
    let mut db = c.fixture.pool.begin().await.unwrap();
    let result = communication::apply(
        &mut db,
        "message_send",
        PROJECT,
        &json!({"body":"Answer the designated sender","expects_reply":true,
            "recipient":{"kind":"session","session_id":c.sid(HOLDER)}}),
        communication::Author::DesignatedWorker(subject),
    )
    .await
    .unwrap();
    let checklist_store_admission::CommandOutcome::Complete(Terminal::Success(
        ReceiptBody::Inline(note),
    )) = result.outcome
    else {
        panic!("designated sender could not create a note");
    };
    db.commit().await.unwrap();
    note
}

fn designation_target(c: &Case, revision: i64) -> Value {
    let target = c.sid(OTHER);
    json!({"action":"designate","expected_revision":revision,"session_id":target})
}

async fn replace_designation(c: &Case, subject: &Subject) -> (Value, Value, Value) {
    c.owner(None, "checklist_orchestrator_set", designation_target(c, 0))
        .await
        .unwrap();
    let args = json!({"body":"Reply across projects","expects_reply":true,
        "recipient":{"kind":"session","session_id":c.sid(OTHER)}});
    let old = c
        .owner(Some(OTHER_PROJECT), "message_send", args.clone())
        .await
        .unwrap();
    let old_sender = designated_sender_note(c, subject).await;
    let old_generation = &old["deliveries"][0]["recipient_authorization_generation"];
    c.owner(
        None,
        "checklist_orchestrator_set",
        json!({"action":"revoke","expected_revision":1}),
    )
    .await
    .unwrap();
    c.owner(None, "checklist_orchestrator_set", designation_target(c, 2))
        .await
        .unwrap();
    let fresh = c
        .owner(Some(OTHER_PROJECT), "message_send", args)
        .await
        .unwrap();
    assert_eq!(
        &fresh["deliveries"][0]["recipient_authorization_generation"],
        old_generation
    );
    (old, old_sender, fresh)
}

async fn assert_designated_sender_generation(c: &Case, subject: &Subject, old_sender: &Value) {
    let reply_to_sender = |note: &Value| {
        json!({"body":"Answer","reply_to":id(note),
            "recipient":{"kind":"session","session_id":c.sid(OTHER)}})
    };
    assert_eq!(
        c.worker(HOLDER, "message_send", reply_to_sender(old_sender))
            .await
            .unwrap_err(),
        "FORBIDDEN"
    );
    let fresh_sender = designated_sender_note(c, subject).await;
    let reply = c
        .worker(HOLDER, "message_send", reply_to_sender(&fresh_sender))
        .await
        .unwrap();
    assert_eq!(c.copies(&reply), ["other"]);
}

async fn assert_reply_uses_current_designation(
    c: &Case,
    subject: &Subject,
    old: &Value,
    fresh: &Value,
) {
    for (note, allowed) in [(old, false), (fresh, true), (fresh, false)] {
        let mut db = c.fixture.pool.begin().await.unwrap();
        let reply = communication::apply(
            &mut db,
            "message_send",
            OTHER_PROJECT,
            &json!({"body":"Answer","reply_to":id(note)}),
            communication::Author::DesignatedWorker(subject),
        )
        .await
        .unwrap();
        let checklist_store_admission::CommandOutcome::Complete(terminal) = reply.outcome else {
            panic!("reply was queued");
        };
        if allowed {
            assert!(matches!(terminal, Terminal::Success(_)), "{terminal:?}");
        } else {
            assert!(
                matches!(&terminal, Terminal::Failure { code, .. } if code == "FORBIDDEN"),
                "{terminal:?}"
            );
        }
        db.commit().await.unwrap();
    }
    let used: Vec<bool> = sqlx::query_scalar(
        "SELECT (details->>'reply_used')::bool FROM checklist.messages
        WHERE project_id=$1 AND id::text=ANY($2) ORDER BY storage_order",
    )
    .bind(OTHER_PROJECT)
    .bind([id(old), id(fresh)].as_slice())
    .fetch_all(&c.fixture.pool)
    .await
    .unwrap();
    assert_eq!(used, [false, true]);
}

async fn observe_chart_token(c: &Case, label: &str, wire: &str) -> Value {
    let args = match api::decode_command_args("message_send", wire.as_bytes()) {
        Ok(args) => args,
        Err(Error::InvalidInput) => {
            return json!({"refused": true});
        }
        Err(error) => panic!("{label}: unexpected chart decode error: {error}"),
    };
    let receipt = if label == "unsigned_overflow" {
        let signed =
            sign_command(&c.fixture, "message_send", Some(PROJECT), args.normalized()).await;
        api::owner_write_composed(
            &c.fixture.service,
            &c.fixture.owner.access_token,
            Some(PROJECT),
            &args,
            signed.mutation(),
            None,
        )
        .await
    } else {
        c.worker_receipt(OTHER, PROJECT, &args).await
    }
    .unwrap();
    let ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Payload(payload))) =
        receipt.outcome
    else {
        panic!("rich note did not receive a durable payload");
    };
    let wire = String::from_utf8(payload_bytes(&c.fixture.pool, payload).await).unwrap();
    let saved: Value = serde_json::from_str(&wire).unwrap();
    let (content, digest): (String, String) = sqlx::query_as(
        "SELECT content_source, details->>'content_digest'
         FROM checklist.messages WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(id(&saved))
    .fetch_one(&c.fixture.pool)
    .await
    .unwrap();
    assert_eq!(saved["content_digest"], digest);
    assert!(wire.contains(&format!(r#""content":{content}"#)));
    json!({"content":content,"content_digest":digest})
}

async fn assert_chart_inbox_contents(c: &Case, observations: &serde_json::Map<String, Value>) {
    let holder = c
        .fixture
        .service
        .authenticate(&c.agents[HOLDER].access_token, Audience::Agent)
        .await
        .unwrap();
    let mut db = c.fixture.pool.begin().await.unwrap();
    let inbox = communication::inbox(
        &mut db,
        &holder,
        Some(PROJECT),
        &[PROJECT.into()],
        false,
        vec![],
    )
    .await
    .unwrap();
    for content in observations
        .values()
        .filter_map(|entry| entry["content"].as_str())
    {
        let field = format!(r#""content":{content}"#);
        assert_eq!(inbox.get().matches(&field).count(), 2);
    }
    db.commit().await.unwrap();
}

async fn assert_large_note_inbox(c: &Case, args: &Value) {
    let holder = c
        .fixture
        .service
        .authenticate(&c.agents[HOLDER].access_token, Audience::Agent)
        .await
        .unwrap();
    let mut db = c.fixture.pool.begin().await.unwrap();
    let picked = decoded_inbox(
        &mut db,
        &holder,
        Some(PROJECT),
        &[PROJECT.into()],
        false,
        vec![],
    )
    .await
    .unwrap();
    assert_eq!(picked["messages"][0]["content"], args["content"]);
    db.commit().await.unwrap();
}
