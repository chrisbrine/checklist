use super::*;

#[path = "health_reply_delivery.rs"]
mod health_reply_delivery;

pub(crate) async fn pickup_response_and_wait() {
    let case = Case::new().await;
    let agent = case.agent().await;
    let auth = Authority::new(&case.db, &agent);
    let start = OffsetDateTime::now_utc() - Duration::hours(1);
    let facts = configure(&case, &agent, start).await;
    case.db
        .store
        .observe_activity_health(&facts, PROJECT, TICKET, start + Duration::seconds(900))
        .await
        .unwrap();
    let pending = health_get(&case.db.store, &auth, &facts, PROJECT, TICKET)
        .await
        .unwrap()
        .data;
    assert_pickup_response(&case, &auth, &agent, &facts, &pending).await;
    let future = assert_overdue_reply(&case, &auth, &agent, &facts, &pending).await;
    let next = report_progress(&case, &auth, &facts, future).await;
    assert_ordinary_reply_saved_once(&case, &auth, &agent, &next, future).await;
}

async fn assert_pickup_response(
    case: &Case,
    auth: &Authority,
    agent: &Credentials,
    facts: &Facts,
    pending: &Value,
) {
    let args = json!({"task_id":TICKET,"request_id":pending["request_id"],
        "expected_revision":pending["revision"],"known_wait":"Awaiting the fixture artifact"});
    let receipt = answer(case, agent, facts, &args).await;
    assert_eq!(receipt["outcome"], "resumed");
    let resumed = health_get(&case.db.store, auth, facts, PROJECT, TICKET)
        .await
        .unwrap()
        .data;
    assert_eq!(resumed["state"], "current");
    assert_eq!(resumed["attention"], true);
    assert_eq!(resumed["last_progress_at"], pending["last_progress_at"]);
    assert_eq!(
        resumed["known_waits"][0]["reason"],
        "Awaiting the fixture artifact"
    );
    assert!(resumed["request_id"].is_null());
    let response_id = receipt["response_id"].as_str().unwrap();
    let reply: (String, String, String) = sqlx::query_as(
        "SELECT author_session_id::text,reply_to::text,kind FROM checklist.messages
         WHERE project_id=$1 AND task_id=$2 AND id=$3",
    )
    .bind(PROJECT)
    .bind(TICKET)
    .bind(response_id)
    .fetch_one(&case.db.pool)
    .await
    .unwrap();
    assert_eq!(
        reply,
        (
            agent.issuer_id.to_owned(),
            pending["request_id"].as_str().unwrap().into(),
            "reply".into()
        )
    );
}

async fn assert_overdue_reply(
    case: &Case,
    auth: &Authority,
    agent: &Credentials,
    facts: &Facts,
    pending: &Value,
) -> OffsetDateTime {
    let future = OffsetDateTime::now_utc() + Duration::minutes(16);
    assert!(
        case.db
            .store
            .observe_activity_health(facts, PROJECT, TICKET, future)
            .await
            .unwrap()
    );
    let overdue = health_get(&case.db.store, auth, facts, PROJECT, TICKET)
        .await
        .unwrap()
        .data;
    assert_eq!(overdue["reported_wait_overdue"], true);
    assert!(overdue["request_id"].is_null());
    assert!(
        !case
            .db
            .store
            .observe_activity_health(facts, PROJECT, TICKET, future + Duration::seconds(1))
            .await
            .unwrap()
    );
    let jobs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM checklist.worker_jobs WHERE project_id=$1")
            .bind(PROJECT)
            .fetch_one(&case.db.pool)
            .await
            .unwrap();
    assert_eq!(jobs, 0);
    let replay_args = json!({"request_id":pending["request_id"],"expected_revision":overdue["revision"],"progress":"Duplicate"});
    let replay = answer(case, agent, facts, &replay_args).await;
    assert_eq!(
        replay,
        json!({"outcome":"resumed","request_id":pending["request_id"],"replayed":true})
    );
    future
}

async fn report_progress(
    case: &Case,
    auth: &Authority,
    facts: &Facts,
    future: OffsetDateTime,
) -> Facts {
    let next = Facts {
        progress: Some(Progress {
            at: future.unix_timestamp(),
            clock: "ticket_attempt".into(),
            token: "checkpoint-2".into(),
        }),
        target: facts.target.clone(),
    };
    case.db
        .store
        .observe_activity_health(&next, PROJECT, TICKET, future)
        .await
        .unwrap();
    let progress = health_get(&case.db.store, auth, &next, PROJECT, TICKET)
        .await
        .unwrap()
        .data;
    assert_eq!(progress["known_waits"], json!([]));
    assert_eq!(progress["attention"], false);

    next
}

async fn assert_ordinary_reply_saved_once(
    case: &Case,
    auth: &Authority,
    agent: &Credentials,
    next: &Facts,
    future: OffsetDateTime,
) {
    // The other normal worker route saves the original reply only once.
    case.db
        .store
        .observe_activity_health(next, PROJECT, TICKET, future + Duration::minutes(15))
        .await
        .unwrap();
    let pending = health_get(&case.db.store, auth, next, PROJECT, TICKET)
        .await
        .unwrap()
        .data;
    submit_correlated_reply(case, agent, next, &pending).await;
    let exact_replies: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.messages WHERE project_id=$1 AND task_id=$2 AND reply_to=$3",
    ).bind(PROJECT).bind(TICKET).bind(pending["request_id"].as_str().unwrap())
        .fetch_one(&case.db.pool).await.unwrap();
    assert_eq!(exact_replies, 1);
}

async fn submit_correlated_reply(case: &Case, agent: &Credentials, next: &Facts, pending: &Value) {
    let note = json!({"task_id":TICKET,"reply_to":pending["request_id"],"body":"Continuing after the artifact"});
    let access = &agent.access_token;
    let subject = case
        .db
        .service
        .authenticate(access, Audience::Agent)
        .await
        .unwrap();
    let proof = case.db.service.mint(access, Audience::Agent).await.unwrap();
    let command = proof.command_id.to_string();
    let action = checklist_store_identity_service::assembly::AgentAction {
        method: "message_send",
        capability: "message_send",
        role: "worker",
        permission: Permission::Write,
    };
    let receipt = case
        .db
        .service
        .submit_agent(
            access,
            checklist_store_runtime::identity::AgentCommand {
                project: PROJECT,
                action,
                mutation: checklist_store_runtime::identity::Mutation {
                    command_id: &command,
                    admission: Some(proof.proof()),
                    signature: None,
                },
                args: &note,
            },
            async |db| correlate_health_reply(db, next, &subject, &note).await,
        )
        .await
        .unwrap();
    assert!(matches!(
        receipt.outcome,
        ReceiptOutcome::Terminal(Terminal::Success(_))
    ));
}

async fn correlate_health_reply(
    db: &mut PgConnection,
    next: &Facts,
    subject: &checklist_store_runtime::identity::Subject,
    note: &Value,
) -> Result<
    checklist_store_admission::TransactionWork<checklist_store_admission::CommandOutcome>,
    Error,
> {
    let mut sent = communication::apply(
        db,
        "message_send",
        PROJECT,
        note,
        communication::Author::Worker(subject.issuer_id()),
    )
    .await?;
    let checklist_store_admission::CommandOutcome::Complete(Terminal::Success(
        ReceiptBody::Inline(record),
    )) = &sent.outcome
    else {
        return Err(Error::Conflict);
    };
    let id = record["id"].as_str().unwrap();
    let correlated = checklist_store_runtime::activity::reconcile_health_reply(
        db, next, subject, PROJECT, TICKET, id,
    )
    .await
    .unwrap()
    .expect("correlated health reply");
    assert_eq!(correlated.outcome["outcome"], "resumed");
    assert_eq!(correlated.outcome["response_id"], id);
    sent.events.extend(correlated.events);
    Ok(sent)
}

pub(crate) async fn health_closes_once() -> Value {
    let mut queued_orders = json!({});
    for (handoff, observe_first) in [(true, false), (false, false), (true, true), (false, true)] {
        let case = HealthClose::start(handoff && !observe_first).await;
        let (first, closed) = case.check_close(handoff, observe_first).await;
        if !handoff {
            let order = if observe_first {
                "observation_first"
            } else {
                "reply_first"
            };
            queued_orders[order] = json!({
                "returned_outcome": first["outcome"], "stored_outcome": closed.0,
                "first_replayed": first["replayed"].as_bool().unwrap_or(false),
                "terminal_notices": closed.2, "later_request_kept": true
            });
        }
    }
    queued_orders
}

type TerminalHealth = (String, i64, i64);

struct HealthClose {
    case: Case,
    agent: Credentials,
    next: Credentials,
    auth: Authority,
    start: OffsetDateTime,
    request: String,
    pending_revision: Value,
}

impl HealthClose {
    async fn start(check_stale: bool) -> Self {
        let case = Case::new().await;
        let (key, machine, mut native) = case.agent_machine().await;
        let agent = case.db.agent(&key, &machine, &native).await;
        native.conversation = "next-conversation".into();
        let next = case.db.agent(&key, &machine, &native).await;
        let auth = case.owner();
        let start = OffsetDateTime::now_utc() - Duration::hours(1);
        let original = configure(&case, &agent, start).await;
        case.db
            .store
            .observe_activity_health(&original, PROJECT, TICKET, start + Duration::seconds(900))
            .await
            .unwrap();
        let pending = health_get(&case.db.store, &auth, &original, PROJECT, TICKET)
            .await
            .unwrap()
            .data;
        let fixture = Self {
            case,
            agent,
            next,
            auth,
            start,
            request: pending["request_id"].as_str().unwrap().to_owned(),
            pending_revision: pending["revision"].clone(),
        };
        if check_stale {
            fixture.assert_stale_generation(&original).await;
        }
        sqlx::query("UPDATE checklist.attempts SET state='ended' WHERE project_id=$1 AND id='activity-attempt'")
            .bind(PROJECT).execute(&fixture.case.db.pool).await.unwrap();
        fixture
    }

    async fn assert_stale_generation(&self, original: &Facts) {
        let admitted = self
            .case
            .db
            .service
            .authenticate(&self.agent.access_token, Audience::Agent)
            .await
            .unwrap();
        let mut tx = self.case.db.pool.begin().await.unwrap();
        sqlx::query("UPDATE checklist.sessions SET authorization_generation=2 WHERE id=$1")
            .bind(&self.agent.issuer_id)
            .execute(&mut *tx)
            .await
            .unwrap();
        let response = HealthAnswer {
            expected_revision: self.pending_revision.as_i64().unwrap(),
            request_id: self.request.clone(),
            progress: Some("A superseded generation cannot close the check".into()),
            known_wait: None,
        };
        assert!(matches!(
            health_respond(&mut tx, original, &admitted, PROJECT, TICKET, &response).await,
            Err(ReadError::Rule("STALE_CLAIM", _))
        ));
        tx.rollback().await.unwrap();
    }

    async fn check_close(&self, handoff: bool, observe_first: bool) -> (Value, TerminalHealth) {
        let next_facts = self.next_facts();
        let queued = Facts {
            target: None,
            progress: None,
        };
        let (facts, attempt, status) = if handoff {
            self.start_next().await;
            (&next_facts, Some("next-attempt"), "active")
        } else {
            (&queued, None, "queued")
        };
        let outcome = if !handoff && observe_first {
            "ticket_queued"
        } else {
            "fresh_claim_or_handoff_required"
        };
        self.set_status(attempt, status).await;
        if observe_first {
            self.observe(facts, 902).await;
        }
        let (first, closed) = self
            .close_original(facts, (attempt, status), outcome, handoff, observe_first)
            .await;
        self.assert_later_request(handoff, &next_facts, outcome, &closed)
            .await;
        (first, closed)
    }

    async fn close_original(
        &self,
        facts: &Facts,
        (attempt, status): (Option<&str>, &str),
        outcome: &str,
        handoff: bool,
        observe_first: bool,
    ) -> (Value, TerminalHealth) {
        let first = self.reply(facts).await;
        let open: Option<String> = sqlx::query_scalar(
            "SELECT details #>> '{work_health,open,id}' FROM checklist.tickets WHERE project_id=$1 AND id=$2",
        ).bind(PROJECT).bind(TICKET).fetch_one(&self.case.db.pool).await.unwrap();
        assert_eq!(open, None);
        self.observe(facts, 903).await;
        let closed = self.terminal().await;
        assert_eq!(
            closed,
            (outcome.into(), 2, 1),
            "handoff={handoff}, observe_first={observe_first}"
        );
        assert_eq!(first["outcome"], outcome);
        assert_eq!(first["replayed"].as_bool().unwrap_or(false), observe_first);
        let authority: (Option<String>, String) = sqlx::query_as(
            "SELECT active_attempt_id::text,status_id::text FROM checklist.tickets WHERE project_id=$1 AND id=$2",
        ).bind(PROJECT).bind(TICKET).fetch_one(&self.case.db.pool).await.unwrap();
        assert_eq!(authority, (attempt.map(str::to_owned), status.into()));

        (first, closed)
    }

    async fn assert_later_request(
        &self,
        handoff: bool,
        next_facts: &Facts,
        outcome: &str,
        closed: &TerminalHealth,
    ) {
        if !handoff {
            self.start_next().await;
            self.set_status(Some("next-attempt"), "active").await;
            self.observe(next_facts, 904).await;
        }
        self.observe(next_facts, 1801).await;
        let before = self.get(next_facts).await;
        assert!(before["request_id"].is_string());
        assert_ne!(before["request_id"], self.request.as_str());
        let replay = self.reply(next_facts).await;
        assert_eq!(
            replay,
            json!({"request_id":self.request.as_str(),"outcome":outcome,"replayed":true})
        );
        assert_eq!(self.get(next_facts).await, before);
        assert_eq!(self.terminal().await, *closed);
    }

    fn next_facts(&self) -> Facts {
        Facts {
            target: Some(HealthTarget {
                kind: "attempt".into(),
                id: "next-attempt".into(),
                phase: "implementation".into(),
                session_id: self.next.issuer_id.clone(),
                generation: 1,
            }),
            progress: Some(Progress {
                at: (self.start + Duration::seconds(901)).unix_timestamp(),
                clock: "ticket_attempt".into(),
                token: "checkpoint-2".into(),
            }),
        }
    }

    async fn start_next(&self) {
        sqlx::query("INSERT INTO checklist.attempts(project_id,id,revision,task_id,session_id,principal,phase,state,authorization_generation)
                VALUES($1,'next-attempt',1,$2,$3,$3,'implementation','active',1)")
                .bind(PROJECT).bind(TICKET).bind(&self.next.issuer_id).execute(&self.case.db.pool).await.unwrap();
    }

    async fn set_status(&self, attempt: Option<&str>, status: &str) {
        sqlx::query(
            "UPDATE checklist.tickets SET active_attempt_id=$3,status_id=$4,revision=revision+1
                         WHERE project_id=$1 AND id=$2",
        )
        .bind(PROJECT)
        .bind(TICKET)
        .bind(attempt)
        .bind(status)
        .execute(&self.case.db.pool)
        .await
        .unwrap();
    }

    async fn observe(&self, facts: &Facts, elapsed: i64) {
        self.case
            .db
            .store
            .observe_activity_health(
                facts,
                PROJECT,
                TICKET,
                self.start + Duration::seconds(elapsed),
            )
            .await
            .unwrap();
    }

    async fn get(&self, facts: &Facts) -> Value {
        health_get(&self.case.db.store, &self.auth, facts, PROJECT, TICKET)
            .await
            .unwrap()
            .data
    }

    async fn reply(&self, facts: &Facts) -> Value {
        let state = self.get(facts).await;
        answer(
            &self.case,
            &self.agent,
            facts,
            &json!({
                "task_id":TICKET,"request_id":self.request.as_str(),
                "expected_revision":state["revision"],"progress":"Late progress fixture",
            }),
        )
        .await
    }

    async fn terminal(&self) -> TerminalHealth {
        sqlx::query_as::<_, (String, i64, i64)>(
            "SELECT details->'health_request'->>'outcome',revision::bigint,
                    (SELECT count(*) FROM checklist.messages n WHERE n.project_id=$1 AND n.task_id=$2
                     AND n.body LIKE 'Work health check ' || $3::text || ' ended with outcome %.')
             FROM checklist.messages WHERE project_id=$1 AND task_id=$2 AND id=$3",
        ).bind(PROJECT).bind(TICKET).bind(self.request.as_str()).fetch_one(&self.case.db.pool).await.unwrap()
    }
}

async fn answer(case: &Case, agent: &Credentials, facts: &Facts, args: &Value) -> Value {
    let proof = case
        .db
        .service
        .mint(&agent.access_token, Audience::Agent)
        .await
        .unwrap();
    let id = proof.command_id.to_string();
    let mutation = checklist_store_runtime::identity::Mutation {
        command_id: &id,
        admission: Some(proof.proof()),
        signature: None,
    };
    let receipt = checklist_api::activity::submit_health_response(
        &case.db.service,
        &agent.access_token,
        facts,
        checklist_api::activity::HealthResponse {
            project: PROJECT,
            task: TICKET,
            args,
            mutation,
        },
    )
    .await
    .unwrap();
    match receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(value))) => value,
        other => panic!("unexpected work-health receipt: {other:?}"),
    }
}
