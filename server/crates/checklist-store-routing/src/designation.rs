//! Current installation designation and the pinned native recipient binding.
use crate::routing;
use checklist_store_core::Error;
use checklist_store_projects::Fault;
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
pub struct Designation {
    /// Distinct from the native session and normal project grant generations.
    pub id: Uuid,
    pub home_project: String,
    pub generation: i64,
    session_generation: i64,
}

pub async fn current(
    db: &mut PgConnection,
    session: &str,
    generation: Option<i64>,
    capability: Option<&str>,
) -> Result<Option<(Designation, routing::LiveSession)>, Fault> {
    current_bound(db, session, generation, capability, None).await
}

pub async fn request_designation(
    db: &mut PgConnection,
    session: &str,
    generation: i64,
    method: &str,
    replacing: bool,
) -> Result<Option<(Designation, i64)>, Error> {
    match current_bound(db, session, Some(generation), Some(method), Some(replacing)).await {
        Ok(current) => Ok(current.map(|(designation, live)| (designation, live.grant_generation))),
        Err(Fault::Store(error)) => Err(error),
        Err(Fault::Rule(..)) => Err(Error::Unauthorized),
    }
}

async fn current_bound(
    db: &mut PgConnection,
    session: &str,
    generation: Option<i64>,
    capability: Option<&str>,
    request_write_lock: Option<bool>,
) -> Result<Option<(Designation, routing::LiveSession)>, Fault> {
    let grant: Option<Designation> = sqlx::query_as(
        "SELECT d.id,d.home_project_id::text AS home_project,d.session_generation::bigint,d.generation::bigint
         FROM checklist.orchestrator_head h JOIN checklist.orchestrator_designations d
           ON d.id=h.current_designation_id AND d.current
         WHERE d.session_id=$1 AND ($2::bigint IS NULL OR d.session_generation=$2)",
    )
    .bind(session)
    .bind(generation)
    .fetch_optional(&mut *db)
    .await?;
    let Some(grant) = grant else {
        return Ok(None);
    };
    let Some(mut live) = routing::live_session(db, &grant.home_project, session, capability)
        .await?
        .filter(|live| live.generation == grant.session_generation)
    else {
        return Ok(None);
    };
    if request_write_lock == Some(true) {
        // Applying the answer may replace this row. Acquire the write lock
        // after the home binding so concurrent applications need no lock upgrade.
        sqlx::query("SELECT 1 FROM checklist.orchestrator_head FOR UPDATE")
            .execute(&mut *db)
            .await?;
    }
    let current: Option<Uuid> = sqlx::query_scalar(
        "SELECT d.id FROM checklist.orchestrator_head h JOIN checklist.orchestrator_designations d
           ON d.id=h.current_designation_id AND d.current
         JOIN checklist.workspace_grants w ON w.project_id=d.home_project_id AND w.binding_scope=d.binding_scope
         JOIN checklist.identity_broker_sessions b ON b.workspace_id=w.id AND b.session_id=d.session_id
         WHERE d.id=$1 AND d.generation=$2
           AND (NOT $3 OR (w.permission='write' AND (b.attestation->'roles') ? 'worker'))
         FOR SHARE OF h,d",
    ).bind(grant.id).bind(grant.generation).bind(request_write_lock.is_some()).fetch_optional(db).await?;
    live.designation = Some(routing::DesignationFence {
        id: grant.id,
        generation: grant.generation,
    });
    Ok(current.map(|_| (grant, live)))
}
