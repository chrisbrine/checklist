//! PostgreSQL 19 test harness for CL-720 change-feed anchor and continuation tests.

use crate::suite_pass39_cl720::identity_fixture::{
    Fixture, Key, OTHER_PROJECT, PROJECT, machine_approval, native_binding,
};
use checklist_domain::identity::{KeyPurpose, Permission};
use checklist_store_activity_service::activity::{
    ActivityRequest, AuthorizeActivity, ChangesCursorOrigin, ChangesReadQuery, ChangesScopeTarget,
    Coverage, CursorKey, activity_changes_anchored, mint_changes_continuation,
};
use checklist_store_core::Lane;
use checklist_store_identity::Credentials;
use checklist_store_projects::ReadError;
use checklist_store_runtime::identity::ActivityAuthority;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

const CURSOR_SECRET: [u8; 32] = [87; 32];
const AGENT_CAPS: &[&str] = &[
    "changes_list",
    "events",
    "history_list",
    "message_send",
    "my_work",
    "project_list",
    "session_inbox",
    "task_context",
    "task_create",
    "task_edit",
    "triage_create",
    "triage_orchestrate",
    "work_checkpoint",
    "work_claim",
    "work_resume",
];

pub(super) struct Cl720Env {
    pub(super) fixture: Fixture,
    pub(super) key: CursorKey,
    pub(super) worker_a: Credentials,
    pub(super) worker_b: Credentials,
    machine_key: Key,
    machine: Credentials,
}

pub(super) struct TimedEvent<'a> {
    pub(super) project: &'a str,
    pub(super) entity_id: &'a str,
    pub(super) entity_kind: &'a str,
    pub(super) actor: &'a str,
    pub(super) kind: &'a str,
    pub(super) occurred_at: &'a str,
    pub(super) payload: Value,
}

impl Cl720Env {
    pub(super) async fn new() -> Self {
        let fixture = Fixture::new().await;
        fixture.store.prepare_event_window().await.unwrap();
        prepare_month(&fixture.pool, "2026-10-01").await;
        let (machine_key, machine, worker_a, worker_b) = enroll_workers(&fixture).await;
        seed_base_project_rows(&fixture.pool).await;
        Self {
            fixture,
            key: CursorKey::new(1, CURSOR_SECRET),
            worker_a,
            worker_b,
            machine_key,
            machine,
        }
    }

    pub(super) async fn reenroll_worker(&self, conversation: &str) -> Credentials {
        let caps: std::collections::BTreeSet<String> =
            AGENT_CAPS.iter().map(|s| (*s).to_owned()).collect();
        enroll_agent(
            &self.fixture,
            (&self.machine_key, &self.machine),
            &caps,
            conversation,
        )
        .await
    }

    pub(super) async fn enroll_worker_without_changes_list(
        &self,
        conversation: &str,
    ) -> Credentials {
        let caps = std::collections::BTreeSet::from([
            "my_work".into(),
            "project_list".into(),
            "task_context".into(),
            "work_resume".into(),
        ]);
        enroll_agent(
            &self.fixture,
            (&self.machine_key, &self.machine),
            &caps,
            conversation,
        )
        .await
    }

    pub(super) fn auth(&self, creds: &Credentials) -> ActivityAuthority {
        ActivityAuthority::new(self.fixture.service.clone(), &creds.access_token).unwrap()
    }

    pub(super) async fn call(
        &self,
        creds: &Credentials,
        query: ChangesReadQuery<'_>,
    ) -> Result<Value, ReadError> {
        let auth = self.auth(creds);
        let primary = self.fixture.store.primary();
        activity_changes_anchored(&primary, &auth, &self.key, query).await
    }

    pub(super) async fn mint_continuation(
        &self,
        creds: &Credentials,
        project_auth: Option<&str>,
        target: ChangesScopeTarget<'_>,
        origin: ChangesCursorOrigin,
    ) -> Value {
        let primary = self.fixture.store.primary();
        let auth = self.auth(creds);
        let (mut tx, _) = primary.begin(Lane::Snapshot).await.unwrap();
        let coverage = auth
            .authorize(
                &mut tx,
                ActivityRequest {
                    method: "changes_list",
                    project: project_auth,
                },
            )
            .await
            .unwrap();
        let cont = mint_changes_continuation(
            &mut tx,
            Some(&coverage),
            primary.identity(),
            &self.key,
            target,
            origin,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        cont
    }

    pub(super) async fn authorize_coverage(
        &self,
        creds: &Credentials,
        project_auth: Option<&str>,
    ) -> Coverage {
        let primary = self.fixture.store.primary();
        let auth = self.auth(creds);
        let (mut tx, _) = primary.begin(Lane::Snapshot).await.unwrap();
        let cov = auth
            .authorize(
                &mut tx,
                ActivityRequest {
                    method: "changes_list",
                    project: project_auth,
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        cov
    }

    pub(super) async fn revoke_other_project(&self, creds: &Credentials) {
        sqlx::query("DELETE FROM checklist.project_grants WHERE issuer_id=$1 AND project_id=$2")
            .bind(&creds.issuer_id)
            .bind(OTHER_PROJECT)
            .execute(&self.fixture.pool)
            .await
            .unwrap();
    }
}

pub(super) async fn prepare_month(pool: &PgPool, month_start: &str) {
    sqlx::query("SELECT checklist.maintain_event_partition($1::date, true)")
        .bind(month_start)
        .execute(pool)
        .await
        .unwrap();
}

pub(super) async fn seed_ticket(
    pool: &PgPool,
    project: &str,
    task_id: &str,
    key: &str,
    title: &str,
    created_at: &str,
) {
    sqlx::query(
        "INSERT INTO checklist.tickets
            (project_id,id,key,revision,epic_id,status_id,title,readiness,created_at,updated_at)
         VALUES ($1,$2,$3,1,'epic-1','active',$4,'ready',$5::timestamptz,$5::timestamptz)",
    )
    .bind(project)
    .bind(task_id)
    .bind(key)
    .bind(title)
    .bind(created_at)
    .execute(pool)
    .await
    .unwrap();
}

pub(super) async fn seed_attempt(
    pool: &PgPool,
    project: &str,
    attempt_id: &str,
    task_id: &str,
    session_id: &str,
    state: &str,
) {
    sqlx::query(
        "INSERT INTO checklist.attempts
            (project_id,id,revision,task_id,session_id,principal,phase,state,
             authorization_generation,started_at,ended_at)
         VALUES ($1,$2,1,$3,$4,$4,'implementation',$5,1,clock_timestamp(),
                 CASE WHEN $5='active' THEN NULL ELSE clock_timestamp() END)",
    )
    .bind(project)
    .bind(attempt_id)
    .bind(task_id)
    .bind(session_id)
    .bind(state)
    .execute(pool)
    .await
    .unwrap();
}

pub(super) struct SeedCheckpoint<'a> {
    pub(super) project: &'a str,
    pub(super) task_id: &'a str,
    pub(super) attempt_id: &'a str,
    pub(super) checkpoint_id: &'a str,
    pub(super) actor: &'a str,
    pub(super) at: &'a str,
}

pub(super) async fn seed_checkpoint(pool: &PgPool, cp: &SeedCheckpoint<'_>) -> i64 {
    let details =
        json!({"attempt_id": cp.attempt_id, "progress": format!("cp {}", cp.checkpoint_id)});
    sqlx::query(
        "INSERT INTO checklist.workflow_records
            (project_id,id,task_id,family,revision,parent_id,actor,created_at,details)
         VALUES ($1,$2,$3,'checkpoint',1,$4,$5,$6::timestamptz,$7)",
    )
    .bind(cp.project)
    .bind(cp.checkpoint_id)
    .bind(cp.task_id)
    .bind(cp.attempt_id)
    .bind(cp.actor)
    .bind(cp.at)
    .bind(&details)
    .execute(pool)
    .await
    .unwrap();
    append_timed_event(
        pool,
        &TimedEvent {
            project: cp.project,
            entity_id: cp.task_id,
            entity_kind: "task",
            actor: cp.actor,
            kind: "work_checkpoint",
            occurred_at: cp.at,
            payload: json!({"task_id": cp.task_id, "attempt_id": cp.attempt_id, "checkpoint_id": cp.checkpoint_id}),
        },
    )
    .await
}

pub(super) async fn append_timed_event(pool: &PgPool, ev: &TimedEvent<'_>) -> i64 {
    let mut tx = pool.begin().await.unwrap();
    let seq: i64 = sqlx::query_scalar(
        "UPDATE checklist.installation SET event_head = event_head + 1 RETURNING event_head",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO checklist.event_ids(id,seq,occurred_at) VALUES($1,$2,$3::timestamptz)",
    )
    .bind(&id)
    .bind(seq)
    .bind(ev.occurred_at)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.events
            (seq,occurred_at,id,project_id,entity_id,actor,kind,entity_kind,
             entity_revision,visibility,payload)
         VALUES($1,$2::timestamptz,$3,$4,$5,$6,$7,$8,1,'project',$9)",
    )
    .bind(seq)
    .bind(ev.occurred_at)
    .bind(&id)
    .bind(ev.project)
    .bind(ev.entity_id)
    .bind(ev.actor)
    .bind(ev.kind)
    .bind(ev.entity_kind)
    .bind(&ev.payload)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    seq
}

pub(super) fn expect_rule_err(res: Result<Value, ReadError>, expected_code: &str) -> Value {
    match res.expect_err("expected refusal") {
        ReadError::Rule(code, details) => {
            assert_eq!(code, expected_code, "details={details}");
            details
        }
        ReadError::Auth(other) => panic!("expected rule {expected_code}, got auth error {other:?}"),
    }
}

async fn enroll_workers(fixture: &Fixture) -> (Key, Credentials, Credentials, Credentials) {
    let key = Key::new();
    let caps: std::collections::BTreeSet<String> =
        AGENT_CAPS.iter().map(|s| (*s).to_owned()).collect();
    let mut approval = machine_approval(Permission::Write);
    approval.all_projects = true;
    approval.workspaces[0].binding_scope = "codex_container".into();
    approval.workspaces[0].capabilities = caps.clone();
    let target = key.target("cl720-machine", KeyPurpose::MachineAttestation);
    let machine = fixture.enroll_machine_target(&key, target, approval).await;
    let a = enroll_agent(fixture, (&key, &machine), &caps, "cl720-worker-a").await;
    let b = enroll_agent(fixture, (&key, &machine), &caps, "cl720-worker-b").await;
    (key, machine, a, b)
}

async fn enroll_agent(
    fixture: &Fixture,
    (key, machine): (&Key, &Credentials),
    caps: &std::collections::BTreeSet<String>,
    conversation: &str,
) -> Credentials {
    let mut binding = native_binding();
    binding.conversation = conversation.into();
    binding.capabilities = caps.clone();
    binding.binding_scope = "codex_container".into();
    binding.roles = std::collections::BTreeSet::from([
        "worker".into(),
        "reviewer".into(),
        "orchestrator".into(),
    ]);
    fixture.agent(key, machine, &binding).await
}

async fn seed_base_project_rows(pool: &PgPool) {
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         VALUES($1,'active',1,'Active','active',1) ON CONFLICT DO NOTHING",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
         VALUES($1,'epic-1','CL-E1',1,'Core Epic') ON CONFLICT DO NOTHING",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
}
