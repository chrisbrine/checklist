//! Carry queued notes to the new generation of the same native conversation.
//! The caller proves the same conversation: the broker found the session by
//! machine lineage, provider, native conversation and subagent, and checked
//! the same machine and native scope before it raised the generation.
use super::persist::queue;
use super::*;
use checklist_store_events::EventDraft;

/// Receipts carried in one enrollment or one authenticated read.
const CARRY_LIMIT: i64 = 200;
const FIELDS: &str = include_str!("carry_over.sql");
const SOURCES: &str = include_str!("carry_sources.sql");

#[derive(sqlx::FromRow)]
struct Source {
    id: String,
    message_id: String,
    source_generation: i64,
    attempt: Option<String>,
    label: Option<String>,
    triage: Option<String>,
    closure_ref: Option<String>,
    relay_skip_for: Option<String>,
}

/// Finds an older receipt in the caller's broker grant lineage.
pub async fn carry_pending(
    db: &mut PgConnection,
    session: &str,
    generation: i64,
) -> Result<Option<String>, Error> {
    if generation <= 1 {
        return Ok(None);
    }
    let query = format!("SELECT d.project_id::text {SOURCES} LIMIT 1");
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(query))
        .bind(session)
        .bind(generation)
        .fetch_optional(db)
        .await?)
}

/// Enrollments and authenticated inbox readers each carry one batch.
pub async fn carry_generation(
    db: &mut PgConnection,
    session: &str,
    generation: i64,
) -> Result<Vec<EventDraft>, Error> {
    carry(db, session, generation)
        .await
        .map_err(|fault| match fault {
            Fault::Store(error) => error,
            Fault::Rule(..) => Error::Conflict,
        })
}

async fn carry(
    db: &mut PgConnection,
    session: &str,
    generation: i64,
) -> Result<Vec<EventDraft>, Fault> {
    let Some((project, target)) = live_target(db, session, generation).await? else {
        return Ok(Vec::new());
    };
    let query = format!(
        "{FIELDS} {SOURCES} ORDER BY d.created_at,d.storage_order LIMIT $3 FOR UPDATE OF d"
    );
    let sources: Vec<Source> = sqlx::query_as(sqlx::AssertSqlSafe(query))
        .bind(session)
        .bind(generation)
        .bind(CARRY_LIMIT)
        .fetch_all(&mut *db)
        .await?;
    let mut write = Write {
        project: &project,
        actor: Actor::system(),
        events: Vec::new(),
    };
    for source in sources {
        carry_one(db, &mut write, &source, target.clone()).await?;
    }
    Ok(write.events)
}

async fn live_target(
    db: &mut PgConnection,
    session: &str,
    generation: i64,
) -> Result<Option<(String, routing::Target)>, Fault> {
    let project: Option<String> = sqlx::query_scalar(
        "SELECT w.project_id::text FROM checklist.identity_broker_sessions b
         JOIN checklist.workspace_grants w ON w.id=b.workspace_id WHERE b.session_id=$1",
    )
    .bind(session)
    .fetch_optional(&mut *db)
    .await?;
    let Some(project) = project else {
        return Ok(None);
    };
    Ok(
        routing::live_session(db, &project, session, Some("session_inbox"))
            .await?
            .filter(|live| live.generation == generation)
            .map(|live| (project, live.target("resumed_conversation", None))),
    )
}

async fn carry_one(
    db: &mut PgConnection,
    write: &mut Write<'_>,
    source: &Source,
    mut target: routing::Target,
) -> Result<(), Fault> {
    target.attempt = source.attempt.clone();
    target.label = source.label.clone();
    target.triage = source.triage.clone();
    let (session, generation) = (target.session.clone(), target.generation);
    let copy = match queue(db, write, &source.message_id, target).await? {
        Some(delivery) => {
            let id = delivery["id"].as_str().ok_or(Error::Conflict)?.to_owned();
            link(db, write.project, source, &id).await?;
            id
        }
        // A live copy of this note already exists at the new generation.
        None => {
            live_copy(
                db,
                write.project,
                &source.message_id,
                (&session, generation),
            )
            .await?
        }
    };
    let revision: i64 = sqlx::query_scalar(
        "UPDATE checklist.deliveries SET state='fenced',revision=revision+1,updated_at=clock_timestamp(),
           details=details || jsonb_build_object('fence_reason',CASE WHEN $3::text IS NULL
               THEN 'generation_rotated' ELSE 'native_closure' END,'carried_to_delivery_id',$4::text,
               'fenced_at',floor(extract(epoch FROM clock_timestamp()))::bigint)
         WHERE project_id=$1 AND id=$2 RETURNING revision::bigint",
    )
    .bind(write.project)
    .bind(&source.id)
    .bind(source.closure_ref.as_deref())
    .bind(&copy)
    .fetch_one(&mut *db)
    .await?;
    write.emit(
        &source.id,
        "message_delivery_fenced",
        "delivery",
        revision,
        json!({"message_id":source.message_id,"carried_to_delivery_id":copy}),
    );
    Ok(())
}

async fn link(
    db: &mut PgConnection,
    project: &str,
    source: &Source,
    copy: &str,
) -> Result<(), Fault> {
    sqlx::query(
        "UPDATE checklist.deliveries
         SET push_state=CASE WHEN $4::text IS NULL THEN push_state ELSE 'relay_skipped' END,
             details=details || jsonb_strip_nulls(jsonb_build_object('resumed_from_delivery_id',$3::text,
               'resumed_from_generation',$5::bigint,'resumed_native_closure_ref',$6::text,
               'relay_skipped_for_delivery_id',$4::text))
         WHERE project_id=$1 AND id=$2",
    )
    .bind(project)
    .bind(copy)
    .bind(&source.id)
    .bind(source.relay_skip_for.as_deref())
    .bind(source.source_generation)
    .bind(source.closure_ref.as_deref())
    .execute(&mut *db)
    .await?;
    Ok(())
}

async fn live_copy(
    db: &mut PgConnection,
    project: &str,
    message: &str,
    (session, generation): (&str, i64),
) -> Result<String, Fault> {
    sqlx::query_scalar(
        "SELECT id::text FROM checklist.deliveries
         WHERE project_id=$1 AND message_id=$2 AND recipient_session_id=$3 AND recipient_generation=$4
           AND details @> '{\"live_copy\":true}'",
    )
    .bind(project)
    .bind(message)
    .bind(session)
    .bind(generation)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Fault::Store(Error::Conflict))
}
