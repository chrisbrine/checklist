use crate::identity_fixture::{
    Fixture, Key, OTHER_PROJECT, PROJECT, machine_approval, native_binding, pair, sign_command,
};
use checklist_api::communication as api;
use checklist_domain::identity::{Audience, EnrollmentPurpose, KeyPurpose, Permission};
use checklist_store::{
    Error,
    admission::{
        Access, Authorize, Caller, IssuerKind, Receipt, ReceiptBody, ReceiptOutcome, Scope,
        Terminal,
    },
    communication::{self, ReceivedQuery},
    identity::{AuthError, Credentials, Mutation, Subject},
    projects::ReadError,
    queues::{DeliveryDisposition, Job, WorkerLane, enqueue_job},
};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

const TASK: &str = "communication-ticket";
const FREE: &str = "no-current-handlers";
const HOLDER: usize = 0;
const ORCHESTRATOR: usize = 1;
const OTHER: usize = 2;

struct Case {
    fixture: Fixture,
    machine: Credentials,
    agents: Vec<Credentials>,
}

impl Case {
    async fn new() -> Self {
        let fixture = Fixture::new().await;
        fixture.store.prepare_event_window().await.unwrap();
        let key = Key::new();
        let mut approval = machine_approval(Permission::Write);
        let capabilities = api::WORKER_COMMANDS
            .iter()
            .copied()
            .chain(["session_inbox", "message_delivery_list"])
            .map(str::to_owned)
            .collect();
        approval.workspaces[0].capabilities = capabilities;
        let target = key.target("communication-machine", KeyPurpose::MachineAttestation);
        let purpose = EnrollmentPurpose::MachineEnroll;
        let signed = sign_command(
            &fixture,
            "POST /v1/auth/machines/enrollments",
            None,
            &json!({"purpose":purpose,"target":target,"machine":approval}),
        )
        .await;
        let approved = fixture
            .service
            .approve_enrollment(
                &fixture.owner.access_token,
                signed.mutation(),
                target,
                Some(approval.clone()),
                purpose,
            )
            .await
            .unwrap()
            .1
            .unwrap();
        let machine = pair(&fixture.service, Audience::Machine, &approved, &key).await;
        let mut agents = Vec::new();
        for n in 0..3 {
            let mut binding = native_binding();
            binding.conversation = format!("communication-{n}");
            binding
                .capabilities
                .clone_from(&approval.workspaces[0].capabilities);
            agents.push(fixture.agent(&key, &machine, &binding).await);
        }
        sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES($1),($2)")
            .bind(PROJECT)
            .bind(OTHER_PROJECT)
            .execute(&fixture.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,'epic','ID-E1',1,'Synthetic')")
            .bind(PROJECT).execute(&fixture.pool).await.unwrap();
        sqlx::query("INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
            SELECT $1,name,1,name,name,position FROM unnest(ARRAY['queued','active','done','canceled']) WITH ORDINALITY s(name,position)")
            .bind(PROJECT).execute(&fixture.pool).await.unwrap();
        sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness)
            VALUES($1,$2,'ID-1',1,'epic','active','Communication','ready'),($1,$3,'ID-2',1,'epic','queued','Pickup','ready')")
            .bind(PROJECT).bind(TASK).bind(FREE).execute(&fixture.pool).await.unwrap();
        sqlx::query("INSERT INTO checklist.attempts(project_id,id,revision,task_id,session_id,principal,phase,state,authorization_generation)
            VALUES($1,'attempt',1,$2,$3,$3,'implementation','active',1)")
            .bind(PROJECT).bind(TASK).bind(&agents[HOLDER].issuer_id).execute(&fixture.pool).await.unwrap();
        sqlx::query("UPDATE checklist.tickets SET active_attempt_id='attempt' WHERE project_id=$1 AND id=$2")
            .bind(PROJECT).bind(TASK).execute(&fixture.pool).await.unwrap();
        sqlx::query("INSERT INTO checklist.triages(project_id,id,key,revision,name) VALUES($1,'triage','ID-T1',1,'Communication')")
            .bind(PROJECT).execute(&fixture.pool).await.unwrap();
        sqlx::query("INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at)
            VALUES($1,'member',1,'triage',$2,clock_timestamp())")
            .bind(PROJECT).bind(TASK).execute(&fixture.pool).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.triage_orchestrations
            (project_id,id,revision,triage_id,session_id,authorization_generation,state,started_at)
            VALUES($1,'orchestration',1,'triage',$2,1,'active',clock_timestamp())",
        )
        .bind(PROJECT)
        .bind(&agents[ORCHESTRATOR].issuer_id)
        .execute(&fixture.pool)
        .await
        .unwrap();
        Self {
            fixture,
            machine,
            agents,
        }
    }

    fn sid(&self, agent: usize) -> &str {
        &self.agents[agent].issuer_id
    }

    async fn worker_at(
        &self,
        agent: usize,
        project: &str,
        method: &str,
        args: Value,
    ) -> Result<Value, String> {
        let args = api::decode_command_args(method, &serde_json::to_vec(&args).unwrap())
            .map_err(|error| error.code().to_owned())?;
        self.worker_decoded(agent, project, &args).await
    }

    async fn worker_decoded(
        &self,
        agent: usize,
        project: &str,
        args: &api::CommandArgs<'_>,
    ) -> Result<Value, String> {
        unpack(
            &self.fixture.pool,
            self.worker_receipt(agent, project, args).await,
        )
        .await
    }

    async fn worker_receipt(
        &self,
        agent: usize,
        project: &str,
        args: &api::CommandArgs<'_>,
    ) -> Result<Receipt, AuthError> {
        let token = &self.agents[agent].access_token;
        let admission = self
            .fixture
            .service
            .mint(token, Audience::Agent)
            .await
            .unwrap();
        let mutation = Mutation {
            command_id: &admission.command_id.to_string(),
            admission: Some(admission.proof()),
            signature: None,
        };
        api::worker_write(&self.fixture.service, token, project, args, mutation).await
    }

    async fn worker(&self, agent: usize, method: &str, args: Value) -> Result<Value, String> {
        self.worker_at(agent, PROJECT, method, args).await
    }

    async fn owner(
        &self,
        project: Option<&str>,
        method: &str,
        args: Value,
    ) -> Result<Value, String> {
        let args = match api::decode_command_args(method, &serde_json::to_vec(&args).unwrap()) {
            Ok(args) => args,
            Err(error) => return Err(error.code().into()),
        };
        let signed = sign_command(&self.fixture, method, project, args.normalized()).await;
        unpack(
            &self.fixture.pool,
            api::owner_write(
                &self.fixture.service,
                &self.fixture.owner.access_token,
                project,
                &args,
                signed.mutation(),
            )
            .await,
        )
        .await
    }

    async fn owner_note(&self, args: Value) -> Value {
        self.owner(Some(PROJECT), "message_send", args)
            .await
            .unwrap()
    }

    fn copies(&self, value: &Value) -> Vec<&'static str> {
        let mut copies: Vec<_> = value["deliveries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|delivery| {
                let session = delivery["recipient_session_id"].as_str().unwrap();
                match self
                    .agents
                    .iter()
                    .position(|s| s.issuer_id == session)
                    .unwrap()
                {
                    HOLDER => "holder",
                    ORCHESTRATOR => "orchestrator",
                    _ => "other",
                }
            })
            .collect();
        copies.sort();
        copies
    }

    async fn new_request(&self, title: &str, prompt: &str) -> Value {
        self.worker(OTHER,"human_request_create",json!({"task_id":TASK,"title":title,"questions":[
            {"id":"owner-choice","prompt":prompt},{"id":"evidence","type":"check","prompt":"Was the demo checked?"}
        ]})).await.unwrap()
    }
}

async fn unpack(pool: &PgPool, reply: Result<Receipt, AuthError>) -> Result<Value, String> {
    match reply {
        Ok(receipt) => match receipt.outcome {
            ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(value))) => Ok(value),
            ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Payload(id))) => {
                Ok(serde_json::from_slice(&payload_bytes(pool, id).await).unwrap())
            }
            ReceiptOutcome::Terminal(Terminal::Failure { code, .. }) => Err(code),
            other => panic!("unexpected receipt: {other:?}"),
        },
        Err(AuthError::Store(error)) if error.sqlstate().is_some() => {
            Err(format!("{} ({})", error.code(), error.sqlstate().unwrap()))
        }
        Err(error) => Err(error.code().into()),
    }
}

fn id(object: &Value) -> &str {
    object["id"].as_str().unwrap()
}

async fn payload_bytes(pool: &PgPool, id: Uuid) -> Vec<u8> {
    sqlx::query_scalar::<_, Vec<u8>>(
        "SELECT data FROM checklist.payload_parts WHERE payload_id=$1 ORDER BY ordinal",
    )
    .bind(id)
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .flatten()
    .collect()
}

async fn decoded_inbox(
    db: &mut PgConnection,
    caller: &Subject,
    explicit_project: Option<&str>,
    eligible_projects: &[String],
    designated: bool,
    recovery: Vec<Value>,
) -> Result<Value, ReadError> {
    let raw = communication::inbox(
        db,
        caller,
        explicit_project,
        eligible_projects,
        designated,
        recovery,
    )
    .await?;
    Ok(serde_json::from_str(raw.get()).unwrap())
}

pub async fn routing() -> Value {
    let c = Case::new().await;
    let ordinary = c
        .worker(
            OTHER,
            "message_send",
            json!({"task_id":TASK,"body":"Current handlers"}),
        )
        .await
        .unwrap();
    let holder = c
        .worker(
            OTHER,
            "message_send",
            json!({"task_id":TASK,"body":"Holder","audience":"holder"}),
        )
        .await
        .unwrap();
    let orchestrator = c
        .worker(
            OTHER,
            "message_send",
            json!({"task_id":TASK,"body":"Coordinator","audience":"orchestrator"}),
        )
        .await
        .unwrap();
    let explicit = c
        .worker(
            HOLDER,
            "message_send",
            json!({"task_id":TASK,"body":"One target",
        "recipient":{"kind":"session","session_id":c.sid(OTHER)}}),
        )
        .await
        .unwrap();
    let invalid = c
        .worker(
            OTHER,
            "message_send",
            json!({"task_id":TASK,"body":"Bad target",
        "recipient":{"kind":"session","session_id":c.sid(HOLDER),"generation":"1"}}),
        )
        .await
        .unwrap_err();
    let refused = c
        .owner(
            Some(PROJECT),
            "message_send",
            json!({"task_id":TASK,"body":"Protected",
        "requires_action":true,"audience":"holder"}),
        )
        .await
        .unwrap_err();
    assert_eq!(
        c.worker(
            OTHER,
            "message_send",
            json!({"task_id":TASK,"body":"A quoted owner direction",
        "requires_action":true})
        )
        .await
        .unwrap_err(),
        "HUMAN_CHANNEL_REQUIRED"
    );
    let protected = c
        .owner_note(json!({"task_id":TASK,"body":"Owner direction","requires_action":true}))
        .await;
    assert_eq!(protected["origin"], "human_ui");
    let pickup = c
        .worker(
            OTHER,
            "message_send",
            json!({"task_id":FREE,"body":"Pending"}),
        )
        .await
        .unwrap();
    assert_eq!(pickup["pickup_pending"], true);
    let mut db = c.fixture.pool.begin().await.unwrap();
    sqlx::query("INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at)
        VALUES($1,'pickup-member',1,'triage',$2,clock_timestamp())")
        .bind(PROJECT).bind(FREE).execute(&mut *db).await.unwrap();
    let picked = communication::pickup(&mut db, PROJECT, None, Some("triage"), c.sid(ORCHESTRATOR))
        .await
        .unwrap()
        .outcome;
    assert_eq!(
        picked["saved_notes_delivered"][0]["message_id"],
        id(&pickup)
    );
    let recheck =
        communication::pickup(&mut db, PROJECT, None, Some("triage"), c.sid(ORCHESTRATOR))
            .await
            .unwrap()
            .outcome;
    assert_eq!(recheck["saved_notes_delivered"], json!([]));
    db.commit().await.unwrap();

    for kind in [
        checklist_domain::communication::ProtectedNotice::Verdict,
        checklist_domain::communication::ProtectedNotice::Takeover,
        checklist_domain::communication::ProtectedNotice::Handoff,
        checklist_domain::communication::ProtectedNotice::WorkHealth,
    ] {
        let mut db = c.fixture.pool.begin().await.unwrap();
        let work = communication::append_protected(
            &mut db,
            communication::ProtectedMessage {
                project: PROJECT,
                task: TASK,
                body: "Protected transition",
                kind,
            },
        )
        .await
        .unwrap();
        assert_eq!(c.copies(&work.outcome), ["holder", "orchestrator"]);
        db.commit().await.unwrap();
    }

    sqlx::query(
        "UPDATE checklist.triage_orchestrations SET authorization_generation=2 WHERE project_id=$1",
    )
    .bind(PROJECT)
    .execute(&c.fixture.pool)
    .await
    .unwrap();
    let stale = c
        .worker(
            OTHER,
            "message_send",
            json!({"task_id":TASK,"body":"Stale orchestration"}),
        )
        .await
        .unwrap();
    let stale_narrow = c
        .worker(
            OTHER,
            "message_send",
            json!({"task_id":TASK,"body":"Stale selection","audience":"orchestrator"}),
        )
        .await
        .unwrap_err();
    assert_eq!(c.copies(&stale), ["holder"]);
    json!({"default":c.copies(&ordinary),"holder_only":c.copies(&holder),"orchestrator_only":c.copies(&orchestrator),
        "explicit":c.copies(&explicit),"exact_shape_refused":invalid=="INVALID_INPUT",
        "stale_omitted":stale["delivery_omissions"][0]["state"]=="not_delivered_binding_stale"
            && stale["delivery_omissions"][0]["recipient_session_id"]==c.sid(ORCHESTRATOR)
            && stale["delivery_omissions"][0]["id"].is_null(),
        "stale_narrow_refused":stale_narrow=="RECIPIENT_CHANGED","protected_narrow_refused":refused=="INVALID_INPUT",
        "protected":c.copies(&protected),"pickup_state":pickup["delivery_status"],"pickup_copies":c.copies(&pickup).len()})
}

struct TestExternalDelivery;

impl Authorize for TestExternalDelivery {
    async fn authorize(
        &self,
        _db: &mut PgConnection,
        caller: Caller<'_>,
        scope: Scope<'_>,
        access: Access<'_>,
    ) -> Result<(), Error> {
        assert!(matches!(
            caller,
            Caller::Issuer {
                kind: IssuerKind::Machine,
                ..
            }
        ));
        assert_eq!(scope.project(), Some(PROJECT));
        assert!(matches!(access, Access::ExternalDelivery));
        Ok(())
    }
}

async fn delivery_lease(c: &Case, delivery: &str) -> checklist_store::queues::Lease {
    let mut db = c.fixture.pool.begin().await.unwrap();
    enqueue_job(
        &mut db,
        &Job {
            kind: "delivery",
            dedupe_key: delivery,
            project_id: Some(PROJECT),
            machine_id: Some(&c.machine.issuer_id),
            target_id: delivery,
            target_generation: Some(1),
        },
    )
    .await
    .unwrap();
    db.commit().await.unwrap();
    c.fixture
        .store
        .claim_jobs(
            &WorkerLane {
                kind: "delivery",
                machine_id: Some(&c.machine.issuer_id),
                owner: Uuid::new_v4(),
            },
            1,
        )
        .await
        .unwrap()
        .pop()
        .unwrap()
}

async fn stored_delivery(c: &Case, id: &str) -> (String, String, bool) {
    sqlx::query_as(
        "SELECT state,external_outcome,acknowledged_at IS NOT NULL FROM checklist.deliveries
        WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(id)
    .fetch_one(&c.fixture.pool)
    .await
    .unwrap()
}

pub async fn receipts() -> Value {
    let c = Case::new().await;
    let recipient = json!({"kind":"session","session_id":c.sid(HOLDER)});
    let owner = c
        .owner_note(
            json!({"task_id":TASK,"body":"Please reply","recipient":recipient,
        "expected_recipient_generation":"1","expects_reply":true}),
        )
        .await;
    let delivery = id(&owner["deliveries"][0]);
    let (principal,generation,authority_epoch,grant_generation): (String,i64,i64,i64) = sqlx::query_as(
        "SELECT i.principal::text,i.generation::bigint,v.authority_epoch::bigint,g.generation::bigint
         FROM checklist.issuer_bindings i JOIN checklist.project_grants g ON g.issuer_id=i.id
         CROSS JOIN checklist.installation v WHERE i.id=$1 AND g.project_id=$2",
    ).bind(&c.machine.issuer_id).bind(PROJECT).fetch_one(&c.fixture.pool).await.unwrap();
    let caller = Caller::Issuer {
        principal: &principal,
        id: &c.machine.issuer_id,
        kind: IssuerKind::Machine,
        generation,
        authority_epoch,
    };
    let scope = Scope::Project {
        id: PROJECT,
        grant_generation,
    };

    let wrong = c
        .worker(ORCHESTRATOR, "message_ack", json!({"delivery_id":delivery}))
        .await
        .unwrap_err();
    let lease = delivery_lease(&c, delivery).await;
    let first = c
        .fixture
        .store
        .admit_delivery(caller, scope, &lease, &TestExternalDelivery)
        .await
        .unwrap();
    assert_eq!(first.recipient(), c.sid(HOLDER));
    let unknown = stored_delivery(&c, delivery).await;
    let recovered_intent: Uuid=sqlx::query_scalar("SELECT intent_id FROM checklist.delivery_effect_attempts WHERE project_id=$1 AND delivery_id=$2")
        .bind(PROJECT).bind(delivery).fetch_one(&c.fixture.pool).await.unwrap();
    assert_eq!(recovered_intent, first.intent_id());
    assert!(matches!(
        c.fixture
            .store
            .admit_delivery(caller, scope, &lease, &TestExternalDelivery)
            .await,
        Err(Error::EffectRequiresReconciliation)
    ));
    c.fixture
        .store
        .record_delivery_result(
            caller,
            scope,
            &lease,
            first,
            DeliveryDisposition::Delivered {
                provider_effect_id: "synthetic-provider-receipt",
            },
            &TestExternalDelivery,
        )
        .await
        .unwrap();
    let accepted = stored_delivery(&c, delivery).await;

    let explicit = c
        .worker(
            HOLDER,
            "message_send",
            json!({"task_id":TASK,"body":"Invalid reply","reply_to":id(&owner),
        "recipient":{"kind":"session","session_id":c.sid(OTHER)}}),
        )
        .await
        .unwrap_err();
    c.worker(
        HOLDER,
        "message_send",
        json!({"task_id":TASK,"body":"Valid reply","reply_to":id(&owner)}),
    )
    .await
    .unwrap();
    let reused = c
        .worker(
            HOLDER,
            "message_send",
            json!({"task_id":TASK,"body":"Another reply","reply_to":id(&owner)}),
        )
        .await
        .unwrap_err();
    let direct = c
        .worker(
            OTHER,
            "message_send",
            json!({"body":"Project message","recipient":recipient,"expects_reply":true}),
        )
        .await
        .unwrap();
    sqlx::query("UPDATE checklist.messages SET details=jsonb_set(details,'{reply_recipient_authorization_generation}','\"2\"')
        WHERE project_id=$1 AND id=$2").bind(PROJECT).bind(id(&direct)).execute(&c.fixture.pool).await.unwrap();
    let stale = c
        .worker(
            HOLDER,
            "message_send",
            json!({"body":"Stale route","reply_to":id(&direct),
        "recipient":{"kind":"session","session_id":c.sid(OTHER)}}),
        )
        .await
        .unwrap_err();
    let ack = c
        .worker(HOLDER, "message_ack", json!({"delivery_id":delivery}))
        .await
        .unwrap();
    json!({"queued":owner["delivery_status"],"wrong_recipient_refused":wrong=="FORBIDDEN",
        "unknown_still_queued":unknown==("queued".into(),"unknown".into(),false),
        "accepted_still_queued":accepted==("queued".into(),"delivered".into(),false),
        "owner_reply_explicit_refused":explicit=="INVALID_INPUT","owner_reply_consumed":reused=="FORBIDDEN",
        "old_participant_refused":stale=="FORBIDDEN","acknowledged":ack["state"]})
}

pub async fn requests() -> Value {
    let c = Case::new().await;
    let request = c.new_request("Owner response", "What should happen?").await;
    let answer = json!({"request_id":id(&request),"expected_revision":request["revision"],"response":"answered",
        "explanation":"Inspection still pending","answers":[{"question_id":"owner-choice","text":"Continue"},
        {"question_id":"evidence","result":"not_checked"}]});
    let forged = c
        .worker(OTHER, "human_request_answer", answer.clone())
        .await
        .unwrap_err();
    let partial = c
        .owner(Some(PROJECT), "human_request_answer", answer)
        .await
        .unwrap();
    let complete=c.owner(Some(PROJECT),"human_request_answer",json!({"request_id":id(&request),
        "expected_revision":partial["revision"],"response":"answered","answers":[{"question_id":"owner-choice","text":"Continue"},
        {"question_id":"evidence","result":"passed"}]})).await.unwrap();
    let create = json!({"task_id":TASK,"title":"Another request","questions":[{"id":"owner-choice","prompt":"What should happen?"}]});
    let repeat = c
        .worker(OTHER, "human_request_create", create.clone())
        .await
        .unwrap_err();
    let mut supersede = create;
    supersede["supersedes_answer_id"] = complete["responses"][1]["id"].clone();
    supersede["supersede_reason"] = json!("New circumstances");
    let superseded = c
        .worker(OTHER, "human_request_create", supersede)
        .await
        .unwrap();
    json!({"state_after_partial":partial["state"],"partial_complete":partial["responses"][0]["complete"],
      "partial_origin":partial["responses"][0]["origin"],"partial_recipients":c.copies(&partial["message"]),
      "final_state":complete["state"],"final_complete":complete["responses"][1]["complete"],
      "worker_answer_refused":matches!(forged.as_str(),"FORBIDDEN"|"HUMAN_CHANNEL_REQUIRED"),
      "covered_refused":repeat=="COVERED_BY_EARLIER_ANSWER","superseded_allowed":superseded["state"]=="pending"})
}

pub async fn received() {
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
    let mut db = c.fixture.pool.acquire().await.unwrap();
    let query = || ReceivedQuery {
        session: c.sid(HOLDER),
        project: Some(PROJECT),
        cursor: None,
        limit: Some(1),
    };
    assert!(
        communication::received(&mut db, &agent, query(), &[0x3e; 32])
            .await
            .is_err()
    );
    let first = communication::received(&mut db, &subject, query(), &[0x3e; 32])
        .await
        .unwrap()
        .view;
    assert_eq!(first.data["items"][0]["message_id"], id(&loose));
    assert_eq!(first.data["send_target"]["recipient_generation"], "1");
    let second = communication::received(
        &mut db,
        &subject,
        ReceivedQuery {
            cursor: first.data["next_cursor"].as_str(),
            ..query()
        },
        &[0x3e; 32],
    )
    .await
    .unwrap()
    .view;
    assert_eq!(second.data["items"][0]["message_id"], id(&scoped));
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
    let mut snapshot = c.fixture.pool
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await
        .unwrap();
    let budget = std::sync::Arc::new(tokio::sync::Semaphore::new(body.len()));
    let all_bytes = budget.clone().acquire_many_owned(body.len() as u32).await.unwrap();
    let reserve = |length| {
        assert_eq!(length, body.len());
        budget.clone().try_acquire_many_owned(length as u32).ok()
    };
    // Within this snapshot, PostgreSQL counts both the length scan and the
    // separate body fetch. A busy reservation must avoid that extra scan.
    let scan_count = "SELECT (seq_scan+idx_scan)::bigint FROM pg_stat_xact_user_tables
                      WHERE schemaname='checklist' AND relname='messages'";
    let before: i64 = sqlx::query_scalar(scan_count).fetch_one(&mut *snapshot).await.unwrap();
    let refused = communication::received_body(
        &mut snapshot, &subject, c.sid(HOLDER), PROJECT, id(&scoped), reserve,
    ).await;
    assert!(matches!(refused, Err(checklist_store::projects::ReadError::Rule("PROJECTION_BUSY", _))));
    let after_refusal: i64 = sqlx::query_scalar(scan_count).fetch_one(&mut *snapshot).await.unwrap();
    drop(all_bytes);
    let (received, held) = communication::received_body(
        &mut snapshot, &subject, c.sid(HOLDER), PROJECT, id(&scoped), reserve,
    ).await.unwrap();
    let after_success: i64 = sqlx::query_scalar(scan_count).fetch_one(&mut *snapshot).await.unwrap();
    assert_eq!(after_success - after_refusal, after_refusal - before + 1);
    assert_eq!(received, body);
    assert_eq!(budget.available_permits(), 0);
    drop(held);
    snapshot.commit().await.unwrap();
    assert!(
        communication::received_body(
            &mut db, &subject, c.sid(ORCHESTRATOR), PROJECT, id(&scoped), |_| Some(()),
        ).await.is_err()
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
            &mut db,
            &subject,
            ReceivedQuery {
                limit: Some(10),
                ..query()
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

pub async fn inbox() -> Value {
    let c = Case::new().await;
    let subject = c
        .fixture
        .service
        .authenticate(&c.agents[HOLDER].access_token, Audience::Agent)
        .await
        .unwrap();
    let mut db = c.fixture.pool.acquire().await.unwrap();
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
    let all_projects = vec![OTHER_PROJECT.into(), PROJECT.into()];
    let recovery = vec![json!({"summary_id":"authority-owned-recovery"})];
    let selected = decoded_inbox(
        &mut db,
        &subject,
        Some(PROJECT),
        &all_projects,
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
    let all = decoded_inbox(&mut db, &subject, None, &all_projects, true, vec![])
        .await
        .unwrap();
    assert_eq!(all["deliveries"].as_array().unwrap().len(), 260);
    assert_eq!(all["deliveries"][0]["project_id"], OTHER_PROJECT);
    assert_eq!(all["deliveries"][130]["project_id"], PROJECT);
    assert_eq!(all["skipped_malformed"], 3);
    let second = c
        .fixture
        .service
        .authenticate(&c.agents[OTHER].access_token, Audience::Agent)
        .await
        .unwrap();
    let without_attributed = decoded_inbox(
        &mut db,
        &second,
        Some(PROJECT),
        &[PROJECT.into()],
        false,
        vec![],
    )
    .await
    .unwrap();
    assert_eq!(without_attributed["deliveries"], json!([]));
    let unrelated = decoded_inbox(
        &mut db,
        &subject,
        Some(OTHER_PROJECT),
        &all_projects,
        false,
        vec![],
    )
    .await
    .unwrap();
    let ordered = decoded_inbox(&mut db, &subject, None, &all_projects, false, vec![])
        .await
        .unwrap();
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

pub async fn designation() -> Value {
    let c = Case::new().await;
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
        communication::Author::DesignatedWorker(&subject)).await.unwrap();
    let checklist_store::admission::CommandOutcome::Complete(Terminal::Success(
        ReceiptBody::Inline(foreign),
    )) = result.outcome
    else {
        panic!("cross-project request was refused");
    };
    db.commit().await.unwrap();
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
    let mut db = c.fixture.pool.begin().await.unwrap();
    let changes = communication::apply(
        &mut db,
        "orchestrator_designation_apply_answer",
        OTHER_PROJECT,
        &json!({"request_id":id(&foreign),"response_id":id(&answer["responses"][0])}),
        communication::Author::DesignatedWorker(&subject),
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
        &subject,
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
    json!({"applied":applied["status"],"home_separate":scope==(PROJECT.into(),OTHER_PROJECT.into()),"revoked_answer_refused":true})
}

pub async fn note_inputs() -> Value {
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
    let copies = triage["deliveries"].as_array().unwrap();
    let orchestrator = copies
        .iter()
        .find(|copy| copy["recipient_session_id"] == c.sid(ORCHESTRATOR))
        .unwrap();
    let holder = copies
        .iter()
        .find(|copy| copy["recipient_session_id"] == c.sid(HOLDER))
        .unwrap();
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

pub async fn receipt_privacy() -> Value {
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

pub async fn reply_designation() {
    let c = Case::new().await;
    let target = c.sid(OTHER);
    let designate =
        |revision| json!({"action":"designate","expected_revision":revision,"session_id":target});
    let subject = c
        .fixture
        .service
        .authenticate(&c.agents[OTHER].access_token, Audience::Agent)
        .await
        .unwrap();
    let designated_sender_note = async || {
        let mut db = c.fixture.pool.begin().await.unwrap();
        let result = communication::apply(
            &mut db,
            "message_send",
            PROJECT,
            &json!({"body":"Answer the designated sender","expects_reply":true,
                "recipient":{"kind":"session","session_id":c.sid(HOLDER)}}),
            communication::Author::DesignatedWorker(&subject),
        )
        .await
        .unwrap();
        let checklist_store::admission::CommandOutcome::Complete(Terminal::Success(
            ReceiptBody::Inline(note),
        )) = result.outcome
        else {
            panic!("designated sender could not create a note");
        };
        db.commit().await.unwrap();
        note
    };
    c.owner(None, "checklist_orchestrator_set", designate(0))
        .await
        .unwrap();
    let args = json!({"body":"Reply across projects","expects_reply":true,
        "recipient":{"kind":"session","session_id":target}});
    let old = c
        .owner(Some(OTHER_PROJECT), "message_send", args.clone())
        .await
        .unwrap();
    let old_sender = designated_sender_note().await;
    let old_generation = &old["deliveries"][0]["recipient_authorization_generation"];
    c.owner(
        None,
        "checklist_orchestrator_set",
        json!({"action":"revoke","expected_revision":1}),
    )
    .await
    .unwrap();
    c.owner(None, "checklist_orchestrator_set", designate(2))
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
    let reply_to_sender = |note: &Value| {
        json!({"body":"Answer","reply_to":id(note),
            "recipient":{"kind":"session","session_id":c.sid(OTHER)}})
    };
    assert_eq!(
        c.worker(HOLDER, "message_send", reply_to_sender(&old_sender))
            .await
            .unwrap_err(),
        "FORBIDDEN"
    );
    let fresh_sender = designated_sender_note().await;
    let reply = c
        .worker(HOLDER, "message_send", reply_to_sender(&fresh_sender))
        .await
        .unwrap();
    assert_eq!(c.copies(&reply), ["other"]);
    for (note, allowed) in [(&old, false), (&fresh, true), (&fresh, false)] {
        let mut db = c.fixture.pool.begin().await.unwrap();
        let reply = communication::apply(
            &mut db,
            "message_send",
            OTHER_PROJECT,
            &json!({"body":"Answer","reply_to":id(note)}),
            communication::Author::DesignatedWorker(&subject),
        )
        .await
        .unwrap();
        let checklist_store::admission::CommandOutcome::Complete(terminal) = reply.outcome else {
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
    .bind([id(&old), id(&fresh)].as_slice())
    .fetch_all(&c.fixture.pool)
    .await
    .unwrap();
    assert_eq!(used, [false, true]);
}

pub async fn paged_earlier_answers() {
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
    let checklist_store::admission::CommandOutcome::Complete(Terminal::Failure {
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

pub async fn chart_numbers() -> Value {
    let c = Case::new().await;
    let fixture: Value =
        serde_json::from_str(include_str!("../../fixtures/3E/chart-numbers.json")).unwrap();
    let template = fixture["wire"].as_str().unwrap().replace("$TICKET", TASK);
    let mut observations = serde_json::Map::new();
    for (label, token) in fixture["numbers"].as_object().unwrap() {
        let wire = template.replace("$NUMBER", token.as_str().unwrap());
        let args = match api::decode_command_args("message_send", wire.as_bytes()) {
            Ok(args) => args,
            Err(Error::InvalidInput) => {
                observations.insert(label.clone(), json!({"refused": true}));
                continue;
            }
            Err(error) => panic!("{label}: unexpected chart decode error: {error}"),
        };
        let receipt = if label == "unsigned_overflow" {
            let signed =
                sign_command(&c.fixture, "message_send", Some(PROJECT), args.normalized()).await;
            api::owner_write(
                &c.fixture.service,
                &c.fixture.owner.access_token,
                Some(PROJECT),
                &args,
                signed.mutation(),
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
        observations.insert(
            label.clone(),
            json!({"content":content,"content_digest":digest}),
        );
    }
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
    Value::Object(observations)
}

pub async fn large_rich_note() {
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
    let save = api::worker_write(&c.fixture.service, access, PROJECT, &decoded, mutation())
        .await
        .unwrap();
    let ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Payload(payload))) = save.outcome
    else {
        panic!("rich note should receive a durable large reply");
    };
    let replay = api::worker_write(&c.fixture.service, access, PROJECT, &decoded, mutation())
        .await
        .unwrap();
    assert!(
        matches!(replay.outcome, ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Payload(id))) if id==payload)
    );
    let bytes = payload_bytes(&c.fixture.pool, payload).await;
    let message: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(message["body"], args["body"]);
    assert_eq!(message["content"], args["content"]);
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

pub async fn reply_project_grant() {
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
