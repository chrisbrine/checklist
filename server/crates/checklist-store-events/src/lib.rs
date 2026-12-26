//! Durable allocation and transactional publication of Checklist events.

mod fences;

pub use fences::{decrement_event_counts, event_time_bounds, recount_event_fences};

use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

const WRITE_PAGE_ROWS: usize = 200;

pub const EPIC_DELETED: &str = "epic_deleted";

pub struct EventDraft {
    pub id: Uuid,
    pub project_id: Option<String>,
    pub entity_id: Option<String>,
    pub actor: String,
    pub kind: String,
    pub entity_kind: Option<String>,
    pub entity_revision: Option<i64>,
    pub visibility: String,
    pub visibility_key: Option<String>,
    pub owner_proof_id: Option<Uuid>,
    pub payload: Value,
}

impl EventDraft {
    /// A managed original stops being readable at admission, before the sweep.
    pub fn object_removal(project: &str, object: Uuid) -> Self {
        Self {
            id: Uuid::new_v4(),
            project_id: Some(project.to_owned()),
            entity_id: Some(object.to_string()),
            entity_kind: Some("object".into()),
            entity_revision: None,
            actor: "system".into(),
            kind: "object_removal_admitted".into(),
            visibility: "owner".into(),
            visibility_key: None,
            owner_proof_id: None,
            payload: json!({}),
        }
    }
}

macro_rules! write_events {
    ($bounds:literal) => {
        concat!(
            $bounds,
            r#", numbered AS (
            SELECT draft, bounds.start + ordinal AS seq, bounds.occurred_at
            FROM bounds CROSS JOIN jsonb_array_elements($1::jsonb)
                WITH ORDINALITY AS input(draft, ordinal)
        ), reserved AS (
            INSERT INTO checklist.event_ids (id,seq,occurred_at)
            SELECT draft->>'id',seq,occurred_at FROM numbered
            RETURNING id, seq, occurred_at
        ), inserted AS (
            INSERT INTO checklist.events
                (id,seq,occurred_at,project_id,entity_id,actor,kind,entity_kind,entity_revision,
                 visibility,visibility_key,owner_proof_id,payload)
            SELECT reserved.id, reserved.seq, reserved.occurred_at,
                   draft->>'project_id', draft->>'entity_id', draft->>'actor',
                   draft->>'kind', draft->>'entity_kind', (draft->>'entity_revision')::bigint,
                   draft->>'visibility', draft->>'visibility_key',
                   (draft->>'owner_proof_id')::uuid, draft->'payload'
            FROM numbered JOIN reserved USING (seq)
            RETURNING tableoid <> 'checklist.events_default'::regclass AS placed,
                      seq, project_id, entity_kind, visibility
        ), fence_updates AS (
            SELECT COALESCE(project_id, '') AS project_id,
                   family,
                   max(seq) AS max_seq,
                   COALESCE(max(seq) FILTER (WHERE visibility = 'project'), 0) AS project_max_seq,
                   COALESCE(max(seq) FILTER (WHERE visibility IN ('project', 'owner')), 0) AS owner_max_seq,
                   count(*) AS event_count
            FROM inserted
            CROSS JOIN LATERAL (
                SELECT ''::text COLLATE "C" AS family
                UNION ALL
                SELECT entity_kind COLLATE "C"
                WHERE entity_kind IS NOT NULL AND entity_kind <> ''
            ) f
            GROUP BY 1, 2
        ), fenced AS (
            INSERT INTO checklist.event_fence_counters
                (project_id, family, max_seq, project_max_seq, owner_max_seq, event_count)
            SELECT project_id, family, max_seq, project_max_seq, owner_max_seq, event_count
            FROM fence_updates
            ORDER BY project_id, family
            ON CONFLICT (project_id, family) DO UPDATE SET
                max_seq = GREATEST(checklist.event_fence_counters.max_seq, EXCLUDED.max_seq),
                project_max_seq = GREATEST(
                    checklist.event_fence_counters.project_max_seq,
                    EXCLUDED.project_max_seq
                ),
                owner_max_seq = GREATEST(
                    checklist.event_fence_counters.owner_max_seq,
                    EXCLUDED.owner_max_seq
                ),
                event_count = checklist.event_fence_counters.event_count + EXCLUDED.event_count
        ), checked AS (
            SELECT count(*) = $3 AND COALESCE(bool_and(placed), false) AS placed FROM inserted
        )
        SELECT checked.placed, bounds.start, bounds.occurred_at FROM checked CROSS JOIN bounds"#
        )
    };
}

const ALLOCATE_EVENTS: &str = write_events!(
    "WITH bounds AS (
        UPDATE checklist.installation
        SET event_head = event_head + $2,
            event_window_epoch = event_window_epoch + CASE WHEN $4 THEN 1 ELSE 0 END
        RETURNING event_head - $2 AS start, clock_timestamp() AS occurred_at
    )"
);
const CONTINUE_EVENTS: &str =
    write_events!("WITH bounds AS (SELECT $2::bigint AS start, $4::timestamptz AS occurred_at)");

/// All work that can access domain rows has finished. This is the only
/// allocator for live events. Commit order and event order are identical.
pub fn finish_transaction<'a>(
    tx: Transaction<'a, Postgres>,
    events: Vec<EventDraft>,
    wake_jobs: bool,
) -> impl std::future::Future<Output = Result<(), Error>> + Send + 'a {
    let fut: std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), Error>> + Send + 'a>> =
        Box::pin(finish_transaction_inner(tx, events, wake_jobs));
    fut
}

async fn finish_transaction_inner(
    mut tx: Transaction<'_, Postgres>,
    events: Vec<EventDraft>,
    wake_jobs: bool,
) -> Result<(), Error> {
    let wake_changes = !events.is_empty();
    if wake_changes {
        refresh_health_targets(&mut tx, &events).await?;
        write_events(&mut tx, events).await?;
    }
    if wake_changes || wake_jobs {
        sqlx::query(
            "SELECT pg_notify(channel, '')
             FROM (VALUES ('checklist_changes', $1::boolean), ('checklist_jobs', $2::boolean))
                  AS wakes(channel, needed)
             WHERE needed",
        )
        .bind(wake_changes)
        .bind(wake_jobs)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn refresh_health_targets(db: &mut PgConnection, events: &[EventDraft]) -> Result<(), Error> {
    let mut by_project: std::collections::BTreeMap<&str, Vec<&str>> =
        std::collections::BTreeMap::new();
    for event in events {
        if is_health_refresh_event(event)
            && let (Some(project), Some(task)) =
                (event.project_id.as_deref(), event.entity_id.as_deref())
        {
            by_project.entry(project).or_default().push(task);
        }
    }
    for (project, mut tasks) in by_project {
        tasks.sort_unstable();
        tasks.dedup();
        sqlx::query(
            "UPDATE checklist.tickets t
             SET health_due_at=LEAST(t.health_due_at,statement_timestamp())
             FROM checklist.statuses s
             WHERE t.project_id=$1 AND t.id=ANY($2::text[])
               AND s.project_id=t.project_id AND s.id=t.status_id
               AND (t.health_due_at IS NOT NULL OR t.details ? 'work_health'
                    OR s.category IN ('active','review') OR t.active_attempt_id IS NOT NULL)
               AND NOT t.archived AND NOT t.purged AND NOT t.trashed",
        )
        .bind(project)
        .bind(&tasks)
        .execute(&mut *db)
        .await?;
    }
    Ok(())
}

fn is_health_refresh_event(event: &EventDraft) -> bool {
    event.entity_kind.as_deref() == Some("task")
        && matches!(
            event.kind.as_str(),
            "work_claimed"
                | "work_checkpoint"
                | "work_takeover"
                | "work_submitted"
                | "task_transitioned"
                | "status_remapped"
                | "review_recorded"
                | "task_completed"
        )
}

async fn write_events(db: &mut PgConnection, events: Vec<EventDraft>) -> Result<(), Error> {
    prelock_event_references(db, &events).await?;
    let count = i64::try_from(events.len()).map_err(|_| Error::InvalidInput)?;
    // Epic deletion drops retained event rows, leaving the floor in place.
    // Only its successful audit draft reaches this final transaction step.
    let reset_window = events.iter().any(|event| event.kind == EPIC_DELETED);
    let mut events = events.into_iter();
    let mut start = 0_i64;
    let mut time = None::<OffsetDateTime>;
    while events.len() != 0 {
        let page: Vec<_> = events
            .by_ref()
            .take(WRITE_PAGE_ROWS)
            .map(draft_value)
            .collect();
        let length = page.len() as i64;
        let page = Value::Array(page);
        let (placed, offset, occurred_at): (bool, i64, OffsetDateTime) = if let Some(time) = time {
            sqlx::query_as(CONTINUE_EVENTS)
                .bind(page)
                .bind(start)
                .bind(length)
                .bind(time)
                .fetch_one(&mut *db)
                .await?
        } else {
            // Reserve the whole contiguous range and write the first page
            // in one statement. The clock lock and time cover every page.
            sqlx::query_as(ALLOCATE_EVENTS)
                .bind(page)
                .bind(count)
                .bind(length)
                .bind(reset_window)
                .fetch_one(&mut *db)
                .await?
        };
        if !placed {
            return Err(Error::Fenced);
        }
        start = offset + length;
        time = Some(occurred_at);
    }
    Ok(())
}

fn draft_value(event: EventDraft) -> Value {
    json!({
        "id": event.id,
        "project_id": event.project_id,
        "entity_id": event.entity_id,
        "actor": event.actor,
        "kind": event.kind,
        "entity_kind": event.entity_kind,
        "entity_revision": event.entity_revision,
        "visibility": event.visibility,
        "visibility_key": event.visibility_key,
        "owner_proof_id": event.owner_proof_id,
        "payload": event.payload,
    })
}

// Lock the foreign-key targets before the event clock. Inserts through the
// partitioned parent can then check them without acquiring new domain locks.
async fn prelock_event_references(
    db: &mut PgConnection,
    events: &[EventDraft],
) -> Result<(), Error> {
    let mut projects: Vec<_> = events
        .iter()
        .filter_map(|event| event.project_id.as_deref())
        .collect();
    let mut proofs: Vec<_> = events
        .iter()
        .filter_map(|event| event.owner_proof_id)
        .collect();
    projects.sort_unstable();
    projects.dedup();
    proofs.sort_unstable();
    proofs.dedup();
    if !projects.is_empty() {
        let rows = sqlx::query!(
            r#"SELECT id::text AS "id!" FROM checklist.projects
               WHERE id = ANY($1::text[]) ORDER BY id FOR KEY SHARE"#,
            &projects as &[&str]
        )
        .fetch_all(&mut *db)
        .await?;
        if rows.len() != projects.len() {
            return Err(Error::Conflict);
        }
    }
    if !proofs.is_empty() {
        let rows = sqlx::query!(
            "SELECT challenge_id FROM checklist.owner_proofs WHERE challenge_id = ANY($1::uuid[])
             ORDER BY challenge_id FOR KEY SHARE",
            &proofs
        )
        .fetch_all(db)
        .await?;
        if rows.len() != proofs.len() {
            return Err(Error::Conflict);
        }
    }
    Ok(())
}
