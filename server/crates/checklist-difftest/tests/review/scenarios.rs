use crate::identity_fixture::{
    Fixture, Key, PROJECT, machine_approval, native_binding, sign_command,
};
use checklist_domain::identity::{Audience, Digest, KeyPurpose, Permission};
use checklist_store_admission::{
    CommandOutcome, Receipt, ReceiptBody, ReceiptOutcome, Terminal, TransactionWork,
};
use checklist_store_authority::prepare;
use checklist_store_core::Error;
use checklist_store_identity::Credentials;
use checklist_store_project_service::triages;
use checklist_store_projects::ReadError;
use checklist_store_runtime::authority::Subject;
use checklist_store_runtime::{authority, identity, review};
use checklist_store_triage::WorkAttribution;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub(super) struct Case {
    pub(super) fixture: Fixture,
    pub(super) agents: Vec<Credentials>,
}

pub(super) fn id(value: &Value) -> &str {
    value["id"].as_str().expect("record id")
}

pub(super) fn denied(result: Result<Value, ReadError>) -> &'static str {
    match result {
        Err(ReadError::Rule(code, _)) => code,
        Err(ReadError::Auth(error)) => panic!("storage error: {error:?}"),
        Ok(_) => panic!("expected command refusal"),
    }
}

pub(super) fn auth(claim: &Value) -> Value {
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
        .chain(&["work_claim", "work_release", "session_inbox", "task_context"])
        .chain(&["work_checkpoint"])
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
        let machine = fixture.enroll_machine_target(&key, target, approval).await;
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
                review::batches::Context {
                    files: &[],
                    store: Some(&self.fixture.store),
                },
            )
            .await
        } else if checklist_api::authority::COMMANDS.contains(&method) {
            Ok(self
                .authority_command(&mut db, agent, method, &args, subject)
                .await?)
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

    async fn authority_command(
        &self,
        db: &mut PgConnection,
        agent: usize,
        method: &str,
        args: &Value,
        subject: Subject<'_>,
    ) -> Result<TransactionWork<Value>, ReadError> {
        let prepared = prepare(db, method, PROJECT, args, None).await?;
        if method == "work_claim" && args["phase"] == "review" {
            review::validate_claim_target(db, PROJECT, args, &subject).await?;
        }
        let mut result =
            authority::apply(db, &prepared, method, args, self.subject(agent), None).await?;
        if method == "work_claim" && args["phase"] == "review" {
            result.outcome["review_requirement_snapshot"] =
                review::pin_review_requirements(db, PROJECT, id(&result.outcome), &subject).await?;
        }
        Ok(result)
    }

    pub(super) async fn claim(&self, task: &Value, agent: usize) -> Value {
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
        triages::fixture::command(
            db,
            method,
            PROJECT,
            args,
            &json!({}),
            (
                WorkAttribution {
                    principal: &agent.issuer_id,
                    session: Some((&agent.issuer_id, agent.issuer_generation.parse().unwrap())),
                    owner_proof: None,
                },
                &Uuid::new_v4().to_string(),
            ),
        )
        .await
        .unwrap()
        .outcome
    }

    async fn verdict_receipt(
        &self,
        agent: usize,
        admission: &checklist_store_admission::Admission,
        args: &Value,
    ) -> Value {
        let action = checklist_api::review::agent_action("review_record", false).unwrap();
        let receipt = self
            .fixture
            .service
            .submit_agent(
                &self.agents[agent].access_token,
                identity::AgentCommand {
                    project: PROJECT,
                    action,
                    mutation: identity::Mutation {
                        command_id: &admission.command_id.to_string(),
                        admission: Some(admission.proof()),
                        signature: None,
                    },
                    args,
                },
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

#[path = "verdict_and_return.rs"]
mod verdict_and_return;
pub(crate) use verdict_and_return::{
    gates, independence, reentry, return_triage, submission, ungrouped_return, verdicts,
};

#[path = "immutable_evidence.rs"]
pub(super) mod immutable_evidence;
pub(crate) use immutable_evidence::{
    assessment_references_and_reason, exact_acceptance_map, exact_direction_cursor, playtest_cited_files,
    release_set_requires_exact_observed_members, return_never_reacquires_a_conflicting_file, review_draft_with_reason,
    review_rubric_stays_pinned_until_next_claim, reviewer_report_uses_exact_finalized_upload, source_reference_names_the_exact_verified_capture,
};
