use crate::identity_fixture::{
    Fixture, Key, PROJECT, machine_approval, native_binding, pair, sign_command,
};
use checklist_domain::identity::{Audience, Digest, EnrollmentPurpose, KeyPurpose, Permission};
use checklist_store::{
    Error,
    admission::{CommandOutcome, Receipt, ReceiptBody, ReceiptOutcome, Terminal, TransactionWork},
    authority::{self, Subject},
    identity::Credentials,
    projects::ReadError,
    review,
    triages::{self, WorkAttribution},
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub(super) struct Case {
    pub(super) fixture: Fixture,
    agents: Vec<Credentials>,
}

fn id(value: &Value) -> &str {
    value["id"].as_str().expect("record id")
}

fn denied(result: Result<Value, ReadError>) -> &'static str {
    match result {
        Err(ReadError::Rule(code, _)) => code,
        Err(ReadError::Auth(error)) => panic!("storage error: {error:?}"),
        Ok(_) => panic!("expected command refusal"),
    }
}

fn auth(claim: &Value) -> Value {
    json!({"attempt_id":id(claim),"claim_token":claim["claim_token"]})
}

fn receipt_body(receipt: Receipt) -> Value {
    match receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(body))) => body,
        other => panic!("expected committed inline result {other:?}"),
    }
}

fn review_fixture_methods() -> impl Iterator<Item = &'static &'static str> + Clone {
    checklist_api::review::WORKER_COMMANDS
        .iter()
        .chain(checklist_api::review::REVIEWER_COMMANDS)
        .chain(&["work_claim", "session_inbox"])
}

#[test]
fn review_fixture_enrolls_the_inbox_capability() {
    let mut methods = review_fixture_methods().copied();
    assert!(methods.clone().any(|method| method == "work_claim"));
    assert!(methods.any(|method| method == "session_inbox"));
}

impl Case {
    pub(super) async fn new() -> Self {
        // Each fixture runs all migrations. Bound concurrent migration locks in the gate's PostgreSQL.
        static MIGRATIONS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let fixture = {
            let _migration = MIGRATIONS.lock().await;
            Fixture::new().await
        };
        let key = Key::new();
        let mut approval = machine_approval(Permission::Write);
        let methods = review_fixture_methods();
        approval.workspaces[0]
            .capabilities
            .extend(methods.clone().map(|m| (*m).to_owned()));
        let target = key.target("review-machine", KeyPurpose::MachineAttestation);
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
                Some(approval),
                purpose,
            )
            .await
            .unwrap()
            .1
            .unwrap();
        let machine = pair(&fixture.service, Audience::Machine, &approved, &key).await;
        let mut agents = Vec::new();
        for n in 0..5 {
            let mut binding = native_binding();
            binding.roles.insert("reviewer".into());
            binding
                .capabilities
                .extend(methods.clone().map(|m| (*m).to_owned()));
            binding.conversation = format!("review-conversation-{n}");
            binding.native_installation = format!("review-installation-{n}");
            agents.push(fixture.agent(&key, &machine, &binding).await);
        }
        let mut db = fixture.pool.begin().await.unwrap();
        sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES($1)")
            .bind(PROJECT)
            .execute(&mut *db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,'epic','ID-E1',1,'Fixture')")
            .bind(PROJECT).execute(&mut *db).await.unwrap();
        sqlx::query("INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
            SELECT $1,name,1,name,name,position FROM unnest(ARRAY['queued','active','review','blocked','done']) WITH ORDINALITY s(name,position)")
            .bind(PROJECT).execute(&mut *db).await.unwrap();
        sqlx::query("UPDATE checklist.projects SET agent_rule_changes='allowed' WHERE id=$1")
            .bind(PROJECT)
            .execute(&mut *db)
            .await
            .unwrap();
        db.commit().await.unwrap();
        fixture.store.prepare_event_window().await.unwrap();
        Self { fixture, agents }
    }

    pub(super) fn subject(&self, n: usize) -> Subject<'_> {
        let session = &self.agents[n];
        Subject::Agent {
            session: &session.issuer_id,
            principal: &session.issuer_id,
            generation: session.issuer_generation.parse().unwrap(),
        }
    }

    pub(super) async fn task(&self, title: &str) -> Value {
        let id = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,kind,details)
          VALUES ($1,$2,$2,1,'epic','queued',$3,'ready','question','{\"acceptance_revision\":1,\"acceptance\":[]}')")
            .bind(PROJECT).bind(&id).bind(title).execute(&self.fixture.pool).await.unwrap();
        self.ticket(&id).await
    }

    async fn ticket(&self, id: &str) -> Value {
        sqlx::query_scalar("SELECT t.details || jsonb_build_object('id',t.id,'revision',t.revision,
           'active_attempt_id',t.active_attempt_id,'current_manifest_id',t.current_manifest_id,
           'status_category',s.category,'key',t.key) FROM checklist.tickets t JOIN checklist.statuses s
            ON s.project_id=t.project_id AND s.id=t.status_id WHERE t.project_id=$1 AND t.id=$2")
            .bind(PROJECT).bind(id).fetch_one(&self.fixture.pool).await.unwrap()
    }

    pub(super) async fn status(&self, task: &Value) -> String {
        self.ticket(id(task)).await["status_category"]
            .as_str()
            .unwrap()
            .into()
    }

    pub(super) async fn command(
        &self,
        agent: usize,
        method: &str,
        args: Value,
    ) -> Result<Value, ReadError> {
        let mut db = self.fixture.pool.begin().await.unwrap();
        let subject = self.subject(agent);
        sqlx::raw_sql("SET LOCAL statement_timeout='5s'; SET LOCAL lock_timeout='1s'")
            .execute(&mut *db)
            .await
            .unwrap();
        let result = if method == "batch_get" || method == "review_batch_inputs" {
            let outcome = review::batches::read(&mut db, PROJECT, method, &args, subject).await?;
            Ok(TransactionWork::new(outcome))
        } else if method.starts_with("batch_") {
            let prepared = review::batches::prepare(&mut db, PROJECT, method, &args).await?;
            review::batches::apply_with_context(
                &mut db,
                &prepared,
                method,
                &args,
                subject,
                &[],
                Some(&self.fixture.store),
            )
            .await
        } else if checklist_api::authority::COMMANDS.contains(&method) {
            let prepared = authority::prepare(&mut db, method, PROJECT, &args, None).await?;
            if method == "work_claim" && args["phase"] == "review" {
                review::validate_claim_target(&mut db, PROJECT, &args, &subject).await?;
            }
            let mut result =
                authority::apply(&mut db, &prepared, method, &args, self.subject(agent), None)
                    .await?;
            if method == "work_claim" && args["phase"] == "review" {
                result.outcome["review_requirement_snapshot"] = review::pin_review_requirements(
                    &mut db,
                    PROJECT,
                    id(&result.outcome),
                    &subject,
                )
                .await?;
            }
            Ok(result)
        } else {
            let prepared = review::prepare(&mut db, PROJECT, method, &args).await?;
            review::apply_with_store(
                &mut db,
                &prepared,
                method,
                &args,
                subject,
                &self.fixture.store,
            )
            .await
        };
        match result {
            Ok(value) => {
                db.commit().await.unwrap();
                Ok(value.outcome)
            }
            Err(error) => {
                db.rollback().await.unwrap();
                Err(error)
            }
        }
    }

    async fn claim(&self, task: &Value, agent: usize) -> Value {
        let ticket = self.ticket(id(task)).await;
        self.command(
            agent,
            "work_claim",
            json!({"task_id":id(&ticket),"expected_revision":ticket["revision"]}),
        )
        .await
        .unwrap()
    }

    pub(super) async fn submit(&self, task: &Value, agent: usize) -> Value {
        let attempt = self.claim(task, agent).await;
        self.submit_evidence(
            &attempt,
            agent,
            json!({"kind":"decision","decision":{"text":"Synthetic exact decision"}}),
        )
        .await
        .unwrap()
    }

    async fn submit_evidence(
        &self,
        attempt: &Value,
        agent: usize,
        evidence: Value,
    ) -> Result<Value, ReadError> {
        let mut args = auth(attempt);
        args["acceptance_revision"] = 1.into();
        args["evidence_manifest"] = evidence;
        self.command(agent, "work_submit", args).await
    }

    async fn selector(&self, submitted: &Value, gate: &str) -> Value {
        let task = self.ticket(id(&submitted["task"])).await;
        let request: String = sqlx::query_scalar(
            "SELECT id::text FROM checklist.review_requests WHERE project_id=$1 AND task_id=$2 AND manifest_id=$3
              AND gate=$4 AND state='queued' ORDER BY created_at DESC,id DESC LIMIT 1")
            .bind(PROJECT).bind(id(&task)).bind(submitted["manifest_id"].as_str()).bind(gate)
            .fetch_one(&self.fixture.pool).await.unwrap();
        json!({"task_id":id(&task),"expected_revision":task["revision"],"phase":"review",
            "review_request_id":request,"target_manifest_id":submitted["manifest_id"],"gate":gate})
    }

    async fn review(&self, submitted: &Value, agent: usize) -> Value {
        self.command(
            agent,
            "work_claim",
            self.selector(submitted, "review").await,
        )
        .await
        .unwrap()
    }

    async fn uploaded_report(
        &self,
        claim: &Value,
        author: usize,
        report: &review::Report<'_>,
    ) -> Uuid {
        // 4A's isolated gate proves Garage publication. This fixture supplies the
        // resulting scoped upload, exact source identity and immutable object row.
        let id = Uuid::new_v4();
        let upload = Uuid::new_v4();
        let attachment = id.to_string();
        let issuer = &self.agents[author];
        let task = claim["task_id"].as_str().unwrap();
        let mut db = self.fixture.pool.begin().await.unwrap();
        sqlx::query("INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,
                object_key,display_name,size,sha256,state,created_at,updated_at)
            VALUES($1,$1,$2,$3,'original',1,1,'fixture',$4,$5,$6,$7,'available',statement_timestamp(),statement_timestamp())")
            .bind(id).bind(PROJECT).bind(task).bind(&attachment).bind(report.title)
            .bind(i64::try_from(report.bytes.len()).unwrap()).bind(report.digest.as_bytes())
            .execute(&mut *db).await.unwrap();
        sqlx::query("INSERT INTO checklist.attachments(project_id,id,revision,task_id,artifact_id,name,mode,availability,sha256,size,details)
          VALUES($1,$2,1,$3,$2,$4,'managed','available',$5,$6,jsonb_build_object('author',$7::text,'origin','worker'))")
            .bind(PROJECT).bind(&attachment).bind(task).bind(report.title).bind(report.digest.as_bytes())
            .bind(i64::try_from(report.bytes.len()).unwrap()).bind(&issuer.issuer_id).execute(&mut *db).await.unwrap();
        sqlx::query("INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
              VALUES($1,'attachment',$2,'original',$3,$4,true)")
            .bind(id).bind(&attachment).bind(PROJECT).bind(task).execute(&mut *db).await.unwrap();
        sqlx::query("INSERT INTO checklist.uploads(id,object_id,principal,grant_generation,staging_key,expires_at,state,revision,
               issuer_id,issuer_generation,authority_epoch,incarnation,capability)
              SELECT $1,$2,$3,1,$4,statement_timestamp(),'published',1,$3,$5,i.authority_epoch,i.incarnation,'review_evidence_add'
              FROM checklist.installation i WHERE i.singleton")
            .bind(upload).bind(id).bind(&issuer.issuer_id).bind(format!("fixture-staged/{attachment}"))
            .bind(issuer.issuer_generation.parse::<i64>().unwrap()).execute(&mut *db).await.unwrap();
        db.commit().await.unwrap();
        upload
    }

    async fn attach_report(
        &self,
        agent: usize,
        args: &Value,
        upload: Uuid,
    ) -> Result<Value, ReadError> {
        let mut db = self.fixture.pool.begin().await.unwrap();
        let prepared = review::prepare(&mut db, PROJECT, "review_evidence_add", args).await?;
        let output =
            review::attach_uploaded_report(&mut db, &prepared, args, self.subject(agent), upload)
                .await?;
        db.commit().await.unwrap();
        Ok(output.outcome)
    }

    pub(super) async fn pass_input(&self, claim: &Value, agent: usize) -> Value {
        let mut db = self.fixture.pool.acquire().await.unwrap();
        let contract = review::context(&mut db,PROJECT,claim["review_request_id"].as_str().unwrap(),
            &json!({"task_id":claim["task_id"],"target_manifest_id":claim["manifest_id"],"gate":claim["gate"]}),
            &self.subject(agent)).await.unwrap()["review_contract"].clone();
        drop(db);
        let mut attachment = auth(claim);
        attachment["title"] = json!("Synthetic assessment");
        attachment["body"] =
            json!("Synthetic domain fixture inspected this exact immutable decision.");
        let input = review::report_input(&attachment).unwrap();
        let upload = self.uploaded_report(claim, agent, &input).await;
        let report = self
            .attach_report(agent, &attachment, upload)
            .await
            .unwrap();
        let reference = json!({"artifact_id":id(&report),"sha256":report["sha256"]});
        let group = |key: &str| -> Vec<Value> {
            contract[key].as_array().unwrap().iter().map(|row| json!({"requirement_id":row["id"],
                "result":"pass","rationale":"Synthetic fixture requirement observed.","evidence_refs":[reference]})).collect()
        };
        let mut verdict = verdict(claim, "pass");
        verdict["review_assessment"] = json!({"contract_sha256":contract["sha256"],
            "target_manifest_id":claim["manifest_id"],"acceptance":group("acceptance"),
            "project_requirements":group("project_requirements"),"evidence_refs":[reference],
            "instruction_coverage":contract["project_instruction_refs"],"all_applicable_project_requirements_assessed":true,
            "additional_requirements":[]});
        verdict
    }

    async fn ended(&self, claim: &Value, agent: usize) -> &'static str {
        let mut args = auth(claim);
        args["progress"] = json!("After verdict");
        denied(self.command(agent, "work_checkpoint", args).await)
    }

    pub(super) async fn triage(&self, name: &str) -> Value {
        let mut db = self.fixture.pool.begin().await.unwrap();
        let args = json!({"name":name,"purpose":"Frozen review cohort"});
        let result = self
            .triage_command(&mut db, 0, "triage_create", &args)
            .await;
        db.commit().await.unwrap();
        result
    }

    pub(super) async fn membership(&self, triage: &Value, task: &str, action: &str) {
        self.change_membership(0, triage, task, action).await;
    }

    pub(super) async fn change_membership(
        &self,
        agent: usize,
        triage: &Value,
        task: &str,
        action: &str,
    ) {
        let mut db = self.fixture.pool.begin().await.unwrap();
        let ticket = self.ticket(task).await;
        let args = json!({"triage_id":id(triage),"expected_revision":self.triage_revision(triage).await,
            "changes":[{"task_id":task,"expected_task_revision":ticket["revision"],"action":action}]});
        self.triage_command(&mut db, agent, "group_membership", &args)
            .await;
        db.commit().await.unwrap();
    }

    async fn triage_revision(&self, triage: &Value) -> i64 {
        sqlx::query_scalar(
            "SELECT revision::bigint FROM checklist.triages WHERE project_id=$1 AND id=$2",
        )
        .bind(PROJECT)
        .bind(id(triage))
        .fetch_one(&self.fixture.pool)
        .await
        .unwrap()
    }

    pub(super) async fn orchestrate(&self, agent: usize, args: Value) -> Value {
        let mut db = self.fixture.pool.begin().await.unwrap();
        let result = self
            .triage_command(&mut db, agent, "triage_orchestrate", &args)
            .await;
        db.commit().await.unwrap();
        result
    }

    async fn triage_command(
        &self,
        db: &mut PgConnection,
        agent: usize,
        method: &str,
        args: &Value,
    ) -> Value {
        let agent = &self.agents[agent];
        triages::command(
            db,
            method,
            PROJECT,
            args,
            &json!({}),
            WorkAttribution {
                principal: &agent.issuer_id,
                session: Some((&agent.issuer_id, agent.issuer_generation.parse().unwrap())),
                owner_proof: None,
            },
            &Uuid::new_v4().to_string(),
        )
        .await
        .unwrap()
        .outcome
    }

    async fn verdict_receipt(
        &self,
        agent: usize,
        admission: &checklist_store::admission::Admission,
        args: &Value,
    ) -> Value {
        let action = checklist_api::review::agent_action("review_record", false).unwrap();
        let receipt = self
            .fixture
            .service
            .submit_agent(
                &self.agents[agent].access_token,
                PROJECT,
                action,
                &admission.command_id.to_string(),
                Some(admission.proof()),
                args,
                async |db| {
                    let prepared = review::prepare(db, PROJECT, "review_record", args)
                        .await
                        .map_err(map_error)?;
                    let output = review::apply_with_store(
                        db,
                        &prepared,
                        "review_record",
                        args,
                        self.subject(agent),
                        &self.fixture.store,
                    )
                    .await
                    .map_err(map_error)?;
                    Ok(persist(output))
                },
            )
            .await
            .unwrap();
        receipt_body(receipt)
    }

    pub(super) async fn membership_id(&self, task: &Value) -> Option<String> {
        sqlx::query_scalar(
            "SELECT triage_id::text FROM checklist.triage_memberships
             WHERE project_id=$1 AND task_id=$2 AND exited_at IS NULL",
        )
        .bind(PROJECT)
        .bind(id(task))
        .fetch_optional(&self.fixture.pool)
        .await
        .unwrap()
    }

    pub(super) async fn notice(&self, task: &Value, verdict: &Value) -> Value {
        let review_id = id(verdict);
        let rows: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT m.id::text,d.recipient_session_id::text,d.state
             FROM checklist.messages m LEFT JOIN checklist.deliveries d
               ON d.project_id=m.project_id AND d.message_id=m.id
             WHERE m.project_id=$1 AND m.task_id=$2 AND m.details->>'review_id'=$3",
        )
        .bind(PROJECT)
        .bind(id(task))
        .bind(review_id)
        .fetch_all(&self.fixture.pool)
        .await
        .unwrap();
        let ids: std::collections::BTreeSet<_> = rows.iter().map(|row| &row.0).collect();
        let mut recipients: Vec<_> = rows
            .iter()
            .filter_map(|(_, session, state)| {
                let session = session.as_deref()?;
                assert_eq!(state.as_deref(), Some("queued"));
                Some(
                    match self
                        .agents
                        .iter()
                        .position(|agent| agent.issuer_id == session)
                    {
                        Some(0) => "holder",
                        Some(1) => "reviewer",
                        Some(2) => "orchestrator",
                        _ => "other",
                    },
                )
            })
            .collect();
        recipients.sort_unstable();
        let saved: Value = sqlx::query_scalar(
            "SELECT details FROM checklist.reviews WHERE project_id=$1 AND task_id=$2 AND id=$3",
        )
        .bind(PROJECT)
        .bind(id(task))
        .bind(review_id)
        .fetch_one(&self.fixture.pool)
        .await
        .unwrap();
        let message_id = return_notice_id(verdict);
        assert_eq!(message_id, return_notice_id(&saved));
        assert_eq!(message_id.is_some(), !ids.is_empty());
        json!({"count":ids.len(),"recipients":recipients,
            "saved_id_matches":message_id.is_some_and(|message| ids.iter().any(|id| id.as_str()==message))})
    }
}

fn map_error(error: ReadError) -> Error {
    match error {
        ReadError::Auth(error) => error.into(),
        ReadError::Rule(code, details) => {
            panic!("fixture command was refused: {code}: {details}")
        }
    }
}

fn persist(work: TransactionWork<Value>) -> TransactionWork<CommandOutcome> {
    let mut result = TransactionWork::new(CommandOutcome::Complete(Terminal::Success(
        ReceiptBody::Inline(work.outcome),
    )));
    result.events = work.events;
    result.wake_jobs = work.wake_jobs;
    result
}

pub(super) fn verdict(claim: &Value, label: &str) -> Value {
    let mut args = auth(claim);
    args["review_request_id"] = claim["review_request_id"].clone();
    args["target_manifest_id"] = claim["manifest_id"].clone();
    args["gate"] = claim["gate"].clone();
    args["verdict"] = json!(label);
    args["checks"] = json!([]);
    args
}

fn return_notice_id(verdict: &Value) -> Option<&str> {
    verdict["return_notice_message_id"]
        .as_str()
        .or_else(|| verdict["implementation_return"]["message_id"].as_str())
}

async fn attempt_field(case: &Case, attempt: &Value, field: &str) -> Value {
    sqlx::query_scalar(
        "SELECT to_jsonb(a)->$3::text FROM checklist.attempts a WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(id(attempt))
    .bind(field)
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap()
}

async fn manifest(case: &Case, submitted: &Value) -> Value {
    sqlx::query_scalar("SELECT details FROM checklist.manifests m WHERE project_id=$1 AND id=$2")
        .bind(PROJECT)
        .bind(submitted["manifest_id"].as_str())
        .fetch_one(&case.fixture.pool)
        .await
        .unwrap()
}

async fn request(case: &Case, request_id: &str) -> Value {
    let mut connection = case.fixture.pool.acquire().await.unwrap();
    review::request_view(&mut connection, PROJECT, request_id)
        .await
        .unwrap()
}

pub async fn submission() -> Value {
    let case = Case::new().await;
    let task = case.task("Submission").await;
    let attempt = case.claim(&task, 0).await;
    let mut missing = auth(&attempt);
    missing["acceptance_revision"] = 1.into();
    let no_evidence = denied(case.command(0, "work_submit", missing).await);
    let submitted = case
        .submit_evidence(
            &attempt,
            0,
            json!({"kind":"decision","decision":{"text":"Synthetic exact decision"}}),
        )
        .await
        .unwrap();
    let alternative = case.submit(&case.task("Wrong target").await, 0).await;
    let mut wrong = case.selector(&submitted, "review").await;
    wrong["review_request_id"] = alternative["review_request_ids"][0].clone();
    let wrong = denied(case.command(1, "work_claim", wrong).await);
    let ticket = case.ticket(id(&task)).await;
    let request = request(&case, submitted["review_request_ids"][0].as_str().unwrap()).await;
    let manifest = manifest(&case, &submitted).await;
    let decision = &manifest["evidence"]["decision"];
    json!({"missing_evidence":no_evidence,"status":ticket["status_category"],
        "implementation_state":attempt_field(&case,&attempt,"state").await,
        "evidence_kind":manifest["evidence"]["kind"],"decision_text":decision["text"],
        "decision_digest_valid":decision["sha256"] == json!(Digest::hash(decision["text"].as_str().unwrap().as_bytes())),
        "old_authority":case.ended(&attempt,0).await,
        "target_matches_ticket":ticket["current_manifest_id"] == submitted["manifest_id"],
        "request_state":request["state"],"request_target_matches":request["manifest_id"] == submitted["manifest_id"],
        "wrong_ticket_target":wrong})
}

pub async fn independence() -> Value {
    let case = Case::new().await;
    let task = case.task("Recorded contributors").await;
    let initial = case.claim(&task, 0).await;
    let mut delegation = auth(&initial);
    delegation["child_session_id"] = json!(case.agents[1].issuer_id);
    delegation["purpose"] = json!("Synthetic accepted contributor");
    let offer = case.command(0, "work_delegate", delegation).await.unwrap();
    let child = case
        .command(1, "work_child_accept", json!({"delegation_id":id(&offer)}))
        .await
        .unwrap();
    let mut release = auth(&child);
    release["reason"] = json!("Synthetic delegated implementation complete");
    case.command(1, "work_release", release).await.unwrap();
    let current = case.ticket(id(&task)).await;
    let next = case
        .command(
            2,
            "work_takeover",
            json!({"task_id":id(&task),"expected_revision":current["revision"],
        "reason":"Synthetic replacement holder"}),
        )
        .await
        .unwrap();
    let submitted = case
        .submit_evidence(
            &next,
            2,
            json!({"kind":"decision","decision":{"text":"Synthetic exact decision"}}),
        )
        .await
        .unwrap();
    let selector = case.selector(&submitted, "review").await;
    let prior_holder = denied(case.command(0, "work_claim", selector.clone()).await);
    let accepted_child = denied(case.command(1, "work_claim", selector.clone()).await);
    let current_holder = denied(case.command(2, "work_claim", selector.clone()).await);
    case.command(3, "work_claim", selector).await.unwrap();
    json!({"prior_holder":prior_holder,"accepted_child":accepted_child,"current_holder":current_holder,
        "independent_status":case.status(&task).await})
}

async fn verdict_input(case: &Case, claim: &Value, variant: &str) -> Value {
    match variant {
        "pass" => case.pass_input(claim, 1).await,
        "reject" => verdict(claim, "reject"),
        "reviewer_blocked" => verdict(claim, "blocked"),
        "implementation_blocked" => {
            let mut args = verdict(claim, "blocked");
            args["blocked_on"] = json!("implementation");
            args["reason"] = json!("Implementation data required");
            args
        }
        "not_run" => {
            let mut args = verdict(claim, "not_run");
            args["check"] = json!("Synthetic observation");
            args["reason"] = json!("Missing fixture");
            args
        }
        "evidence_missing" | "unavailable_holder" => {
            let mut args = verdict(claim, "evidence_missing");
            args["reason"] = json!("Supplemental fixture required");
            args
        }
        _ => panic!("unknown verdict fixture {variant}"),
    }
}

pub async fn verdicts() -> Value {
    let case = Case::new().await;
    let mut projected = serde_json::Map::new();
    for variant in [
        "pass",
        "reject",
        "evidence_missing",
        "not_run",
        "implementation_blocked",
        "reviewer_blocked",
        "unavailable_holder",
    ] {
        let author = if variant == "unavailable_holder" {
            3
        } else {
            0
        };
        let task = case.task(variant).await;
        let submitted = case.submit(&task, author).await;
        let claim = case.review(&submitted, 1).await;
        let args = verdict_input(&case, &claim, variant).await;
        if variant == "unavailable_holder" {
            sqlx::query("UPDATE checklist.sessions SET state='ended',ended_at=statement_timestamp() WHERE id=$1")
                .bind(&case.agents[author].issuer_id).execute(&case.fixture.pool).await.unwrap();
        }
        let admission = case
            .fixture
            .service
            .mint(&case.agents[1].access_token, Audience::Agent)
            .await
            .unwrap();
        let first = case.verdict_receipt(1, &admission, &args).await;
        let replay = case.verdict_receipt(1, &admission, &args).await;
        let state = case.ticket(id(&task)).await;
        let request = request(&case, claim["review_request_id"].as_str().unwrap()).await;
        let route = &first["implementation_return"];
        let mut row = json!({"status":state["status_category"],"attempt_state":attempt_field(&case,&claim,"state").await,
            "request_state":request["state"],"completed":first["completion"]["completed"],
            "has_active_attempt":!state["active_attempt_id"].is_null(),"has_target":!state["current_manifest_id"].is_null(),
            "return_state":route["state"],"returned_to_implementer":route["session_id"] == case.agents[author].issuer_id,
            "no_disclosed_token":route["claim_token"].is_null(),"replay_equal":first==replay,
            "old_authority":case.ended(&claim,1).await});
        if variant == "reviewer_blocked" {
            case.review(&submitted, 2).await;
            row["another_reviewer_can_claim"] = true.into();
        } else if variant == "unavailable_holder" {
            case.claim(&task, 2).await;
            row["another_implementer_can_claim"] = true.into();
        }
        projected.insert(variant.into(), row);
    }
    Value::Object(projected)
}

pub async fn return_triage() -> Value {
    let case = Case::new().await;
    let implementing = case
        .orchestrate(2, json!({"action":"start","name":"Implementation Triage"}))
        .await;
    let reviewing = case
        .orchestrate(1, json!({"action":"start","name":"Review Triage"}))
        .await;
    let mut rows = serde_json::Map::new();
    for (name, variant) in [
        ("reject", "reject"),
        ("evidence_missing", "evidence_missing"),
        ("not_run", "not_run"),
        ("implementation_blocked", "implementation_blocked"),
        ("reviewer_blocked", "reviewer_blocked"),
        ("pass", "pass"),
        ("finished", "evidence_missing"),
    ] {
        let task = case.task(name).await;
        case.change_membership(2, &implementing, id(&task), "add")
            .await;
        let submitted = case.submit(&task, 0).await;
        let claim = case.review(&submitted, 1).await;
        assert_eq!(
            case.membership_id(&task).await.as_deref(),
            Some(id(&reviewing))
        );
        if name == "finished" {
            case.orchestrate(
                2,
                json!({"action":"finish","triage_id":id(&implementing),
                "expected_revision":case.triage_revision(&implementing).await}),
            )
            .await;
        }
        let args = verdict_input(&case, &claim, variant).await;
        let admission = case
            .fixture
            .service
            .mint(&case.agents[1].access_token, Audience::Agent)
            .await
            .unwrap();
        let first = case.verdict_receipt(1, &admission, &args).await;
        let replay = case.verdict_receipt(1, &admission, &args).await;
        let membership = match case.membership_id(&task).await.as_deref() {
            Some(group) if group == id(&implementing) => "implementation",
            Some(group) if group == id(&reviewing) => "review",
            None => "none",
            Some(group) => panic!("unexpected membership {group}"),
        };
        let notice = case.notice(&task, &first).await;
        rows.insert(
            name.into(),
            json!({"status":case.status(&task).await,"membership":membership,
            "notice":notice,"replay_equal":first==replay}),
        );
    }
    check_same_session_roles(&case, &reviewing).await;
    Value::Object(rows)
}

async fn check_same_session_roles(case: &Case, reviewing: &Value) {
    let task = case.task("Reviewer also holds the return Triage").await;
    case.change_membership(1, reviewing, id(&task), "add").await;
    let submitted = case.submit(&task, 0).await;
    let claim = case.review(&submitted, 1).await;
    let reject = case
        .command(1, "review_record", verdict(&claim, "reject"))
        .await
        .unwrap();
    assert_eq!(
        case.membership_id(&task).await.as_deref(),
        Some(id(reviewing))
    );
    assert_eq!(
        case.notice(&task, &reject).await,
        json!({"count":0,"recipients":[],"saved_id_matches":false})
    );

    let implementing = case
        .orchestrate(
            0,
            json!({"action":"start","name":"Holder also orchestrates"}),
        )
        .await;
    let task = case.task("One copy for both recipient roles").await;
    let submitted = case.submit(&task, 0).await;
    let claim = case.review(&submitted, 1).await;
    let args = verdict_input(case, &claim, "evidence_missing").await;
    let returned = case.command(1, "review_record", args).await.unwrap();
    assert_eq!(
        case.membership_id(&task).await.as_deref(),
        Some(id(&implementing))
    );
    assert_eq!(
        case.notice(&task, &returned).await,
        json!({"count":1,"recipients":["holder"],"saved_id_matches":true})
    );
}

pub async fn ungrouped_return() {
    let case = Case::new().await;
    let reviewing = case
        .orchestrate(1, json!({"action":"start","name":"Review Triage"}))
        .await;
    for variant in [
        "evidence_missing",
        "reject",
        "not_run",
        "implementation_blocked",
    ] {
        let task = case.task(variant).await;
        let submitted = case.submit(&task, 0).await;
        assert_eq!(case.membership_id(&task).await, None);
        let claim = case.review(&submitted, 1).await;
        assert_eq!(
            case.membership_id(&task).await.as_deref(),
            Some(id(&reviewing))
        );
        let first = case
            .command(
                1,
                "review_record",
                verdict_input(&case, &claim, variant).await,
            )
            .await
            .unwrap();
        assert_eq!(
            case.membership_id(&task).await,
            None,
            "{variant} kept the review Triage"
        );
        let (status, notice) = if variant == "reject" {
            (
                "queued",
                json!({"count":0,"recipients":[],"saved_id_matches":false}),
            )
        } else {
            (
                "active",
                json!({"count":1,"recipients":["holder"],"saved_id_matches":true}),
            )
        };
        assert_eq!(case.status(&task).await, status);
        assert_eq!(case.notice(&task, &first).await, notice);
    }
}

pub async fn gates() -> Value {
    let case = Case::new().await;
    sqlx::query("UPDATE checklist.projects SET details=jsonb_build_object('policy',jsonb_build_object('required_gates',jsonb_build_array('review','human_approval'))) WHERE id=$1")
        .bind(PROJECT).execute(&case.fixture.pool).await.unwrap();
    let task = case.task("Two required gates").await;
    let attempt = case.claim(&task, 0).await;
    let sha = Digest::hash(b"Synthetic immutable candidate");
    let artifact = "synthetic-candidate";
    let object = Uuid::new_v4();
    sqlx::query("INSERT INTO checklist.attachments(project_id,id,revision,task_id,artifact_id,name,mode,availability,sha256,size)
        VALUES ($1,$2,1,$3,$2,'candidate.txt','managed','available',$4,29)")
        .bind(PROJECT).bind(artifact).bind(id(&task)).bind(sha.as_bytes()).execute(&case.fixture.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,
        object_key,display_name,size,sha256,state,created_at,updated_at)
        VALUES($1,$1,$2,$3,'original',1,1,'fixture','synthetic-candidate.txt','candidate.txt',29,$4,'available',
          statement_timestamp(),statement_timestamp())")
        .bind(object).bind(PROJECT).bind(id(&task)).bind(sha.as_bytes()).execute(&case.fixture.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
        VALUES($1,'attachment',$2,'original',$3,$4,true)")
        .bind(object).bind(artifact).bind(PROJECT).bind(id(&task)).execute(&case.fixture.pool).await.unwrap();
    let submitted = case
        .submit_evidence(
            &attempt,
            0,
            json!({"kind":"artifact","artifact_refs":[{"artifact_id":artifact,"sha256":sha}]}),
        )
        .await
        .unwrap();
    let review_claim = case.review(&submitted, 1).await;
    let first = case
        .command(1, "review_record", case.pass_input(&review_claim, 1).await)
        .await
        .unwrap();
    let after_first = case.status(&task).await;
    let selector = case.selector(&submitted, "human_approval").await;
    let request = "review-human-request";
    let response = "review-human-response";
    let mut db = case.fixture.pool.begin().await.unwrap();
    sqlx::query("INSERT INTO checklist.human_requests(project_id,id,revision,task_id,requester_kind,requester_label,
          form_revision,target_attachment_id,target_manifest_id,target_digest,blocking,state,created_at,form)
        VALUES($1,$2,1,$3,'owner','fixture-owner',1,$4,$5,$6,true,'pending',statement_timestamp(),$7)")
        .bind(PROJECT).bind(request).bind(id(&task)).bind(artifact).bind(submitted["manifest_id"].as_str())
        .bind(sha.as_bytes()).bind(json!({"questions":[{"id":"approve","type":"approval"}]}))
        .execute(&mut *db).await.unwrap();
    checklist_store::projects::lock_project_work(&mut db, PROJECT)
        .await
        .unwrap();
    review::bind_human_gate(
        &mut db,
        PROJECT,
        request,
        selector["review_request_id"].as_str().unwrap(),
    )
    .await
    .unwrap();
    db.commit().await.unwrap();

    let args = json!({"request_id":request,"target_sha256":sha,"answers":[{"question_id":"approve","result":"approved"}]});
    let signed = sign_command(&case.fixture, "human_request_answer", Some(PROJECT), &args).await;
    let result = case.fixture.service.submit_owner(&case.fixture.owner.access_token,
        signed.command("human_request_answer",Some(PROJECT),&args),|db,proof| {
            let payload = args.clone();
            Box::pin(async move {
                checklist_store::projects::lock_project_work(db,PROJECT).await?;
                sqlx::query("INSERT INTO checklist.request_responses(project_id,id,request_id,revision,form_revision,origin,
                    proof_id,created_at,payload) VALUES($1,$2,$3,1,1,'owner_verified',$4,statement_timestamp(),$5)")
                    .bind(PROJECT).bind(response).bind(request).bind(proof.proof_id()).bind(payload).execute(&mut *db).await?;
                let result = review::apply_human_answer(db,PROJECT,request,response,&proof).await.map_err(map_error)?;
                Ok(persist(result))
            })
        }).await.unwrap();
    assert_eq!(receipt_body(result)["completion"]["completed"], true);
    json!({"first_status":after_first,"first_completed":first["completion"]["completed"],
        "first_waiting_for":first["completion"]["waiting_for"],"first_claim_ended":case.ended(&review_claim,1).await,
        "last_status":case.status(&task).await,"required_gates":manifest(&case,&submitted).await["required_gates"]})
}

pub async fn reentry() -> Value {
    let case = Case::new().await;
    let task = case.task("Reentry and finding").await;
    let first = case.submit(&task, 0).await;
    let old = case.review(&first, 1).await;
    let mut reject = verdict(&old, "reject");
    reject["findings"] = json!([{"client_ref":"defect","description":"Synthetic decision needs correction",
        "severity":"blocking","evidence_refs":[]}]);
    let rejected = case.command(1, "review_record", reject).await.unwrap();
    let finding = &rejected["findings"][0];
    let second = case.submit(&task, 0).await;
    let unclaimed = case.ticket(id(&task)).await["active_attempt_id"].is_null();
    let replacement = case.review(&second, 2).await;
    let mut pass = case.pass_input(&replacement, 2).await;
    let unresolved = denied(case.command(2, "review_record", pass.clone()).await);
    let current = manifest(&case, &second).await;
    pass["finding_resolutions"] = json!([{"finding_id":id(finding),"disposition":"resolved","reason":"Corrected target inspected",
        "evidence_refs":[{"decision_sha256":current["evidence"]["decision"]["sha256"]}]}]);
    pass["findings"] = json!([{"client_ref":"advice","description":"Optional improvement","severity":"advice","evidence_refs":[]}]);
    case.command(2, "review_record", pass).await.unwrap();
    let disposition: String =
        sqlx::query_scalar("SELECT state FROM checklist.findings WHERE project_id=$1 AND id=$2")
            .bind(PROJECT)
            .bind(id(finding))
            .fetch_one(&case.fixture.pool)
            .await
            .unwrap();
    json!({"fresh_target":first["manifest_id"]!=second["manifest_id"],
        "fresh_request":first["review_request_ids"][0]!=second["review_request_ids"][0],
        "no_previous_reviewer_claim":unclaimed,"old_reviewer_authority":case.ended(&old,1).await,
        "replacement_is_different":replacement["session_id"]==case.agents[2].issuer_id,
        "unresolved_refusal":unresolved,"finding_state":disposition,"status":case.status(&task).await})
}

pub async fn exact_direction_cursor() {
    let case = Case::new().await;
    let task = case.task("Direction cursor").await;
    let claim = case.claim(&task, 0).await;
    let policy = async |brief: &str| {
        sqlx::query("UPDATE checklist.projects SET details=details || jsonb_build_object('brief',$2::text) WHERE id=$1")
            .bind(PROJECT).bind(brief).execute(&case.fixture.pool).await.unwrap();
    };
    policy("First approved project brief").await;
    let mut args = auth(&claim);
    args["acceptance_revision"] = 1.into();
    args["evidence_manifest"] =
        json!({"kind":"decision","decision":{"text":"Synthetic exact decision"}});
    assert_eq!(
        denied(case.command(0, "work_submit", args.clone()).await),
        "DIRECTION_CURSOR_REQUIRED"
    );
    let cursor = async |p: usize| {
        let mut db = case.fixture.pool.begin().await.unwrap();
        sqlx::query("SET TRANSACTION READ ONLY")
            .execute(&mut *db)
            .await
            .unwrap();
        let cursor = review::mint_direction_cursor(
            &case.fixture.store,
            &mut db,
            PROJECT,
            id(&task),
            &case.subject(p),
        )
        .await
        .unwrap();
        db.commit().await.unwrap();
        cursor
    };
    args["direction_cursor"] = json!(cursor(1).await);
    assert_eq!(
        denied(case.command(0, "work_submit", args.clone()).await),
        "CURSOR_RESET"
    );
    args["direction_cursor"] = json!(cursor(0).await);
    policy("Revised project brief").await;
    assert_eq!(
        denied(case.command(0, "work_submit", args.clone()).await),
        "CURSOR_RESET"
    );
    assert_eq!(case.status(&task).await, "active");
    args["direction_cursor"] = json!(cursor(0).await);
    assert!(case.command(0, "work_submit", args).await.is_ok());
}

pub async fn exact_acceptance_map() {
    let case = Case::new().await;
    let task = case.task("Acceptance evidence").await;
    sqlx::query(
        "UPDATE checklist.tickets SET details=jsonb_set(details,'{acceptance}',$3::jsonb)
        WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(id(&task))
    .bind(json!([
        "Carry the approved check.",
        "Observe the only applicable decision."
    ]))
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    let claim = case.claim(&task, 0).await;
    let mut args = auth(&claim);
    args["acceptance_revision"] = 1.into();
    args["evidence_manifest"] = json!({"kind":"decision","decision":{"text":"Synthetic exact decision"},
        "checks":[{"name":"new-check","result":"not_run"}]});
    assert_eq!(
        denied(case.command(0, "work_submit", args.clone()).await),
        "ACCEPTANCE_EVIDENCE_MISSING"
    );
    let prior = json!({"kind":"carried","producer":"synthetic independent observer",
        "target":"original scoped input","sha256":Digest::hash(b"known retained evidence")});
    args["acceptance_evidence"] =
        json!([{"item":0,"evidence_refs":[prior]},{"item":0,"limitation":"Duplicate"}]);
    assert_eq!(
        denied(case.command(0, "work_submit", args.clone()).await),
        "INVALID_INPUT"
    );
    args["acceptance_evidence"] = json!([{"item":0,"evidence_refs":[prior]},
        {"item":1,"observation":"installed","limitation":"No synthetic installation"}]);
    assert_eq!(
        denied(case.command(0, "work_submit", args.clone()).await),
        "ACCEPTANCE_EVIDENCE_MISSING"
    );
    args["acceptance_evidence"] = json!([{"item":0,"evidence_refs":[prior]},
        {"item":1,"evidence_refs":[{"kind":"check","name":"new-check"}],"limitation":"This check did not run."}]);
    let submitted = case.command(0, "work_submit", args).await.unwrap();
    let evidence = manifest(&case, &submitted).await["evidence"].clone();
    assert_eq!(
        evidence["acceptance_evidence"][0]["evidence_refs"][0],
        prior
    );
    assert_eq!(evidence["checks"][0]["result"], "not_run");
}

pub async fn return_never_reacquires_a_conflicting_file() {
    use checklist_domain::authority::{Access, FileScope, VerifiedFiles};
    let case = Case::new().await;
    let target = case.task("Returns with old file scope").await;
    let rival = case.task("Independent working file scope").await;
    let namespace = "synthetic-review-namespace";
    sqlx::query("INSERT INTO checklist.reservation_storage(id) VALUES($1)")
        .bind(namespace)
        .execute(&case.fixture.pool)
        .await
        .unwrap();
    async fn claim_file(
        case: &Case,
        task: &Value,
        agent: usize,
        namespace: &str,
        path: &str,
    ) -> Value {
        let root = native_binding();
        let session = &case.agents[agent];
        let proof = VerifiedFiles::from_verified_host(
            root.workspace_id,
            1,
            Digest::hash(b"approved-root")
                .as_bytes()
                .try_into()
                .unwrap(),
            session.issuer_id.clone(),
            session.issuer_generation.parse().unwrap(),
            namespace,
            "/fixture",
            vec![FileScope {
                storage_id: namespace.into(),
                canonical_path: path.into(),
                declared_path: path.into(),
                access: Access::Write,
            }],
        )
        .unwrap();
        let args = json!({"task_id":id(task),"expected_revision":task["revision"],"file_scopes":[{"path":path,"access":"write"}]});
        let mut db = case.fixture.pool.begin().await.unwrap();
        let prepared = authority::prepare(&mut db, "work_claim", PROJECT, &args, Some(&proof))
            .await
            .unwrap();
        let work = authority::apply(
            &mut db,
            &prepared,
            "work_claim",
            &args,
            case.subject(agent),
            Some(&proof),
        )
        .await
        .unwrap();
        db.commit().await.unwrap();
        work.outcome
    }
    let first = claim_file(&case, &target, 0, namespace, "/fixture/src").await;
    let submission = case
        .submit_evidence(
            &first,
            0,
            json!({"kind":"decision","decision":{"text":"Synthetic exact decision"}}),
        )
        .await
        .unwrap();
    let competitor = claim_file(&case, &rival, 2, namespace, "/fixture/src/file.txt").await;
    let review = case.review(&submission, 1).await;
    let mut args = verdict(&review, "blocked");
    args["blocked_on"] = json!("implementation");
    args["reason"] = json!("Former holder needs additional scoped research");
    let verdict = case.command(1, "review_record", args).await.unwrap();
    assert_eq!(verdict["implementation_return"]["code"], "SCOPE_CONFLICT");
    assert_eq!(case.status(&target).await, "queued");
    assert_eq!(attempt_field(&case, &competitor, "state").await, "active");
    assert!(case.ticket(id(&target)).await["active_attempt_id"].is_null());
}

pub async fn reviewer_report_uses_exact_finalized_upload() {
    let case = Case::new().await;
    let task = case.task("Report binding").await;
    let submitted = case.submit(&task, 0).await;
    let claim = case.review(&submitted, 1).await;
    let mut args = auth(&claim);
    args["title"] = json!("Synthetic reviewer report");
    args["body"] = json!("Exact managed report body");
    let report = review::report_input(&args).unwrap();
    let wrong_owner = case.uploaded_report(&claim, 2, &report).await;
    assert_eq!(
        denied(case.attach_report(1, &args, wrong_owner).await),
        "EVIDENCE_STALE"
    );
    let right = case.uploaded_report(&claim, 1, &report).await;
    let mut changed = args.clone();
    changed["body"] = json!("Different reviewed bytes");
    assert_eq!(
        denied(case.attach_report(1, &changed, right).await),
        "EVIDENCE_STALE"
    );
    let bound = case.attach_report(1, &args, right).await.unwrap();
    assert_eq!(bound["sha256"], json!(report.digest));
    assert_eq!(bound["target_manifest_id"], submitted["manifest_id"]);
    assert_eq!(case.attach_report(1, &args, right).await.unwrap(), bound);
    changed["body"] = args["body"].clone();
    changed["title"] = json!("Different attribution");
    assert_eq!(
        denied(case.attach_report(1, &changed, right).await),
        "REVIEW_TARGET_MISMATCH"
    );
}

pub async fn release_set_requires_exact_observed_members() {
    let case = Case::new().await;
    sqlx::query(
        "UPDATE checklist.projects SET details=jsonb_build_object('policy',
        jsonb_build_object('release_set_holds',true)) WHERE id=$1",
    )
    .bind(PROJECT)
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    let mut members = Vec::new();
    for title in ["Original release ticket", "Later release ticket"] {
        let task = case.task(title).await;
        let submission = case.submit(&task, 0).await;
        let claim = case.review(&submission, 1).await;
        let mut pass = case.pass_input(&claim, 1).await;
        pass["release_set"] = json!("synthetic release");
        pass["hold_reason"] = json!("Release the exact observed tickets together");
        let result = case.command(1, "review_record", pass).await.unwrap();
        assert_eq!(result["completion"]["waiting_for"], "RELEASE_SET");
        members.push((
            id(&task).to_owned(),
            case.ticket(id(&task)).await["revision"].clone(),
        ));
    }
    let partial = serde_json::Map::from_iter(members[..1].iter().cloned());
    let complete = serde_json::Map::from_iter(members.iter().cloned());
    assert_eq!(
        denied(
            case.command(
                0,
                "release_set_complete",
                json!({"release_set":"synthetic release"})
            )
            .await
        ),
        "REVISION_REQUIRED"
    );
    assert_eq!(
        denied(
            case.command(
                0,
                "release_set_complete",
                json!({"release_set":"synthetic release",
        "expected_task_revisions":partial})
            )
            .await
        ),
        "REVISION_CONFLICT"
    );
    for (task, _) in &members {
        assert_eq!(case.ticket(task).await["status_category"], "review");
    }
    let result = case
        .command(
            0,
            "release_set_complete",
            json!({"release_set":"synthetic release",
        "expected_task_revisions":complete}),
        )
        .await
        .unwrap();
    assert_eq!(result["completed_task_ids"].as_array().unwrap().len(), 2);
    for (task, _) in &members {
        assert_eq!(case.ticket(task).await["status_category"], "done");
    }
}

pub async fn review_rubric_stays_pinned_until_next_claim() {
    let case = Case::new().await;
    let set_rubric = async |revision: i64, required: Value| {
        let rule = json!({"review_requirements":{"default":{
            "checks":[{"id":"signature","text":"Inspect the selected target."}],
            "reject_bar":" Reject supported unmet requirements. ",
            "required_evidence_types":required
        }}});
        sqlx::query("UPDATE checklist.projects SET policy_revision=$2,details=jsonb_build_object('policy',$3::jsonb) WHERE id=$1")
            .bind(PROJECT).bind(revision).bind(rule).execute(&case.fixture.pool).await.unwrap();
    };
    set_rubric(2, json!(["image"])).await;
    let task = case.task("Pinned applied review requirement").await;
    let submission = case.submit(&task, 0).await;
    let review = case.review(&submission, 1).await;
    assert_eq!(review["review_requirement_snapshot"]["policy_revision"], 2);
    assert_eq!(
        review["review_requirement_snapshot"]["requirement"]["reject_bar"],
        " Reject supported unmet requirements. "
    );

    let input = case.pass_input(&review, 1).await;
    set_rubric(3, json!(["reviewer_report"])).await;
    let output = case.command(1, "review_record", input).await;
    match output {
        Err(ReadError::Rule("REVIEW_EVIDENCE_MISSING", details)) => {
            assert_eq!(details["missing_evidence_types"], json!(["image"]));
        }
        other => panic!("expected the applied rubric gap, got {other:?}"),
    }
    assert_eq!(attempt_field(&case, &review, "state").await, "active");
    let mut release = auth(&review);
    release["reason"] = json!("Return the review for a fresh claim");
    case.command(1, "work_release", release).await.unwrap();
    let fresh = case.review(&submission, 2).await;
    assert_eq!(fresh["review_requirement_snapshot"]["policy_revision"], 3);
    let outcome = case
        .command(2, "review_record", case.pass_input(&fresh, 2).await)
        .await
        .unwrap();
    assert_eq!(outcome["completion"]["completed"], true);
}

pub async fn source_reference_names_the_exact_verified_capture() {
    let case = Case::new().await;
    let config = json!({"policy":{"review_requirements":{"default":{
        "checks":[],"reject_bar":"Reject proven defects.","required_evidence_types":["source_capture"]
    }}}});
    sqlx::query("UPDATE checklist.projects SET details=$2 WHERE id=$1")
        .bind(PROJECT)
        .bind(config)
        .execute(&case.fixture.pool)
        .await
        .unwrap();
    let task = case.task("Immutable source descriptor").await;
    let claim = case.claim(&task, 0).await;
    let capture = "synthetic-verified-capture";
    let sha = Digest::hash(b"exact synthetic capture descriptor");
    sqlx::query("INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,
      parent_id,state,created_at,details) VALUES($1,$2,$3,'source_capture',1,$4,'verified',statement_timestamp(),$5)")
        .bind(capture).bind(PROJECT).bind(id(&task)).bind(id(&claim))
        .bind(json!({"sha256":sha,"instruction_refs":[]})).execute(&case.fixture.pool).await.unwrap();
    let submitted = case
        .submit_evidence(
            &claim,
            0,
            json!({"kind":"source","source_capture":{"capture_id":capture}}),
        )
        .await
        .unwrap();
    let review_claim = case.review(&submitted, 1).await;
    let mut pass = case.pass_input(&review_claim, 1).await;
    assert_eq!(
        denied(case.command(1, "review_record", pass.clone()).await),
        "REVIEW_EVIDENCE_MISSING"
    );
    pass["review_assessment"]["evidence_refs"]
        .as_array_mut()
        .unwrap()
        .push(json!({"source_capture_id":"different-capture","sha256":sha}));
    assert_eq!(
        denied(case.command(1, "review_record", pass.clone()).await),
        "REVIEW_TARGET_MISMATCH"
    );
    pass["review_assessment"]["evidence_refs"][1]["source_capture_id"] = json!(capture);
    let result = case.command(1, "review_record", pass).await.unwrap();
    assert_eq!(result["completion"]["completed"], true);
}
