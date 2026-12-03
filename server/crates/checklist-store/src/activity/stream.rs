use super::{ActivityRequest, AuthorizeActivity, Cursor, CursorKey, PAGE_BYTES, PAGE_ROWS, Window};
use crate::{Error, Store, base::Lane};
use checklist_domain::identity::Digest;
use futures_util::TryStreamExt;
use serde_json::{Value, json};
use sqlx::PgConnection;

const CONTROL_FRAME_BYTES: usize = 100;

pub enum Start<'a> {
    Now,
    Resume(&'a str),
    Live(&'a str),
}

pub struct EventPage {
    /// Complete SSE frames with independently resumable boundaries.
    pub body: String,
    pub cursor: String,
    pub caught_up: bool,
    pub authority: Digest,
}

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

impl Store {
    /// The supplied projection runs in the same primary snapshot as the
    /// event head. It must perform only bounded reads under the given coverage.
    pub async fn activity_bootstrap<T, F>(
        &self,
        auth: &impl AuthorizeActivity,
        key: &CursorKey,
        projection: F,
    ) -> Result<(String, T), Error>
    where
        F: for<'db> AsyncFnOnce(&'db mut PgConnection, &'db super::Coverage) -> Result<T, Error>,
    {
        let (mut tx, installation) = self.begin(Lane::Snapshot).await?;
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
        let window = Window::read(&mut tx).await?;
        let authority = coverage.binding(self.identity());
        let cursor = Cursor::new(key, window.now, "stream", &authority, &json!(window.epoch))?;
        let value = projection(&mut tx, &coverage).await?;
        let token = cursor.seal(window.head)?;
        tx.commit().await?;
        Ok((token, value))
    }

    pub async fn activity_events(
        &self,
        auth: &impl AuthorizeActivity,
        key: &CursorKey,
        start: Start<'_>,
    ) -> Result<EventPage, Error> {
        let (mut tx, installation) = self.begin(Lane::Snapshot).await?;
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
        let window = Window::read(&mut tx).await?;
        let authority = coverage.binding(self.identity());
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
        // The first LIMIT bounds the global scan, including withheld rows.
        // Never read payloads, even when checking message/delivery visibility.
        let projects: Vec<&str> = coverage.projects.iter().map(|p| p.0.as_str()).collect();
        let mut rows = sqlx::query_as::<_, Row>(
            "WITH page AS MATERIALIZED (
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
             FROM page p ORDER BY p.seq",
        )
        .bind(after).bind(window.head).bind(PAGE_ROWS).bind(&projects)
        .bind(coverage.owner()).bind(coverage.subject.issuer_id()).bind(coverage.subject.generation)
        .fetch(&mut *tx);

        let mut scanned = 0;
        let mut position = after;
        let mut last_sent = after;
        let mut token = None;
        let mut body = String::new();
        let mut truncated = false;
        // Reserve room for a checkpoint and, during replay, a frontier marker.
        let reserved_bytes = CONTROL_FRAME_BYTES * (1 + usize::from(replaying));
        while let Some(row) = rows.try_next().await? {
            scanned += 1;
            if row.visible {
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
                if body.len() + wire.len() + reserved_bytes > PAGE_BYTES {
                    truncated = true;
                    break;
                }
                body.reserve_exact(wire.len());
                body.push_str(&wire);
                last_sent = row.seq;
                token = Some(sealed);
            }
            position = row.seq;
        }
        drop(rows);
        tx.commit().await?;
        if scanned < PAGE_ROWS && !truncated {
            position = window.head;
        }
        if position > last_sent {
            let sealed = cursor.seal(position)?;
            let wire = frame("checkpoint", &sealed, "{}");
            body.reserve_exact(wire.len());
            body.push_str(&wire);
            token = Some(sealed);
        }
        let caught_up = position == window.head;
        if replaying && caught_up {
            let sealed = match token {
                Some(sealed) => sealed,
                None => cursor.seal(position)?,
            };
            let wire = frame("ready", &sealed, "{}");
            body.reserve_exact(wire.len());
            body.push_str(&wire);
            token = Some(sealed);
        }
        // Keep the same boundary token when there is no frame.
        let token = token.unwrap_or_else(|| resume.to_owned());
        Ok(EventPage {
            body,
            cursor: token,
            caught_up,
            authority: output_authority,
        })
    }

    /// Check a prepared output boundary in a fresh primary snapshot.
    pub async fn check_activity_output(
        &self,
        auth: &impl AuthorizeActivity,
        key: &CursorKey,
        token: &str,
    ) -> Result<(), Error> {
        let (mut tx, installation) = self.begin(Lane::Snapshot).await?;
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
        let window = Window::read(&mut tx).await?;
        let authority = coverage.binding(self.identity());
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
        &self,
        auth: &impl AuthorizeActivity,
        expected: Digest,
    ) -> Result<(), Error> {
        let (mut tx, installation) = self.begin(Lane::Snapshot).await?;
        let coverage = auth
            .authorize(&mut tx, ActivityRequest { method: "events", project: None })
            .await?;
        coverage.check_subject(installation.authority_epoch)?;
        if Digest::canonical(&coverage.binding(self.identity()))? != expected {
            return Err(Error::Unauthorized);
        }
        tx.commit().await?;
        Ok(())
    }
}

fn frame(name: &str, cursor: &str, data: &str) -> String {
    format!("event: {name}\nid: {cursor}\ndata: {data}\n\n")
}
