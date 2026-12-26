//! Shared submission fixtures for review and signed browser detail tests.
use crate::identity_fixture::{Fixture, Key, PROJECT, machine_approval, native_binding};
use checklist_domain::identity::{Digest, KeyPurpose, Permission};
use checklist_store_admission::{Receipt, ReceiptBody, ReceiptOutcome, Terminal, TransactionWork};
use checklist_store_authority::prepare;
use checklist_store_identity::Credentials;
use checklist_store_projects::ReadError;
use checklist_store_runtime::authority::Subject;
use checklist_store_runtime::{authority, review};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

fn review_fixture_methods() -> impl Iterator<Item = &'static &'static str> + Clone {
    checklist_api::review::WORKER_COMMANDS
        .iter()
        .chain(checklist_api::review::REVIEWER_COMMANDS)
        .chain(&[
            "work_claim",
            "work_release",
            "session_inbox",
            "task_context",
            "human_request_create",
            "human_request_revise",
        ])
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
        Self::with_providers(["codex"; 5]).await
    }

    pub(super) async fn with_providers(providers: [&str; 5]) -> Self {
        // Each fixture runs all migrations. Bound concurrent migration locks in the gate's PostgreSQL.
        static MIGRATIONS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let fixture = {
            let _migration = MIGRATIONS.lock().await;
            Fixture::new().await
        };
        let key = Key::new();
        let mut approval = machine_approval(Permission::Write);
        approval.providers.extend(providers.map(str::to_owned));
        let methods = review_fixture_methods();
        approval.workspaces[0]
            .capabilities
            .extend(methods.clone().map(|m| (*m).to_owned()));
        let target = key.target("review-machine", KeyPurpose::MachineAttestation);
        let machine = fixture.enroll_machine_target(&key, target, approval).await;
        let mut agents = Vec::new();
        for (n, provider) in providers.into_iter().enumerate() {
            let mut binding = native_binding();
            binding.provider = provider.into();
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
}

pub(super) struct Case {
    pub(super) fixture: Fixture,
    pub(super) agents: Vec<Credentials>,
}

pub(super) fn id(value: &Value) -> &str {
    value["id"].as_str().expect("record id")
}

pub(super) fn auth(claim: &Value) -> Value {
    json!({"attempt_id":id(claim),"claim_token":claim["claim_token"]})
}

pub(super) fn receipt_body(receipt: Receipt) -> Value {
    match receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(body))) => body,
        other => panic!("expected committed inline result {other:?}"),
    }
}

impl Case {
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

    pub(super) async fn ticket(&self, id: &str) -> Value {
        sqlx::query_scalar("SELECT t.details || jsonb_build_object('id',t.id,'revision',t.revision,
           'active_attempt_id',t.active_attempt_id,'current_manifest_id',t.current_manifest_id,
           'status_category',s.category,'key',t.key) FROM checklist.tickets t JOIN checklist.statuses s
            ON s.project_id=t.project_id AND s.id=t.status_id WHERE t.project_id=$1 AND t.id=$2")
            .bind(PROJECT).bind(id).fetch_one(&self.fixture.pool).await.unwrap()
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

    pub(super) async fn submit_evidence(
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

    pub(super) async fn selector(&self, submitted: &Value, gate: &str) -> Value {
        let task = self.ticket(id(&submitted["task"])).await;
        let request: String = sqlx::query_scalar(
            "SELECT id::text FROM checklist.review_requests WHERE project_id=$1 AND task_id=$2 AND manifest_id=$3
              AND gate=$4 AND state='queued' ORDER BY created_at DESC,id DESC LIMIT 1")
            .bind(PROJECT).bind(id(&task)).bind(submitted["manifest_id"].as_str()).bind(gate)
            .fetch_one(&self.fixture.pool).await.unwrap();
        json!({"task_id":id(&task),"expected_revision":task["revision"],"phase":"review",
            "review_request_id":request,"target_manifest_id":submitted["manifest_id"],"gate":gate})
    }
}

pub(crate) async fn install_gate_artifact(
    case: &Case,
    task: &Value,
    artifact: &str,
    sha: &Digest,
    mime: &str,
) {
    let object = Uuid::new_v4();
    sqlx::query("INSERT INTO checklist.attachments(project_id,id,revision,task_id,artifact_id,name,mode,availability,sha256,size,details)
        VALUES ($1,$2,1,$3,$2,'candidate','managed','available',$4,29,$5)")
        .bind(PROJECT).bind(artifact).bind(id(task)).bind(sha.as_bytes()).bind(json!({"content_type":mime}))
        .execute(&case.fixture.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,
        object_key,display_name,size,sha256,state,created_at,updated_at)
        VALUES($1,$1,$2,$3,'original',1,1,'fixture',$5,'candidate',29,$4,'available',
          statement_timestamp(),statement_timestamp())")
        .bind(object).bind(PROJECT).bind(id(task)).bind(sha.as_bytes()).bind(artifact)
        .execute(&case.fixture.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
        VALUES($1,'attachment',$2,'original',$3,$4,true)")
        .bind(object).bind(artifact).bind(PROJECT).bind(id(task)).execute(&case.fixture.pool).await.unwrap();
}
