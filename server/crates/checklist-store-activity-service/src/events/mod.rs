//! Transactional event allocation, bounded catch-up and durable-window wakes.

mod retention;

pub use retention::{
    EventMonth, RetirementApproval, prepare_event_window, prepare_historical_month,
    retire_event_month,
};

use checklist_store_core::Error;
use sqlx::postgres::PgListener;
#[cfg(feature = "difftest-fixture")]
use {
    checklist_store_admission::{Access, Authorize, Caller, Scope, check_caller},
    checklist_store_core::{Identity, Lane, Primary},
    ring::digest::{Context, SHA256},
    sqlx::PgConnection,
    time::{Duration, OffsetDateTime},
};

#[cfg(feature = "difftest-fixture")]
const PAGE_ROWS: usize = 200;
#[cfg(feature = "difftest-fixture")]
const PAGE_BYTES: usize = 256 * 1024;

pub use checklist_store_events::EventDraft;

#[derive(Debug)]
#[cfg(feature = "difftest-fixture")]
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
#[cfg(feature = "difftest-fixture")]
pub struct Position {
    pub identity: Identity,
    pub authority_epoch: i64,
    window_epoch: i64,
    pub sequence: i64,
    pub issued_at: OffsetDateTime,
    scope_binding: [u8; 32],
}

#[derive(Debug)]
#[cfg(feature = "difftest-fixture")]
pub struct Page {
    pub changes: Vec<Change>,
    pub next: Position,
    pub caught_up: bool,
}

#[cfg(feature = "difftest-fixture")]
struct Window {
    floor: i64,
    head: i64,
    epoch: i64,
    now: OffsetDateTime,
}

#[cfg(feature = "difftest-fixture")]
async fn window(db: &mut PgConnection) -> Result<Window, Error> {
    let row = sqlx::query!(
        r#"SELECT event_floor AS "floor!", event_head AS "head!", event_window_epoch AS "epoch!",
                  statement_timestamp() AS "now!"
           FROM checklist.installation"#
    )
    .fetch_one(db)
    .await?;
    Ok(Window {
        floor: row.floor,
        head: row.head,
        epoch: row.epoch,
        now: row.now,
    })
}

/// Capture bootstrap projections and their watermark together. Taking a
/// share of the event-clock row pins commit order during this short read.
/// The projection callback must only perform bounded, nonlocking reads.
#[cfg(feature = "difftest-fixture")]
pub async fn bootstrap_events<T, F>(
    primary: &Primary,
    caller: Caller<'_>,
    scope: Scope<'_>,
    policy: &impl Authorize,
    project: F,
) -> Result<(Position, T), Error>
where
    F: for<'db> AsyncFnOnce(&'db mut PgConnection) -> Result<T, Error>,
{
    let (mut tx, installation) = primary.begin(Lane::Snapshot).await?;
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
            identity: primary.identity(),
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
#[cfg(feature = "difftest-fixture")]
pub async fn read_events(
    primary: &Primary,
    caller: Caller<'_>,
    scope: Scope<'_>,
    position: Position,
    policy: &impl Authorize,
    mut visible: impl FnMut(&Change) -> bool,
) -> Result<Page, Error> {
    // Keep window validation and event rows in the same snapshot. A
    // concurrent deletion can otherwise commit between the two reads.
    let (mut tx, installation) = primary.begin(Lane::Snapshot).await?;
    check_caller(&mut tx, installation.authority_epoch, caller, scope).await?;
    policy
        .authorize(&mut tx, caller, scope, Access::Events)
        .await?;
    let current = window(&mut tx).await?;
    if position.identity != primary.identity()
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
    let (changes, sequence) = project_page(rows, position.sequence, current.head, &mut visible)?;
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

#[cfg(feature = "difftest-fixture")]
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Wake {
    Changes,
    Jobs,
    Reconnected,
    BrowserAuthority,
}

pub struct WakeListener(PgListener);

impl WakeListener {
    pub async fn connect_pool(pool: &sqlx::PgPool) -> Result<Self, Error> {
        let listener = PgListener::connect_with(pool).await?;
        Self::subscribe(listener).await
    }

    pub async fn connect_browser_pool(pool: &sqlx::PgPool) -> Result<Self, Error> {
        let mut listener = PgListener::connect_with(pool).await?;
        listener.listen("checklist_browser_authority").await?;
        Ok(Self(listener))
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
                "checklist_browser_authority" => Ok(Wake::BrowserAuthority),
                _ => Err(Error::Conflict),
            },
        }
    }
}

#[cfg(feature = "difftest-fixture")]
fn project_page(
    rows: Vec<Change>,
    initial_sequence: i64,
    head: i64,
    visible: &mut impl FnMut(&Change) -> bool,
) -> Result<(Vec<Change>, i64), Error> {
    let filled = rows.len() == PAGE_ROWS;
    let mut bytes = 0;
    let mut sequence = initial_sequence;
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
        sequence = head;
    }
    Ok((changes, sequence))
}
