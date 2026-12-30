mod change;
mod resume;
mod scan;
use resume::scan_resume;
pub(super) use scan::PageScan;

use super::{
    ActivityRequest, AuthorizeActivity, Coverage, Cursor, CursorKey, EventPage, PAGE_BYTES,
    PAGE_ROWS, Start, Window,
};
use checklist_domain::identity::Digest;
use checklist_store_activity::StreamWakeScope;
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
    pub fn connection(&mut self) -> &mut PgConnection {
        &mut self.tx
    }
    pub fn validator_state(&self) -> (i64, i64, i64) {
        (self.epoch, self.head, self.now)
    }
    pub async fn commit(self) -> Result<(), Error> {
        self.tx.commit().await?;
        Ok(())
    }
    pub async fn finish(self) -> Result<String, Error> {
        let token = self.cursor.seal(self.head)?;
        self.tx.commit().await?;
        Ok(token)
    }
}
pub async fn prepare_activity_bootstrap<'key>(
    primary: &Primary,
    auth: &impl AuthorizeActivity,
    key: &'key CursorKey,
) -> Result<(Bootstrap<'key>, Coverage), Error> {
    let (tx, coverage) = activity_snapshot(primary, auth).await?;
    Ok((
        prepare_covered_bootstrap(primary, tx, &coverage, key).await?,
        coverage,
    ))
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
    Ok(Bootstrap {
        tx,
        cursor,
        epoch: window.epoch,
        head: window.head,
        now: window.now,
    })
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
    let watched = (!coverage.owner()).then(|| {
        coverage
            .project_ids()
            .into_iter()
            .map(str::to_owned)
            .collect()
    });
    let (resume, replaying) = match start {
        Start::Now => {
            let token = cursor.seal(window.head)?;
            tx.commit().await?;
            return Ok(EventPage {
                body: frame("ready", &token, "{}"),
                cursor: token,
                caught_up: true,
                authority: output_authority,
                wake_scope: StreamWakeScope {
                    epoch: window.epoch,
                    head: window.head,
                    position: window.head,
                    watched_projects: watched,
                    observed_batch: None,
                },
            });
        }
        Start::Resume(token) => (token, true),
        Start::Live(token) => (token, false),
    };
    let scanned = scan_resume(&mut tx, &coverage, &cursor, &window, resume, replaying).await?;
    tx.commit().await?;
    scanned.finish(
        &cursor,
        &window,
        replaying,
        resume,
        (output_authority, watched),
    )
}
pub async fn check_activity_output(
    primary: &Primary,
    auth: &impl AuthorizeActivity,
    key: &CursorKey,
    token: &str,
) -> Result<(), Error> {
    let (mut tx, coverage) = activity_snapshot(primary, auth).await?;
    let window = Window::read(&mut tx).await?;
    let cursor = Cursor::new(
        key,
        window.now,
        "stream",
        &coverage.binding(primary.identity()),
        &json!(window.epoch),
    )?;
    if !(window.floor..=window.head).contains(&cursor.open(token)?) {
        return Err(Error::CursorReset);
    }
    tx.commit().await?;
    Ok(())
}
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
    let projects = coverage.project_ids();
    let mut rows = sqlx::query_as::<_, Row>(EVENT_ROWS)
        .bind(after)
        .bind(head)
        .bind(PAGE_ROWS)
        .bind(&projects)
        .bind(coverage.owner())
        .bind(coverage.subject().issuer_id())
        .bind(coverage.subject().generation())
        .fetch(db);
    let mut scan = PageScan::new(after, false);
    let reserved_bytes = CONTROL_FRAME_BYTES * (1 + usize::from(replaying));
    while let Some(row) = rows.try_next().await? {
        scan.scanned += 1;
        let sequence = row.seq;
        scan.record_observed(row.project_id.as_deref());
        if row.visible && !scan.push_change(row, cursor, reserved_bytes)? {
            scan.truncated = true;
            break;
        }
        scan.position = sequence;
    }
    scan.complete_observation = !scan.truncated && scan.scanned < PAGE_ROWS;
    Ok(scan)
}

const EVENT_ROWS: &str = include_str!("stream_event_rows.sql");

fn frame(name: &str, cursor: &str, data: &str) -> String {
    format!("event: {name}\nid: {cursor}\ndata: {data}\n\n")
}
