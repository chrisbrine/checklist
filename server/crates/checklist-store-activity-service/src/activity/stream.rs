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
}

/// Holds the prepared primary snapshot while the façade runs its projection.
pub struct Bootstrap<'key> {
    tx: Transaction<'static, Postgres>,
    cursor: Cursor<'key>,
    head: i64,
}
impl Bootstrap<'_> {
    pub fn connection(&mut self) -> &mut PgConnection {
        &mut self.tx
    }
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
    let (mut tx, coverage) = activity_snapshot(primary, auth).await?;
    let window = Window::read(&mut tx).await?;
    let authority = coverage.binding(primary.identity());
    let cursor = Cursor::new(key, window.now, "stream", &authority, &json!(window.epoch))?;
    Ok((
        Bootstrap {
            tx,
            cursor,
            head: window.head,
        },
        coverage,
    ))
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
    let after = cursor.open(resume)?;
    if !(window.floor..=window.head).contains(&after) {
        return Err(Error::CursorReset);
    }
    let scanned = scan_events(&mut tx, &coverage, &cursor, after, window.head, replaying).await?;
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
    let mut scan = PageScan {
        scanned: 0,
        position: after,
        last_sent: after,
        token: None,
        body: String::new(),
        truncated: false,
    };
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

struct PageScan {
    scanned: i64,
    position: i64,
    last_sent: i64,
    token: Option<String>,
    body: String,
    truncated: bool,
}

impl PageScan {
    fn push_change(
        &mut self,
        row: Row,
        cursor: &Cursor<'_>,
        reserved_bytes: usize,
    ) -> Result<bool, Error> {
        let data = json!({
            "event_id": row.id, "project_id": row.project_id, "entity_id": row.entity_id,
            "entity_kind": row.entity_kind, "revision": row.entity_revision,
            "kind": row.kind, "occurred_at": row.occurred_at
        });
        let sealed = cursor.seal(row.seq)?;
        let wire = frame("change", &sealed, &data.to_string());
        if wire.len() + reserved_bytes > PAGE_BYTES {
            return Err(Error::CursorReset);
        }
        if self.body.len() + wire.len() + reserved_bytes > PAGE_BYTES {
            return Ok(false);
        }
        self.body.reserve_exact(wire.len());
        self.body.push_str(&wire);
        self.last_sent = row.seq;
        self.token = Some(sealed);
        Ok(true)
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
        if self.position > self.last_sent {
            let sealed = cursor.seal(self.position)?;
            let wire = frame("checkpoint", &sealed, "{}");
            self.body.reserve_exact(wire.len());
            self.body.push_str(&wire);
            self.token = Some(sealed);
        }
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

const EVENT_ROWS: &str = "WITH page AS MATERIALIZED (
                SELECT seq,id,project_id,entity_id,entity_kind,entity_revision,kind,occurred_at,
                       visibility,visibility_key
                FROM checklist.events WHERE seq>$1 AND seq<=$2 ORDER BY seq LIMIT $3
             )
             SELECT p.seq, p.id::text, p.project_id::text, p.entity_id::text,
                    CASE WHEN octet_length(p.entity_kind)<=128 THEN p.entity_kind END AS entity_kind,
                    p.entity_revision::bigint,
                    CASE WHEN octet_length(p.kind)<=128 THEN p.kind ELSE 'project_invalidated' END AS kind,
                    to_jsonb(p.occurred_at) AS occurred_at,
                    COALESCE(
                    CASE WHEN p.project_id IS NULL THEN $5 AND p.visibility IN ('owner','installation')
                         WHEN NOT (p.project_id::text=ANY($4::text[])) THEN false
                         WHEN p.visibility='owner' THEN $5
                         WHEN p.visibility='session' THEN $5 OR p.visibility_key=$6
                         WHEN p.visibility='conversation' THEN $5 OR EXISTS (
                            SELECT FROM checklist.conversation_participants c
                            WHERE c.project_id=p.project_id AND c.conversation_id=p.visibility_key
                              AND c.session_id=$6 AND c.generation=$7)
                         WHEN p.visibility='project' THEN $5 OR CASE
                            WHEN p.entity_kind='conversation' THEN EXISTS (
                                SELECT FROM checklist.conversation_participants c
                                WHERE c.project_id=p.project_id AND c.conversation_id=p.entity_id
                                  AND c.session_id=$6 AND c.generation=$7)
                            WHEN p.entity_kind IN ('message','delivery') THEN EXISTS (
                                SELECT FROM checklist.messages m
                                WHERE m.project_id=p.project_id
                                  AND m.id=CASE WHEN p.entity_kind='message' THEN p.entity_id
                                      ELSE (SELECT d.message_id FROM checklist.deliveries d
                                        WHERE d.project_id=p.project_id AND d.id=p.entity_id) END
                                  AND (m.conversation_id IS NULL OR EXISTS (
                                     SELECT FROM checklist.conversation_participants c
                                     WHERE c.project_id=m.project_id AND c.conversation_id=m.conversation_id
                                       AND c.session_id=$6 AND c.generation=$7)))
                            ELSE true END
                         ELSE false END,false) AS visible
             FROM page p ORDER BY p.seq";

fn frame(name: &str, cursor: &str, data: &str) -> String {
    format!("event: {name}\nid: {cursor}\ndata: {data}\n\n")
}
