use checklist_store_activity::health::{HealthFacts, HealthLookup, HealthTarget, Progress};
use checklist_store_core::Error;
use serde_json::Value;
use sqlx::PgConnection;

pub struct Health;

#[derive(sqlx::FromRow)]
struct Target {
    kind: String,
    id: String,
    phase: String,
    session_id: String,
    generation: i64,
    session_state: String,
    last_seen: Option<String>,
    progress_at: Option<i64>,
    progress_id: Option<String>,
}

impl HealthLookup for Health {
    async fn facts(
        &self,
        db: &mut PgConnection,
        project: &str,
        task: &str,
    ) -> Result<HealthFacts, Error> {
        let category: String = sqlx::query_scalar(
            "SELECT s.category FROM checklist.tickets t JOIN checklist.statuses s
               ON s.project_id=t.project_id AND s.id=t.status_id WHERE t.project_id=$1 AND t.id=$2",
        )
        .bind(project)
        .bind(task)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::NotFound)?;
        let target = health_target(db, project, task).await?;
        let known_waits = known_waits(db, project, task).await?;
        let running_jobs = running_jobs(db, project, task).await?;
        let mut facts = HealthFacts {
            active_attention: matches!(category.as_str(), "active" | "review") || target.is_some(),
            target: None,
            progress: None,
            session_state: None,
            last_seen: None,
            known_waits,
            running_jobs,
        };
        if let Some(target) = target {
            let clock = target_clock(&target.kind);
            facts.progress = target
                .progress_at
                .zip(target.progress_id)
                .map(|(at, token)| Progress {
                    at,
                    token,
                    clock: clock.into(),
                });
            facts.target = Some(HealthTarget {
                kind: target.kind,
                id: target.id,
                phase: target.phase,
                session_id: target.session_id,
                generation: target.generation,
            });
            facts.session_state = Some(target.session_state);
            facts.last_seen = target.last_seen;
        }
        Ok(facts)
    }
}

fn target_clock(kind: &str) -> &'static str {
    if kind == "attempt" {
        "attempt"
    } else {
        "orchestration"
    }
}

async fn health_target(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Option<Target>, Error> {
    Ok(sqlx::query_as(
            "WITH RECURSIVE tree AS (
                  SELECT a.* FROM checklist.tickets t JOIN checklist.attempts a
                    ON a.project_id=t.project_id AND a.task_id=t.id AND a.id=t.active_attempt_id
                  WHERE t.project_id=$1 AND t.id=$2 AND a.state='active'
                  UNION
                  SELECT a.* FROM tree p JOIN checklist.attempts a
                    ON a.project_id=p.project_id AND a.task_id=p.task_id AND a.parent_attempt_id=p.id
                  WHERE a.state='active'
                ), attempt AS (
                  SELECT 'attempt'::text AS kind,a.id::text,a.phase,a.session_id::text,
                         a.authorization_generation::bigint AS generation,s.state AS session_state,
                         s.last_seen::text,
                         floor(extract(epoch FROM p.health_progress_at))::bigint AS progress_at,
                         p.id::text || ':' || COALESCE(md5(p.details->>'progress'),'started') AS progress_id,
                         0 AS priority
                  FROM tree a JOIN checklist.sessions s ON s.id=a.session_id
                    AND s.authorization_generation=a.authorization_generation AND s.ended_at IS NULL
                  JOIN checklist.issuer_bindings i ON i.id=s.id
                    AND i.generation=s.authorization_generation AND i.revoked_at IS NULL
                  JOIN checklist.project_grants g ON g.issuer_id=s.id AND g.project_id=a.project_id AND g.revoked_at IS NULL
                  LEFT JOIN LATERAL (SELECT p.* FROM tree p WHERE p.health_progress_at IS NOT NULL
                    ORDER BY p.health_progress_at DESC,p.id LIMIT 1) p ON true
                  WHERE a.parent_attempt_id IS NULL
                ), triage AS (
                  SELECT 'orchestration'::text AS kind,o.id::text,'implementation'::text AS phase,
                         o.session_id::text,o.authorization_generation::bigint AS generation,
                         s.state AS session_state,s.last_seen::text,
                         floor(extract(epoch FROM COALESCE((o.details->>'last_checkpoint')::timestamptz,o.started_at)))::bigint AS progress_at,
                         o.id::text || ':' || COALESCE(md5(o.details->>'progress'),'started') AS progress_id,1 AS priority
                  FROM checklist.triage_memberships m JOIN checklist.triage_orchestrations o
                    ON o.project_id=m.project_id AND o.triage_id=m.triage_id
                  JOIN checklist.sessions s ON s.id=o.session_id AND s.ended_at IS NULL
                    AND s.authorization_generation=o.authorization_generation
                  JOIN checklist.issuer_bindings i ON i.id=s.id AND i.generation=s.authorization_generation AND i.revoked_at IS NULL
                  JOIN checklist.project_grants g ON g.issuer_id=s.id AND g.project_id=o.project_id AND g.revoked_at IS NULL
                  WHERE m.project_id=$1 AND m.task_id=$2 AND m.exited_at IS NULL
                    AND o.ended_at IS NULL AND o.state='active'
                )
                SELECT * FROM (SELECT * FROM attempt UNION ALL SELECT * FROM triage) targets
                ORDER BY priority LIMIT 1",
        ).bind(project).bind(task).fetch_optional(db).await?)
}

async fn known_waits(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Vec<Value>, Error> {
    Ok(sqlx::query_scalar(
            "SELECT reason FROM (
                SELECT jsonb_build_object('kind','human_request','id',id,'state',state) AS reason
                FROM checklist.human_requests WHERE project_id=$1 AND task_id=$2 AND blocking
                  AND state NOT IN ('answered','canceled','cancelled','superseded','resolved')
                UNION ALL
                SELECT jsonb_build_object('kind','prerequisite','id',r.target_task_id,'state',s.category)
                FROM checklist.relations r JOIN checklist.tickets t
                  ON t.project_id=r.project_id AND t.id=r.target_task_id
                JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
                WHERE r.project_id=$1 AND r.source_task_id=$2 AND r.relation='prerequisite'
                  AND r.required AND s.category NOT IN ('done','canceled')
             ) waits ORDER BY reason->>'kind',reason->>'id' LIMIT 64",
        ).bind(project).bind(task).fetch_all(db).await?)
}

async fn running_jobs(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Vec<Value>, Error> {
    Ok(sqlx::query_scalar(
            "SELECT jsonb_build_object('kind','source_execution','id',id,'state',state)
             FROM checklist.workflow_records WHERE project_id=$1 AND task_id=$2 AND family='source_execution'
               AND state IN ('queued','running','interrupted') ORDER BY created_at,id LIMIT 32",
        ).bind(project).bind(task).fetch_all(db).await?)
}

#[derive(sqlx::FromRow)]
pub struct DueHealth {
    pub project: String,
    pub task: String,
    pub key: String,
}

/// Put off the due check of one ticket by five minutes, so that the others get their turn.
pub async fn postpone_health(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<(), Error> {
    sqlx::query(
        "UPDATE checklist.tickets SET health_due_at=statement_timestamp()+interval '5 minutes'
         WHERE project_id=$1 AND id=$2 AND health_due_at<=statement_timestamp()",
    )
    .bind(project)
    .bind(task)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn due_health_targets(db: &mut PgConnection) -> Result<Vec<DueHealth>, Error> {
    Ok(sqlx::query_as(
            "SELECT t.project_id::text AS project,t.id::text AS task,t.key::text AS key FROM checklist.tickets t JOIN checklist.projects p ON p.id=t.project_id
             WHERE NOT p.archived AND NOT t.archived AND NOT t.purged AND NOT t.trashed
               AND t.health_due_at <= statement_timestamp()
             ORDER BY t.health_due_at,t.project_id,t.id LIMIT 16
             FOR SHARE OF t SKIP LOCKED",
        ).fetch_all(db).await?)
}
