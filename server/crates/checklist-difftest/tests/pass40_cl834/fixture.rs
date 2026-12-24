use super::identity_fixture::{Fixture, PROJECT, native_binding};
use checklist_domain::identity::{Audience, Permission};
use checklist_store_core::{Error, Lane, Primary};
use checklist_store_events::{EventDraft, finish_transaction};
use checklist_store_project_service::projects::{
    ContextNotice, Effects, HookFuture, PolicyChange, ProjectHooks, Projection, apply,
};
use checklist_store_projects::{Actor, Fault};
use checklist_store_runtime::activity::{ActivityRequest, AuthorizeActivity, Coverage};
use checklist_store_runtime::identity::Subject;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub(super) const SETTINGS: &str = r#"{"work_health_settings":
    {"enabled":true,"inactivity_minutes":15,"response_grace_minutes":2}}"#;

pub(super) struct Reader(pub(super) Subject);

impl AuthorizeActivity for Reader {
    async fn authorize(
        &self,
        _: &mut PgConnection,
        _: ActivityRequest<'_>,
    ) -> Result<Coverage, Error> {
        Coverage::new(self.0.clone(), vec![(PROJECT.into(), 1)], None)
    }
}

struct NoopHooks;

impl ProjectHooks for NoopHooks {
    fn settings_changed(&self, _: &Value) -> Result<bool, Error> {
        Ok(false)
    }
    fn apply_settings<'a>(
        &'a self,
        _: &'a mut PgConnection,
        _: &'a str,
        _: &'a Value,
    ) -> HookFuture<'a, Result<(), Error>> {
        Box::pin(async { Ok(()) })
    }
    fn apply_policy<'a>(
        &'a self,
        _: &'a mut PgConnection,
        _: PolicyChange<'a>,
        _: &'a mut Vec<EventDraft>,
    ) -> HookFuture<'a, Result<(), Fault>> {
        Box::pin(async { Ok(()) })
    }
    fn queue_context_notice<'a>(
        &'a self,
        _: &'a mut PgConnection,
        _: &'a str,
        _: &'a Actor,
        _: &'a ContextNotice,
    ) -> HookFuture<'a, Result<(), Fault>> {
        Box::pin(async { Ok(()) })
    }
    fn project_ticket<'a>(
        &'a self,
        _: &'a mut PgConnection,
        _: &'a str,
        _: &'a mut Value,
        _: Projection<'a>,
    ) -> HookFuture<'a, Result<(), Fault>> {
        Box::pin(async { Ok(()) })
    }
}

pub(super) struct World {
    pub(super) f: Fixture,
    pub(super) issuer: String,
    pub(super) reader: Reader,
}

impl World {
    pub(super) async fn new() -> Self {
        let f = Fixture::new().await;
        f.store.prepare_event_window().await.unwrap();
        let (key, machine) = f.machine(Permission::Write).await;
        let agent = f.agent(&key, &machine, &native_binding()).await;
        seed_project(&f.pool, PROJECT, "ID", false).await;
        let subject = f
            .service
            .authenticate(&agent.access_token, Audience::Agent)
            .await
            .unwrap();
        Self {
            issuer: agent.issuer_id,
            reader: Reader(subject),
            f,
        }
    }

    pub(super) fn primary(&self) -> Primary {
        Primary::for_verified_primary(self.f.pool.clone(), self.f.store.identity())
    }

    pub(super) async fn add_active(
        &self,
        project: &str,
        prefix: &str,
        count: i32,
        due_secs_ago: i64,
    ) {
        sqlx::query(
            "WITH inserted AS (
                INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,
                    readiness,created_at,health_due_at,active_attempt_id)
                SELECT $1,$2||n,$2||'-'||n,1,'epic','active','T','ready',
                    clock_timestamp()-interval '3 hours',
                    clock_timestamp()-make_interval(secs=>$4::double precision)+make_interval(secs=>n),
                    'att-'||$2||n
                FROM generate_series(1,$3) n RETURNING id
            )
            INSERT INTO checklist.attempts(project_id,id,revision,task_id,session_id,principal,
                phase,state,authorization_generation,started_at,health_progress_at)
            SELECT $1,'att-'||id,1,id,$5,$5,'implementation','active',1,
                clock_timestamp()-interval '2 hours',clock_timestamp()-interval '2 hours'
            FROM inserted",
        )
        .bind(project)
        .bind(prefix)
        .bind(count)
        .bind(due_secs_ago)
        .bind(&self.issuer)
        .execute(&self.f.pool)
        .await
        .unwrap();
    }

    pub(super) async fn ticket_state(
        &self,
        project: &str,
        id: &str,
    ) -> (i64, bool, bool, Value, i64) {
        sqlx::query_as(
            "SELECT t.revision::bigint,
                t.health_due_at IS NOT NULL,
                t.health_due_at IS NOT NULL AND t.health_due_at <= clock_timestamp(),
                COALESCE(t.details->'work_health','null'::jsonb),
                (SELECT count(*) FROM checklist.messages m
                 WHERE (m.project_id,m.task_id)=(t.project_id,t.id))
             FROM checklist.tickets t WHERE t.project_id=$1 AND t.id=$2",
        )
        .bind(project)
        .bind(id)
        .fetch_one(&self.f.pool)
        .await
        .unwrap()
    }
}

pub(super) async fn seed_project(
    pool: &sqlx::PgPool,
    project: &str,
    prefix: &str,
    create_project: bool,
) {
    if create_project {
        sqlx::query(
            "INSERT INTO checklist.projects(id,revision,name,key_prefix,agent_rule_changes,
                policy_revision,taxonomy_revision,settings_revision,context_revision,closed_days,
                next_ticket_number,next_epic_number,next_triage_number,created_at,updated_at,details)
             VALUES($1,1,$1,$2,'allowed',1,1,1,1,30,1,1,1,clock_timestamp(),clock_timestamp(),$3::jsonb)",
        )
        .bind(project)
        .bind(prefix)
        .bind(SETTINGS)
        .execute(pool)
        .await
        .unwrap();
    } else {
        sqlx::query(
            "UPDATE checklist.projects SET agent_rule_changes='allowed', details=details||$2::jsonb
             WHERE id=$1",
        )
        .bind(project)
        .bind(SETTINGS)
        .execute(pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO checklist.project_work_fences(project_id) VALUES($1) ON CONFLICT DO NOTHING",
    )
    .bind(project)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,'epic',$2||'-E1',1,'E')",
    )
    .bind(project)
    .bind(prefix)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         SELECT $1,c,1,c,c,n FROM unnest(ARRAY['active','queued','review','done'])
         WITH ORDINALITY x(c,n)",
    )
    .bind(project)
    .execute(pool)
    .await
    .unwrap();
}

pub(super) async fn retire_and_commit(
    primary: &Primary,
    issuer: &str,
    status_id: &str,
    target: &str,
    task_id: &str,
) {
    let (mut tx, _) = primary.begin(Lane::Write).await.unwrap();
    let actor = Actor {
        principal: issuer.into(),
        issuer: issuer.into(),
        generation: 1,
        proof: None,
        key_version: 1,
        command_id: Uuid::new_v4().to_string(),
    };
    let mut events = Vec::new();
    let args = json!({
        "status_id": status_id,
        "expected_revision": 1,
        "remap_target_status_id": target,
        "expected_task_revisions": { task_id: 1 },
    });
    let mut effects = Effects {
        actor: &actor,
        events: &mut events,
        origin: None,
        hooks: &NoopHooks,
    };
    let result = apply(&mut tx, "status_retire", Some(PROJECT), &args, &mut effects)
        .await
        .unwrap();
    assert_eq!(result["retired"], true);
    finish_transaction(tx, events, false).await.unwrap();
}
