mod change;
mod resume;
use resume::scan_resume;

use super::{
    ActivityRequest, AuthorizeActivity, Coverage, Cursor, CursorKey, EventPage, PAGE_BYTES,
    PAGE_ROWS, Start, Window,
};
use checklist_domain::identity::Digest;
use checklist_store_core::{Error, Lane, Primary};
use futures_util::TryStreamExt;
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Transaction};

const CONTROL_FRAME_BYTES: usize = 100;

#[derive(sqlx::FromRow)]
struct Row {
    seq: i64,
    visible: bool,
    id: String,
    project_id: Option<String>,
    entity_id: Option<String>,
    entity_kind: Option<String>,
    entity_revision: Option<i64>,
    kind: String,
    occurred_at: Value,
    delivery: Option<Value>,
}

/// Holds the prepared primary snapshot while the façade runs its projection.
pub struct Bootstrap<'key> {
    tx: Transaction<'static, Postgres>,
    cursor: Cursor<'key>,
    epoch: i64,
    head: i64,
    now: i64,
}
impl Bootstrap<'_> {
    pub fn connection(&mut self) -> &mut PgConnection { &mut self.tx }
    pub fn validator_state(&self) -> (i64, i64, i64) { (self.epoch, self.head, self.now) }
    pub async fn commit(self) -> Result<(), Error> { self.tx.commit().await?; Ok(()) }
    pub async fn finish(self) -> Result<String, Error> {
        let token = self.cursor.seal(self.head)?;
        self.tx.commit().await?;
        Ok(token)
    }
}
/// Construct the cursor before handing the still-open snapshot to the projection.
pub async fn prepare_activity_bootstrap<'key>(
    primary: &Primary,
    auth: &impl AuthorizeActivity,
    key: &'key CursorKey,
) -> Result<(Bootstrap<'key>, Coverage), Error> {
    let (tx, coverage) = activity_snapshot(primary, auth).await?;
    let bootstrap = prepare_covered_bootstrap(primary, tx, &coverage, key).await?;
    Ok((bootstrap, coverage))
}

pub async fn prepare_covered_bootstrap<'key>(
    primary: &Primary,
    mut tx: Transaction<'static, Postgres>,
    coverage: &Coverage,
    key: &'key CursorKey,
) -> Result<Bootstrap<'key>, Error> {
    let window = Window::read(&mut tx).await?;
    let authority = coverage.binding(primary.identity());
    let cursor = Cursor::new(key, window.now, "stream", &authority, &json!(window.epoch))?;
    Ok(Bootstrap { tx, cursor, epoch: window.epoch, head: window.head, now: window.now })
}

pub async fn activity_events(
    primary: &Primary,
    auth: &impl AuthorizeActivity,
    key: &CursorKey,
    start: Start<'_>,
) -> Result<EventPage, Error> {
    let (mut tx, coverage) = activity_snapshot(primary, auth).await?;
    let window = Window::read(&mut tx).await?;
    let authority = coverage.binding(primary.identity());
    let cursor = Cursor::new(key, window.now, "stream", &authority, &json!(window.epoch))?;
    let output_authority = Digest::canonical(&authority)?;
    let (resume, replaying) = match start {
        Start::Now => {
            let token = cursor.seal(window.head)?;
            tx.commit().await?;
            return Ok(EventPage {
                body: frame("ready", &token, "{}"),
                cursor: token,
                caught_up: true,
                authority: output_authority,
            });
        }
        Start::Resume(token) => (token, true),
        Start::Live(token) => (token, false),
    };
    let scanned = scan_resume(&mut tx, &coverage, &cursor, &window, resume, replaying).await?;
    tx.commit().await?;
    scanned.finish(&cursor, window.head, replaying, resume, output_authority)
}

/// Check a prepared output boundary in a fresh primary snapshot.
pub async fn check_activity_output(
    primary: &Primary,
    auth: &impl AuthorizeActivity,
    key: &CursorKey,
    token: &str,
) -> Result<(), Error> {
    let (mut tx, coverage) = activity_snapshot(primary, auth).await?;
    let window = Window::read(&mut tx).await?;
    let authority = coverage.binding(primary.identity());
    let cursor = Cursor::new(key, window.now, "stream", &authority, &json!(window.epoch))?;
    if !(window.floor..=window.head).contains(&cursor.open(token)?) {
        return Err(Error::CursorReset);
    }
    tx.commit().await?;
    Ok(())
}

/// Revalidate the scope of bytes already buffered by HTTP or TLS. The
/// body checks the cursor window separately so authorized resets can write.
pub async fn check_activity_transport(
    primary: &Primary,
    auth: &impl AuthorizeActivity,
    expected: Digest,
) -> Result<(), Error> {
    let (tx, coverage) = activity_snapshot(primary, auth).await?;
    if Digest::canonical(&coverage.binding(primary.identity()))? != expected {
        return Err(Error::Unauthorized);
    }
    tx.commit().await?;
    Ok(())
}

async fn activity_snapshot(
    primary: &Primary,
    auth: &impl AuthorizeActivity,
) -> Result<(Transaction<'static, Postgres>, Coverage), Error> {
    let (mut tx, installation) = primary.begin(Lane::Snapshot).await?;
    let coverage = auth
        .authorize(
            &mut tx,
            ActivityRequest {
                method: "events",
                project: None,
            },
        )
        .await?;
    coverage.check_subject(installation.authority_epoch)?;
    Ok((tx, coverage))
}

async fn scan_events(
    db: &mut PgConnection,
    coverage: &Coverage,
    cursor: &Cursor<'_>,
    after: i64,
    head: i64,
    replaying: bool,
) -> Result<PageScan, Error> {
    // The first LIMIT bounds the global scan, including withheld rows.
    // Never read payloads, even when checking message/delivery visibility.
    let projects = coverage.project_ids();
    let mut rows = sqlx::query_as::<_, Row>(EVENT_ROWS)
        .bind(after)
        .bind(head)
        .bind(PAGE_ROWS)
        .bind(&projects)
        .bind(coverage.owner())
        .bind(coverage.subject.issuer_id())
        .bind(coverage.subject.generation())
        .fetch(db);
    let mut scan = PageScan::new(after, false);
    // Reserve room for a checkpoint and, during replay, a frontier marker.
    let reserved_bytes = CONTROL_FRAME_BYTES * (1 + usize::from(replaying));
    while let Some(row) = rows.try_next().await? {
        scan.scanned += 1;
        let sequence = row.seq;
        if row.visible && !scan.push_change(row, cursor, reserved_bytes)? {
            scan.truncated = true;
            break;
        }
        scan.position = sequence;
    }
    Ok(scan)
}

#[derive(Default)]
pub(super) struct PageScan {
    browser: bool,
    scanned: i64,
    position: i64,
    last_sent: i64,
    token: Option<String>,
    body: String,
    truncated: bool,
}

impl PageScan {
    pub(super) fn new(after: i64, browser: bool) -> Self {
        Self {
            browser,
            position: after,
            last_sent: after,
            ..Self::default()
        }
    }

    pub(super) fn mark_truncated(&mut self, position: i64) {
        self.truncated = true;
        if position > self.position {
            self.position = position;
        }
    }

    pub(super) fn browser_change(
        &mut self,
        change: super::browser::BrowserChange<'_>,
        cursor: &Cursor<'_>,
    ) -> Result<bool, Error> {
        self.scanned += 1;
        let first = change.projections.first().ok_or(Error::Conflict)?;
        let mut data = json!({"project_id": change.project, "projection": first});
        if change.projections.len() > 1 {
            data["projections"] = json!(change.projections);
        }
        if let Some((id, rev)) = change.ticket {
            data["tickets"] = super::browser::ticket_delta_json(id, rev);
        }
        if !self.push_frame(change.sequence, cursor, &data, change.reserved_bytes)? {
            self.truncated = true;
            return Ok(false);
        }
        self.position = change.sequence;
        Ok(true)
    }

    fn push_change(
        &mut self,
        row: Row,
        cursor: &Cursor<'_>,
        reserved_bytes: usize,
    ) -> Result<bool, Error> {
        let mut data = json!({
            "event_id": row.id, "project_id": row.project_id, "entity_id": row.entity_id,
            "entity_kind": row.entity_kind, "revision": row.entity_revision,
            "kind": row.kind, "occurred_at": row.occurred_at
        });
        if let Some(address) = row.delivery {
            data["delivery"] = address;
        }
        self.push_frame(row.seq, cursor, &data, reserved_bytes)
    }

    fn push_frame(
        &mut self,
        sequence: i64,
        cursor: &Cursor<'_>,
        data: &Value,
        reserved_bytes: usize,
    ) -> Result<bool, Error> {
        let sealed = cursor.seal(sequence)?;
        let wire = change::change_frame(&sealed, data, self.browser)?;
        if wire.len() + reserved_bytes > PAGE_BYTES {
            return Err(Error::CursorReset);
        }
        if self.body.len() + wire.len() + reserved_bytes > PAGE_BYTES {
            return Ok(false);
        }
        self.body.reserve_exact(wire.len());
        self.body.push_str(&wire);
        self.last_sent = sequence;
        self.token = Some(sealed);
        Ok(true)
    }

    fn checkpoint(&mut self, cursor: &Cursor<'_>) -> Result<(), Error> {
        if self.position <= self.last_sent {
            return Ok(());
        }
        let sealed = cursor.seal(self.position)?;
        if !self.browser {
            self.body.push_str(&frame("checkpoint", &sealed, "{}"));
        }
        self.token = Some(sealed);
        Ok(())
    }

    fn finish(
        mut self,
        cursor: &Cursor<'_>,
        head: i64,
        replaying: bool,
        resume: &str,
        authority: Digest,
    ) -> Result<EventPage, Error> {
        if self.scanned < PAGE_ROWS && !self.truncated {
            self.position = head;
        }
        self.checkpoint(cursor)?;
        let caught_up = self.position == head;
        if replaying && caught_up {
            let sealed = match self.token {
                Some(sealed) => sealed,
                None => cursor.seal(self.position)?,
            };
            let wire = frame("ready", &sealed, "{}");
            self.body.reserve_exact(wire.len());
            self.body.push_str(&wire);
            self.token = Some(sealed);
        }
        // Keep the same boundary token when there is no frame.
        let token = self.token.unwrap_or_else(|| resume.to_owned());
        Ok(EventPage {
            body: self.body,
            cursor: token,
            caught_up,
            authority,
        })
    }
}

const EVENT_ROWS: &str = include_str!("stream_event_rows.sql");

fn frame(name: &str, cursor: &str, data: &str) -> String {
    format!("event: {name}\nid: {cursor}\ndata: {data}\n\n")
}
