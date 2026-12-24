//! Shared PostgreSQL 19 fixture and bulk seeding helpers for CL-716 change-feed tests.

use super::harness_metrics::{
    CallMetrics, ThreadAllocGuard, diff_db_stats, diff_table_rows, read_db_stats,
    read_mem_snapshot, read_table_rows, reset_pg_stats, single_conn_pool,
};
use crate::identity_fixture::{
    Fixture, Key, OTHER_PROJECT, PROJECT, machine_approval, native_binding,
};
use checklist_domain::identity::{KeyPurpose, Permission};
use checklist_store_activity::CursorKey;
use checklist_store_activity_service::activity::ChangesReadQuery;
use checklist_store_identity::Credentials;
use checklist_store_projects::ReadError;
use checklist_store_runtime::Store;
use checklist_store_runtime::identity::ActivityAuthority;
use serde_json::Value;
use sqlx::PgPool;
use std::sync::Arc;
use std::time::Instant;

const CURSOR_SECRET: [u8; 32] = [91; 32];
const AGENT_CAPS: &[&str] = &[
    "changes_list",
    "events",
    "history_list",
    "message_send",
    "my_work",
    "project_list",
    "session_inbox",
    "task_create",
    "task_edit",
    "work_checkpoint",
    "work_claim",
    "work_resume",
];

pub(super) struct BoundedEnv {
    pub(super) fixture: Fixture,
    pub(super) key: CursorKey,
    pub(super) machine: Credentials,
    pub(super) worker_a: Credentials,
    pub(super) worker_b: Credentials,
}

impl BoundedEnv {
    pub(super) async fn new() -> Self {
        let fixture = Fixture::new().await;
        fixture.store.prepare_event_window().await.unwrap();
        let (machine, worker_a, worker_b) = enroll_container_workers(&fixture).await;
        Self {
            fixture,
            key: CursorKey::new(1, CURSOR_SECRET),
            machine,
            worker_a,
            worker_b,
        }
    }

    pub(super) fn authority(&self, creds: &Credentials) -> ActivityAuthority {
        ActivityAuthority::new(self.fixture.service.clone(), &creds.access_token).unwrap()
    }

    pub(super) async fn call_changes(
        &self,
        creds: &Credentials,
        query: ChangesReadQuery<'_>,
    ) -> Result<Value, ReadError> {
        let auth = self.authority(creds);
        self.fixture
            .store
            .activity_changes_anchored(&auth, &self.key, query)
            .await
    }

    pub(super) async fn grant_project(&self, project_id: &str, creds: &Credentials) {
        let caps = serde_json::to_value(AGENT_CAPS).unwrap();
        for issuer in [&self.machine.issuer_id, &creds.issuer_id] {
            sqlx::query(
                "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities)
                 VALUES($1,$2,1,$3::jsonb) ON CONFLICT DO NOTHING",
            )
            .bind(project_id)
            .bind(issuer)
            .bind(&caps)
            .execute(&self.fixture.pool)
            .await
            .unwrap();
        }
    }

    pub(super) async fn seed_projects_and_claims(
        &self,
        project_count: usize,
        grant_worker_a: bool,
    ) -> Vec<String> {
        let mut ids = vec![PROJECT.to_owned()];
        ids.extend((1..project_count).map(|i| format!("cl716-p-{i:02}")));
        let extra = &ids[1..];
        let seed_pool = single_conn_pool(&self.fixture.pool).await;
        if !extra.is_empty() {
            insert_extra_projects(&seed_pool, extra).await;
        }
        seed_project_rows(&seed_pool, &ids, &self.worker_a.issuer_id).await;
        if !extra.is_empty() {
            let caps = serde_json::to_value(AGENT_CAPS).unwrap();
            seed_grants(
                &seed_pool,
                extra,
                &self.machine.issuer_id,
                grant_worker_a.then_some(self.worker_a.issuer_id.as_str()),
                &caps,
            )
            .await;
        }
        seed_pool.close().await;
        ids
    }

    pub(super) async fn measure_call(
        &self,
        creds: &Credentials,
        query: ChangesReadQuery<'_>,
    ) -> (Value, CallMetrics) {
        let one_pool = single_conn_pool(&self.fixture.pool).await;
        let id = self.fixture.store.identity();
        let one_store = Store::for_verified_primary(
            one_pool.clone(),
            id,
            checklist_store_admission::proof::AdmissionKey::new(&[53; 32]),
        );
        let (one_svc, _) = crate::identity_fixture::service(&one_pool, id);
        let auth = ActivityAuthority::new(Arc::new(one_svc), &creds.access_token).unwrap();

        reset_pg_stats(&self.fixture.pool).await;
        let rows_before = read_table_rows(&self.fixture.pool).await;
        let db_before = read_db_stats(&self.fixture.pool).await;
        let mem_before = read_mem_snapshot();
        let alloc_guard = ThreadAllocGuard::begin();
        let started = Instant::now();
        let value = one_store
            .activity_changes_anchored(&auth, &self.key, query)
            .await
            .unwrap();
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        let (call_alloc_bytes, call_peak_live_bytes) = alloc_guard.finish();
        let mem_after = read_mem_snapshot();
        one_pool.close().await;
        let rows_after = read_table_rows(&self.fixture.pool).await;
        let db_after = read_db_stats(&self.fixture.pool).await;
        let metrics = CallMetrics {
            elapsed_ms,
            mem_before,
            mem_after,
            call_alloc_bytes,
            call_peak_live_bytes,
            rows: diff_table_rows(rows_before, rows_after),
            db: diff_db_stats(db_before, db_after),
        };
        (value, metrics)
    }
}

async fn enroll_container_workers(fixture: &Fixture) -> (Credentials, Credentials, Credentials) {
    let key = Key::new();
    let mut approval = machine_approval(Permission::Write);
    approval.all_projects = true;
    approval.workspaces[0].binding_scope = "codex_container".into();
    approval.workspaces[0].capabilities = AGENT_CAPS.iter().map(|s| (*s).to_owned()).collect();
    let machine = fixture
        .enroll_machine_target(
            &key,
            key.target("cl716-machine", KeyPurpose::MachineAttestation),
            approval,
        )
        .await;
    let mut binding = native_binding();
    binding.binding_scope = "codex_container".into();
    binding.roles = ["worker", "reviewer", "orchestrator"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    binding.capabilities = AGENT_CAPS.iter().map(|s| (*s).to_owned()).collect();
    binding.conversation = "cl716-worker-a".into();
    let worker_a = fixture.agent(&key, &machine, &binding).await;
    binding.conversation = "cl716-worker-b".into();
    let worker_b = fixture.agent(&key, &machine, &binding).await;
    (machine, worker_a, worker_b)
}

async fn insert_extra_projects(pool: &PgPool, extra: &[String]) {
    sqlx::query(
        "WITH ps AS (SELECT p, ord FROM unnest($1::text[]) WITH ORDINALITY AS u(p, ord))
         INSERT INTO checklist.projects
             (id,revision,name,key_prefix,agent_rule_changes,policy_revision,taxonomy_revision,
              settings_revision,context_revision,closed_days,next_ticket_number,next_epic_number,
              next_triage_number)
         SELECT p, 1, 'Proj ' || ord, 'P' || ord, 'allowed', 1, 1, 1, 1, 30, 10, 2, 2 FROM ps",
    )
    .bind(extra)
    .execute(pool)
    .await
    .unwrap();
}

async fn seed_project_rows(pool: &PgPool, ids: &[String], session: &str) {
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         SELECT p, 'active', 1, 'Active', 'active', 1 FROM unnest($1::text[]) AS p",
    )
    .bind(ids)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
         SELECT p, 'epic-' || p, 'E-' || p, 1, 'Epic ' || p FROM unnest($1::text[]) AS p",
    )
    .bind(ids)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.tickets
             (project_id,id,key,revision,epic_id,status_id,title,readiness)
         SELECT p, 'task-' || p, 'T-' || p, 1, 'epic-' || p, 'active', 'Task ' || p, 'ready'
         FROM unnest($1::text[]) AS p",
    )
    .bind(ids)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.attempts
             (project_id,id,revision,task_id,session_id,principal,phase,state,
              authorization_generation,started_at)
         SELECT p, 'att-' || p, 1, 'task-' || p, $2, $2, 'implementation', 'active', 1,
                clock_timestamp()
         FROM unnest($1::text[]) AS p",
    )
    .bind(ids)
    .bind(session)
    .execute(pool)
    .await
    .unwrap();
}

async fn seed_grants(
    pool: &PgPool,
    ids: &[String],
    machine: &str,
    worker: Option<&str>,
    caps: &Value,
) {
    for issuer in std::iter::once(machine).chain(worker) {
        sqlx::query(
            "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities)
             SELECT p, $2, 1, $3::jsonb FROM unnest($1::text[]) AS p ON CONFLICT DO NOTHING",
        )
        .bind(ids)
        .bind(issuer)
        .bind(caps)
        .execute(pool)
        .await
        .unwrap();
    }
}

pub(super) async fn revoke_default_projects(pool: &PgPool, worker: &str) {
    sqlx::query("DELETE FROM checklist.project_grants WHERE issuer_id=$1 AND project_id=$2")
        .bind(worker)
        .bind(OTHER_PROJECT)
        .execute(pool)
        .await
        .unwrap();
}

const BULK_EVENTS_SQL: &str = "WITH ps AS (SELECT p, ord - 1 AS idx FROM unnest($1::text[]) WITH ORDINALITY AS u(p, ord)),
     gen AS (
         SELECT CASE WHEN $6 THEN (($5 - 1 - ps.idx) * $2 + n)
                     ELSE ((n - 1) * $5 + ps.idx + 1) END AS off,
                ps.p, n
         FROM ps CROSS JOIN generate_series(1, $2) AS n
     ),
     ins_msgs AS (
         INSERT INTO checklist.messages
             (project_id,id,revision,task_id,author,author_kind,origin,kind,
              effective_audience,body,requires_action,pickup_pending,created_at)
         SELECT g.p, 'msg-' || g.p || '-' || g.n, 1, 'task-' || g.p, 'system',
                'system', 'service', 'direction', 'all',
                'Dir ' || g.p || ' #' || g.n || ' ' || repeat('m', 120),
                true, false, clock_timestamp()
         FROM gen g WHERE g.n % 2 = 0 RETURNING project_id, id
     ),
     ins_ids AS (
         INSERT INTO checklist.event_ids(id, seq, occurred_at)
         SELECT 'ev-' || g.p || '-' || g.n, $3 + g.off,
                clock_timestamp() + (g.off || ' microseconds')::interval
         FROM gen g RETURNING id, seq, occurred_at
     )
INSERT INTO checklist.events
    (seq,occurred_at,id,project_id,entity_id,actor,kind,entity_kind,
     entity_revision,visibility,payload)
SELECT i.seq, i.occurred_at, i.id, g.p,
       CASE WHEN g.n % 2 = 0 THEN 'msg-' || g.p || '-' || g.n ELSE 'task-' || g.p END,
       'actor-1',
       CASE WHEN g.n % 2 = 0 THEN 'message_saved' ELSE 'work_claimed' END,
       CASE WHEN g.n % 2 = 0 THEN 'message' ELSE 'task' END,
       1, 'project',
       jsonb_build_object('task_id', 'task-' || g.p, 'attempt_id', 'att-' || g.p, 'blob', repeat('x', $4))
FROM gen g JOIN ins_ids i ON i.id = 'ev-' || g.p || '-' || g.n";

pub(super) struct SeedEvent<'a> {
    pub(super) proj: &'a str,
    pub(super) entity: &'a str,
    pub(super) ekind: &'a str,
    pub(super) kind: &'a str,
    pub(super) vis: &'a str,
    pub(super) vkey: Option<&'a str>,
    pub(super) payload: Value,
}

pub(super) async fn append_seed_events(pool: &PgPool, entries: &[SeedEvent<'_>]) {
    let mut tx = pool.begin().await.unwrap();
    let base: i64 = sqlx::query_scalar(
        "UPDATE checklist.installation SET event_head = event_head + $1 RETURNING event_head - $1",
    )
    .bind(entries.len() as i64)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    for (i, e) in entries.iter().enumerate() {
        let seq = base + i as i64 + 1;
        let eid = uuid::Uuid::new_v4().to_string();
        let at: time::OffsetDateTime = sqlx::query_scalar(
            "INSERT INTO checklist.event_ids(id,seq,occurred_at)
             VALUES($1,$2,clock_timestamp()) RETURNING occurred_at",
        )
        .bind(&eid)
        .bind(seq)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.events
                 (seq,occurred_at,id,project_id,entity_id,actor,kind,entity_kind,
                  entity_revision,visibility,visibility_key,payload)
             VALUES($1,$2,$3,$4,$5,'fixture-actor',$6,$7,1,$8,$9,$10)",
        )
        .bind(seq)
        .bind(at)
        .bind(&eid)
        .bind(e.proj)
        .bind(e.entity)
        .bind(e.kind)
        .bind(e.ekind)
        .bind(e.vis)
        .bind(e.vkey)
        .bind(&e.payload)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
}

pub(super) async fn bulk_seed_interleaved_events(
    pool: &PgPool,
    projects: &[String],
    per_project: i64,
    payload_bytes: i32,
    reverse_order: bool,
) {
    let seed_pool = single_conn_pool(pool).await;
    let total = projects.len() as i64 * per_project;
    let mut tx = seed_pool.begin().await.unwrap();
    let base: i64 = sqlx::query_scalar(
        "UPDATE checklist.installation SET event_head = event_head + $1 RETURNING event_head - $1",
    )
    .bind(total)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    sqlx::query(BULK_EVENTS_SQL)
        .bind(projects)
        .bind(per_project)
        .bind(base)
        .bind(payload_bytes)
        .bind(projects.len() as i64)
        .bind(reverse_order)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    seed_pool.close().await;
}
