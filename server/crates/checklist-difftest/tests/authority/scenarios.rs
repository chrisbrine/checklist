use crate::identity_fixture::{
    Fixture, Key, OTHER_PROJECT, PROJECT, machine_approval, native_binding, sign_command,
};
use checklist_domain::{
    authority::{Access, FileScope, VerifiedFiles, VerifiedHostFiles},
    identity::{Audience, BrokerBinding, KeyPurpose, MachineApproval, Permission},
};
use checklist_store_authority::{ClosureBasis, FrozenClaim, NativeClosure};
use checklist_store_authority::{attempt_history, prepare, prepare_closure, reconcile_closure};
use checklist_store_identity::Credentials;
use checklist_store_projects::ReadError;
use checklist_store_runtime::authority;
use checklist_store_runtime::authority::Subject;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const NAMESPACE: &str = "physical-storage";
const ROOT: &str = "/shared";

struct Case {
    fixture: Fixture,
    agents: Vec<Agent>,
    key: Key,
    machine: Credentials,
}

struct Agent {
    session: Credentials,
    binding: BrokerBinding,
}

fn id(value: &Value) -> &str {
    value["id"].as_str().expect("record id")
}

fn denied(result: Result<Value, ReadError>) -> &'static str {
    match result {
        Err(ReadError::Rule(code, _)) => code,
        Err(ReadError::Auth(error)) => panic!("component storage error: {error:?}"),
        Ok(_) => panic!("expected a work refusal"),
    }
}

fn approval(scope: &str) -> MachineApproval {
    let mut approval = machine_approval(Permission::Write);
    approval.workspaces[0].binding_scope = scope.into();
    // Transfer notices reach sessions that can read and acknowledge their inbox.
    approval.workspaces[0]
        .capabilities
        .extend(["session_inbox", "message_ack", "work_takeover"].map(str::to_owned));
    if scope == "codex_container" {
        approval.workspaces[0]
            .capabilities
            .extend(container_scope_capabilities());
    }
    let mut secondary = approval.workspaces[0].clone();
    secondary.project_id = OTHER_PROJECT.into();
    secondary.id = "secondary-root".into();
    secondary.root_ref = "secondary-root-ref".into();
    approval.workspaces.push(secondary);
    approval
}

fn authority_binding(n: usize, installation: String, scope: &str) -> BrokerBinding {
    let mut binding = native_binding();
    binding.roles.insert("reviewer".into());
    binding
        .capabilities
        .extend(["session_inbox", "message_ack", "work_takeover"].map(str::to_owned));
    binding.conversation = format!("authority-conversation-{n}");
    binding.native_installation = installation;
    binding.binding_scope = scope.into();
    if scope == "codex_container" {
        binding.capabilities.extend(container_scope_capabilities());
    }
    if n == 4 {
        binding.workspace_id = "secondary-root".into();
        binding.root_ref = "secondary-root-ref".into();
    }
    binding
}

fn container_scope_capabilities() -> impl Iterator<Item = String> {
    [
        "work_claim",
        "work_scope_adjust",
        "batch_prepare",
        "batch_claim",
    ]
    .into_iter()
    .map(str::to_owned)
}

impl Case {
    async fn new() -> Self {
        Self::build(
            |n| format!("authority-installation-{n}"),
            "fixture-namespace",
        )
        .await
    }

    /// Every agent is a separate conversation of one issuer app.
    async fn shared_installation() -> Self {
        Self::build(|_| "authority-installation".into(), "fixture-namespace").await
    }

    async fn build(installation: fn(usize) -> String, scope: &str) -> Self {
        let fixture = Fixture::new().await;
        let key = Key::new();
        let target = key.target("authority-machine", KeyPurpose::MachineAttestation);
        let machine = fixture
            .enroll_machine_target(&key, target, approval(scope))
            .await;
        let mut agents = Vec::new();
        for n in 0..5 {
            let binding = authority_binding(n, installation(n), scope);
            let session = fixture.agent(&key, &machine, &binding).await;
            agents.push(Agent { session, binding });
        }
        for p in [PROJECT, OTHER_PROJECT] {
            let mut db = fixture.pool.begin().await.unwrap();
            sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES($1)")
                .bind(p)
                .execute(&mut *db)
                .await
                .unwrap();
            sqlx::query("INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,'epic','ID-E1',1,'Fixture')")
                .bind(p).execute(&mut *db).await.unwrap();
            sqlx::query("INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
                SELECT $1,name,1,name,name,position FROM unnest(ARRAY['queued','active','review','blocked','done']) WITH ORDINALITY s(name,position)")
                .bind(p).execute(&mut *db).await.unwrap();
            sqlx::query(
                "UPDATE checklist.projects SET agent_rule_changes='allowed',
                 details='{\"policy\":{\"lane_capacities\":{\"worker\":3}}}' WHERE id=$1",
            )
            .bind(p)
            .execute(&mut *db)
            .await
            .unwrap();
            db.commit().await.unwrap();
        }
        sqlx::query("INSERT INTO checklist.reservation_storage(id) VALUES($1)")
            .bind(NAMESPACE)
            .execute(&fixture.pool)
            .await
            .unwrap();
        Self {
            fixture,
            key,
            machine,
            agents,
        }
    }

    async fn ticket(&self, p: &str, task: &str, owner: bool, preferred: bool) {
        let preference = if preferred {
            json!({"kind":"agent","session_id":self.agents[1].session.issuer_id})
        } else if owner {
            json!("human")
        } else {
            Value::Null
        };
        sqlx::query(
            "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,
            readiness,assigned_owner,details) VALUES($1,$2,$2,1,'epic','queued',$2,'ready',$3,$4)",
        )
        .bind(p)
        .bind(task)
        .bind(owner)
        .bind(json!({"planned_assignee":preference,"acceptance_revision":1}))
        .execute(&self.fixture.pool)
        .await
        .unwrap();
    }

    async fn set_worker_lane_capacity(&self, units: i32) {
        sqlx::query(
            "UPDATE checklist.projects
             SET details=jsonb_set(details, '{policy,lane_capacities,worker}', to_jsonb($2::int))
             WHERE id=$1",
        )
        .bind(PROJECT)
        .bind(units)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
    }

    fn proof(&self, actor: usize, path: &str, alias: &str) -> VerifiedFiles {
        let agent = &self.agents[actor];
        let files = vec![FileScope {
            storage_id: NAMESPACE.into(),
            canonical_path: path.into(),
            declared_path: alias.into(),
            access: Access::Write,
        }];
        VerifiedFiles::from_verified_host(VerifiedHostFiles {
            workspace: agent.binding.workspace_id.clone(),
            workspace_revision: 1,
            root_fingerprint: agent
                .binding
                .root_fingerprint
                .as_bytes()
                .try_into()
                .unwrap(),
            session: agent.session.issuer_id.clone(),
            generation: agent.session.issuer_generation.parse().unwrap(),
            storage: NAMESPACE,
            root: ROOT,
            files,
        })
        .unwrap()
    }

    async fn command(
        &self,
        actor: usize,
        p: &str,
        method: &str,
        args: Value,
        file: Option<&VerifiedFiles>,
    ) -> Result<Value, ReadError> {
        self.execute(actor, p, method, args, file)
            .await
            .map(|pair| pair.0)
    }

    async fn execute(
        &self,
        actor: usize,
        p: &str,
        method: &str,
        args: Value,
        file: Option<&VerifiedFiles>,
    ) -> Result<(Value, Duration), ReadError> {
        let mut db = self.fixture.pool.begin().await.unwrap();
        let agent = &self.agents[actor].session;
        let subject = Subject::Agent {
            session: &agent.issuer_id,
            principal: &agent.issuer_id,
            generation: agent.issuer_generation.parse().unwrap(),
        };
        sqlx::raw_sql("SET LOCAL statement_timeout='5s'; SET LOCAL lock_timeout='500ms'")
            .execute(&mut *db)
            .await
            .unwrap();
        let request_start = Instant::now();
        let prepared = prepare(&mut db, method, p, &args, file).await?;
        let start = Instant::now(); // Existing storage and project locks held until COMMIT.
        let result = authority::apply(&mut db, &prepared, method, &args, subject, file).await;
        match result {
            Ok(outcome) => {
                let apply = start.elapsed();
                let commit_start = Instant::now();
                db.commit().await.unwrap();
                let held = start.elapsed();
                log_slow_sample(&args, (request_start, start, commit_start), (apply, held));
                Ok((outcome.outcome, held))
            }
            Err(error @ ReadError::Rule(..)) => {
                // The command journal can commit a refusal after the authority savepoint rolls back.
                db.commit().await.unwrap();
                Err(error)
            }
            Err(error) => {
                db.rollback().await.unwrap();
                Err(error)
            }
        }
    }

    async fn claim(
        &self,
        actor: usize,
        p: &str,
        task: &str,
        file: Option<&VerifiedFiles>,
    ) -> Result<Value, ReadError> {
        self.command(actor, p, "work_claim", claim_args(task), file)
            .await
    }

    async fn history(&self, task: &Value) -> Value {
        let mut db = self.fixture.pool.acquire().await.unwrap();
        attempt_history(&mut db, PROJECT, id(task)).await.unwrap()
    }

    fn session(&self, index: usize) -> &str {
        &self.agents[index].session.issuer_id
    }

    async fn close(&self, proof: &NativeClosure<'_>) -> Result<Value, ReadError> {
        let mut db = self.fixture.pool.begin().await.unwrap();
        let preparation = prepare_closure(&mut db, proof).await?;
        let result = reconcile_closure(&mut db, &preparation, proof).await;
        match result {
            Ok(outcome) => {
                db.commit().await.unwrap();
                Ok(outcome.outcome)
            }
            Err(error) => {
                db.rollback().await.unwrap();
                Err(error)
            }
        }
    }
}

fn claim_args(task: &str) -> Value {
    json!({"task_id":task,"expected_revision":1})
}

fn holder(a: &Value) -> Value {
    json!({"attempt_id":a["id"],"claim_token":a["claim_token"]})
}

#[path = "claims_and_reservations.rs"]
mod claims_and_reservations;
pub(crate) use claims_and_reservations::{children, claim_and_owner, reservation};

#[path = "transfer_and_recovery.rs"]
mod transfer_and_recovery;
pub(crate) use transfer_and_recovery::{
    closure, recovery, recovery_without_action_or_reason, target_and_prerequisites, transfer,
};

#[path = "takeover_recovery_notices.rs"]
mod takeover_recovery_notices;
#[path = "transfer_notices.rs"]
mod transfer_notices;
pub(crate) use takeover_recovery_notices::{
    same_holder_recovery_deduplicates_and_informs_orchestrator,
    takeover_displacing_orchestrator_or_child_uses_exact_role_notices,
};
pub(crate) use transfer_notices::{
    child_offer_notifies_root_orchestrator, holder_note_reaches_live_triage_orchestrator,
    self_takeover_moves_to_holders_triage, transfer_notices,
};

#[path = "reenrollment.rs"]
mod reenrollment;
#[path = "scoped_claim.rs"]
mod scoped_claim;
#[path = "stale_claim.rs"]
mod stale_claim;
pub(crate) use scoped_claim::{
    signed_scope_batch, signed_scope_claim_and_adjustment, signed_scope_expires_during_ticket_lock,
    signed_scope_mcp_replay, signed_scope_mcp_request_budget,
};
pub(crate) use stale_claim::{
    pending_policy_survives_recovery, restarted_holder_recovers_and_submits,
};

fn log_slow_sample(
    args: &Value,
    (request_start, start, commit_start): (Instant, Instant, Instant),
    (apply, held): (Duration, Duration),
) {
    if args["task_id"]
        .as_str()
        .is_some_and(|id| id.starts_with("sample-"))
        && held > Duration::from_millis(100)
    {
        println!(
            "3C slow sample prepare_us={} apply_us={} commit_us={}",
            start.duration_since(request_start).as_micros(),
            apply.as_micros(),
            commit_start.elapsed().as_micros()
        );
    }
}

#[path = "independence.rs"]
mod independence;
pub(crate) use independence::independence;

#[path = "frozen_and_fenced.rs"]
mod frozen_and_fenced;
pub(crate) use frozen_and_fenced::{frozen, remap_and_owner, replay_and_fenced};

#[path = "active_rows.rs"]
mod active_rows;
pub(crate) use active_rows::active_attempt_rows;
