//! Transactional event allocation, bounded catch-up and durable-window wakes.

mod retention;

pub use retention::{EventMonth, RetirementApproval};

use crate::admission::{Access, Authorize, Caller, Scope, check_caller};
use crate::base::{Error, Identity, Lane, Store};
use ring::digest::{Context, SHA256};
use serde_json::{Value, json};
use sqlx::postgres::PgListener;
use sqlx::{PgConnection, Postgres, Transaction};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

const PAGE_ROWS: usize = 200;
const WRITE_PAGE_ROWS: usize = 200;
const PAGE_BYTES: usize = 256 * 1024;

pub(crate) const EPIC_DELETED: &str = "epic_deleted";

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

#[derive(Debug)]
pub struct Change {
    seq: i64,
    pub event_id: String,
    pub project_id: Option<String>,
    pub entity_id: Option<String>,
    pub kind: String,
    pub entity_kind: Option<String>,
    pub entity_revision: Option<i64>,
    pub visibility: String,
    pub visibility_key: Option<String>,
    pub occurred_at: OffsetDateTime,
}

/// Internal cursor fields. The HTTP layer seals these with the normalized
/// scope/filter and never serializes an unsealed position to a client.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Position {
    pub identity: Identity,
    pub authority_epoch: i64,
    pub window_epoch: i64,
    pub sequence: i64,
    pub issued_at: OffsetDateTime,
    pub scope_binding: [u8; 32],
}

#[derive(Debug)]
pub struct Page {
    pub changes: Vec<Change>,
    pub next: Position,
    pub caught_up: bool,
}

struct Window {
    floor: i64,
    head: i64,
    epoch: i64,
    now: OffsetDateTime,
}

async fn window(db: &mut PgConnection) -> Result<Window, Error> {
    Ok(sqlx::query_as!(
        Window,
        r#"SELECT event_floor AS "floor!", event_head AS "head!", event_window_epoch AS "epoch!",
                  statement_timestamp() AS "now!"
           FROM checklist.installation"#
    )
    .fetch_one(db)
    .await?)
}

impl Store {
    /// Capture bootstrap projections and their watermark together. Taking a
    /// share of the event-clock row pins commit order during this short read.
    /// The projection callback must only perform bounded, nonlocking reads.
    pub async fn bootstrap_events<T, F>(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        policy: &impl Authorize,
        project: F,
    ) -> Result<(Position, T), Error>
    where
        F: for<'db> AsyncFnOnce(&'db mut PgConnection) -> Result<T, Error>,
    {
        let (mut tx, installation) = self.begin(Lane::Snapshot).await?;
        check_caller(&mut tx, installation.authority_epoch, caller, scope).await?;
        policy
            .authorize(&mut tx, caller, scope, Access::Events)
            .await?;
        // A changed clock/identity row after the initial snapshot yields
        // a serialization failure here, including a concurrent fence.
        let current = sqlx::query_as!(
            Window,
            r#"SELECT event_floor AS "floor!", event_head AS "head!", event_window_epoch AS "epoch!",
                      statement_timestamp() AS "now!"
               FROM checklist.installation FOR SHARE"#
        )
        .fetch_one(&mut *tx)
        .await?;
        let projection = project(&mut tx).await?;
        tx.commit().await?;
        Ok((
            Position {
                identity: self.identity,
                authority_epoch: installation.authority_epoch,
                window_epoch: current.epoch,
                sequence: current.head,
                issued_at: current.now,
                scope_binding: bind_scope(caller, scope),
            },
            projection,
        ))
    }

    /// Authorize each bounded page, then project only events visible to the
    /// current caller. Visibility receives metadata, never event payloads.
    pub async fn read_events(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        position: Position,
        policy: &impl Authorize,
        mut visible: impl FnMut(&Change) -> bool,
    ) -> Result<Page, Error> {
        // Keep window validation and event rows in the same snapshot. A
        // concurrent deletion can otherwise commit between the two reads.
        let (mut tx, installation) = self.begin(Lane::Snapshot).await?;
        check_caller(&mut tx, installation.authority_epoch, caller, scope).await?;
        policy
            .authorize(&mut tx, caller, scope, Access::Events)
            .await?;
        let current = window(&mut tx).await?;
        if position.identity != self.identity
            || position.authority_epoch != installation.authority_epoch
            || position.window_epoch != current.epoch
            || position.scope_binding != bind_scope(caller, scope)
            || !(current.floor..=current.head).contains(&position.sequence)
            || position.issued_at <= current.now - Duration::hours(48)
            || position.issued_at > current.now
        {
            return Err(Error::CursorReset);
        }
        let project = scope.project();
        let rows = sqlx::query_as!(
            Change,
            r#"SELECT seq, id::text AS "event_id!", project_id::text AS "project_id?",
                      entity_id::text AS "entity_id?", kind, entity_kind,
                      entity_revision::bigint AS "entity_revision?", visibility,
                      visibility_key::text AS "visibility_key?", occurred_at
               FROM checklist.events
               WHERE seq > $1 AND seq <= $2 AND ($3::text IS NULL OR project_id = $3)
               ORDER BY seq LIMIT $4"#,
            position.sequence,
            current.head,
            project,
            PAGE_ROWS as i64
        )
        .fetch_all(&mut *tx)
        .await?;
        let filled = rows.len() == PAGE_ROWS;
        let mut bytes = 0;
        let mut sequence = position.sequence;
        let mut changes = Vec::new();
        let mut truncated = false;
        for row in rows {
            if visible(&row) {
                // Account for JSON escaping and fixed per-change wire fields.
                let cost = 256
                    + 6 * (row.event_id.len()
                        + row.kind.len()
                        + row.visibility.len()
                        + row.project_id.as_ref().map_or(0, String::len)
                        + row.entity_id.as_ref().map_or(0, String::len)
                        + row.entity_kind.as_ref().map_or(0, String::len)
                        + row.visibility_key.as_ref().map_or(0, String::len));
                if cost > PAGE_BYTES {
                    return Err(Error::CursorReset);
                }
                if bytes + cost > PAGE_BYTES {
                    truncated = true;
                    break;
                }
                bytes += cost;
                sequence = row.seq;
                changes.push(row);
            } else {
                sequence = row.seq;
            }
        }
        if !truncated && !filled {
            sequence = current.head;
        }
        tx.commit().await?;
        Ok(Page {
            changes,
            next: Position {
                sequence,
                issued_at: current.now,
                ..position
            },
            caught_up: sequence == current.head,
        })
    }
}

fn bind_scope(caller: Caller<'_>, scope: Scope<'_>) -> [u8; 32] {
    fn add(context: &mut Context, text: &str) {
        context.update(&(text.len() as u64).to_be_bytes());
        context.update(text.as_bytes());
    }
    let mut context = Context::new(&SHA256);
    context.update(b"checklist:event-scope:v1");
    add(&mut context, caller.principal());
    match caller {
        Caller::Issuer {
            id,
            kind,
            generation,
            authority_epoch,
            ..
        } => {
            add(&mut context, kind.as_str());
            add(&mut context, id);
            context.update(&generation.to_be_bytes());
            context.update(&authority_epoch.to_be_bytes());
        }
        Caller::Setup {
            authority_epoch, ..
        } => {
            add(&mut context, "setup");
            context.update(&authority_epoch.to_be_bytes());
        }
    }
    match scope {
        Scope::Installation => context.update(&[0]),
        Scope::Project {
            id,
            grant_generation,
        } => {
            context.update(&[1]);
            add(&mut context, id);
            context.update(&grant_generation.to_be_bytes());
        }
    }
    let mut binding = [0; 32];
    binding.copy_from_slice(context.finish().as_ref());
    binding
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
            RETURNING tableoid <> 'checklist.events_default'::regclass AS placed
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
pub(crate) async fn finish_transaction(
    mut tx: Transaction<'static, Postgres>,
    events: Vec<EventDraft>,
    wake_jobs: bool,
) -> Result<(), Error> {
    let wake_changes = !events.is_empty();
    if wake_changes {
        let health_targets: std::collections::BTreeSet<_> = events.iter().filter_map(|event| {
            (event.entity_kind.as_deref() == Some("task") && matches!(event.kind.as_str(),
                "work_claimed" | "work_checkpoint" | "work_takeover" | "work_submitted"
                | "task_transitioned" | "review_recorded" | "task_completed"))
                .then(|| Some((event.project_id.as_deref()?, event.entity_id.as_deref()?)))
                .flatten()
        }).collect();
        for (project, task) in health_targets {
            sqlx::query(
                "UPDATE checklist.tickets SET health_due_at=LEAST(health_due_at,statement_timestamp())
                 WHERE project_id=$1 AND id=$2 AND NOT archived AND NOT purged AND NOT trashed"
            ).bind(project).bind(task).execute(&mut *tx).await?;
        }
        prelock_event_references(&mut tx, &events).await?;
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
                .map(|event| {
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
                })
                .collect();
            let length = page.len() as i64;
            let page = Value::Array(page);
            let (placed, offset, occurred_at): (bool, i64, OffsetDateTime) =
                if let Some(time) = time {
                    sqlx::query_as(CONTINUE_EVENTS)
                        .bind(page)
                        .bind(start)
                        .bind(length)
                        .bind(time)
                        .fetch_one(&mut *tx)
                        .await?
                } else {
                    // Reserve the whole contiguous range and write the first page
                    // in one statement. The clock lock and time cover every page.
                    sqlx::query_as(ALLOCATE_EVENTS)
                        .bind(page)
                        .bind(count)
                        .bind(length)
                        .bind(reset_window)
                        .fetch_one(&mut *tx)
                        .await?
                };
            if !placed {
                return Err(Error::Fenced);
            }
            start = offset + length;
            time = Some(occurred_at);
        }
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Wake {
    Changes,
    Jobs,
    Reconnected,
}

pub struct WakeListener(PgListener);

impl WakeListener {
    pub async fn connect_pool(pool: &sqlx::PgPool) -> Result<Self, Error> {
        let listener = PgListener::connect_with(pool).await?;
        Self::subscribe(listener).await
    }

    /// Use a separate connection to the already verified primary. Subscribe
    /// before sampling the window; after Reconnected, flush and resample.
    pub async fn connect(verified_primary_url: &str) -> Result<Self, Error> {
        let listener = PgListener::connect(verified_primary_url).await?;
        Self::subscribe(listener).await
    }

    async fn subscribe(mut listener: PgListener) -> Result<Self, Error> {
        listener
            .listen_all(["checklist_changes", "checklist_jobs"])
            .await?;
        Ok(Self(listener))
    }

    pub async fn next(&mut self) -> Result<Wake, Error> {
        match self.0.try_recv().await? {
            None => Ok(Wake::Reconnected),
            Some(notification) => match notification.channel() {
                "checklist_changes" => Ok(Wake::Changes),
                "checklist_jobs" => Ok(Wake::Jobs),
                _ => Err(Error::Conflict),
            },
        }
    }
}
