//! Carry queued notes to the new generation of the same native conversation.
//! The caller proves the same conversation: the broker found the session by
//! machine lineage, provider, native conversation and subagent, and checked
//! the same machine and native scope before it raised the generation.
use super::persist::queue;
use super::*;
use checklist_store_events::EventDraft;
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// Receipts carried in one enrollment or one authenticated read.
const CARRY_LIMIT: i64 = 200;
const FIELDS: &str = include_str!("carry_over.sql");
const SOURCES: &str = include_str!("carry_sources.sql");
static PENDING_SQL: OnceLock<String> = OnceLock::new();
static CARRY_SQL: OnceLock<String> = OnceLock::new();

#[derive(sqlx::FromRow)]
struct Source {
    project: String,
    id: String,
    message_id: String,
    source_generation: i64,
    attempt: Option<String>,
    label: Option<String>,
    triage: Option<String>,
    closure_ref: Option<String>,
    relay_skip_for: Option<String>,
}

fn pending_sql() -> &'static str {
    PENDING_SQL.get_or_init(|| {
        format!(
            "SELECT d.project_id::text {SOURCES} AND ($3::text IS NULL OR d.project_id=$3)
         ORDER BY d.created_at,d.storage_order LIMIT 1"
        )
    })
}

fn carry_sql() -> &'static str {
    CARRY_SQL.get_or_init(|| {
        format!(
            "{FIELDS} {SOURCES} AND ($4::text IS NULL OR d.project_id=$4)
         ORDER BY d.created_at,d.storage_order LIMIT $3 FOR UPDATE OF d"
        )
    })
}

/// Finds an older receipt in the caller's broker grant lineage.
pub async fn carry_pending(
    db: &mut PgConnection,
    session: &str,
    generation: i64,
    project: Option<&str>,
) -> Result<Option<String>, Error> {
    if generation <= 1 {
        return Ok(None);
    }
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(pending_sql()))
        .bind(session)
        .bind(generation)
        .bind(project)
        .fetch_optional(db)
        .await?)
}

/// Enrollments and authenticated inbox readers each carry one batch.
/// The caller holds the work fence for the selected project, or for all of
/// the session's active projects when no project is supplied.
pub async fn carry_generation(
    db: &mut PgConnection,
    session: &str,
    generation: i64,
    project: Option<&str>,
) -> Result<Vec<EventDraft>, Error> {
    carry(db, session, generation, project)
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
    project: Option<&str>,
) -> Result<Vec<EventDraft>, Fault> {
    let sources: Vec<Source> = sqlx::query_as(sqlx::AssertSqlSafe(carry_sql()))
        .bind(session)
        .bind(generation)
        .bind(CARRY_LIMIT)
        .bind(project)
        .fetch_all(&mut *db)
        .await?;
    let mut targets = BTreeMap::new();
    let mut events = Vec::new();
    for source in sources {
        let Some(target) =
            live_target(db, &mut targets, &source.project, (session, generation)).await?
        else {
            continue;
        };
        let mut write = Write {
            project: &source.project,
            actor: Actor::system(),
            events,
        };
        carry_one(db, &mut write, &source, target).await?;
        events = write.events;
    }
    Ok(events)
}

async fn live_target(
    db: &mut PgConnection,
    targets: &mut BTreeMap<String, Option<routing::Target>>,
    project: &str,
    (session, generation): (&str, i64),
) -> Result<Option<routing::Target>, Fault> {
    if let Some(target) = targets.get(project) {
        return Ok(target.clone());
    }
    let target = routing::live_session(db, project, session, Some("session_inbox"))
        .await?
        .filter(|live| live.generation == generation)
        .map(|live| live.target("resumed_conversation", None));
    targets.insert(project.to_owned(), target.clone());
    Ok(target)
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

/// Explain a same-session stale-generation `message_ack` refusal without leaking
/// foreign deliveries or relaxing `FORBIDDEN` fencing (CL-1024).
pub(super) async fn stale_ack_refusal(
    db: &mut PgConnection,
    project: &str,
    delivery: &str,
    (session, generation): (&str, i64),
) -> Result<Fault, Error> {
    let prior: Option<(i64, Option<String>)> = sqlx::query_as(
        "SELECT d.recipient_generation::bigint, d.details->>'carried_to_delivery_id'
         FROM checklist.deliveries d
         WHERE d.project_id=$1 AND d.id=$2 AND d.recipient_session_id=$3
           AND d.recipient_generation<$4
           AND NOT (d.details ?| array['owner_disconnect_ref','restore_incarnation','quarantined'])",
    )
    .bind(project)
    .bind(delivery)
    .bind(session)
    .bind(generation)
    .fetch_optional(db)
    .await?;
    let Some((prior_gen, carried_to)) = prior else {
        return Ok(Fault::code("FORBIDDEN"));
    };
    let details =
        checklist_domain::communication::inbox_generation_guard::stale_ack_refusal_details(
            project,
            prior_gen,
            generation,
            carried_to.as_deref(),
        );
    Ok(Fault::Rule("FORBIDDEN", details))
}

#[cfg(test)]
mod sql_tests {
    use super::*;

    #[test]
    fn carry_sql_is_built_once_with_every_fragment_expanded() {
        for build in [pending_sql, carry_sql] {
            let sql = build();
            assert!(std::ptr::eq(sql, build()));
            assert!(!sql.contains("{SOURCES}") && !sql.contains("{FIELDS}"));
            assert!(sql.contains(SOURCES));
        }
        assert!(carry_sql().starts_with(FIELDS) && carry_sql().ends_with("FOR UPDATE OF d"));
        assert!(pending_sql().ends_with("LIMIT 1"));
    }
}
