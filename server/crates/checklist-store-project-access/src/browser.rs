mod list;
mod rich;
pub use checklist_store_project_service::browser_protocol;
pub use rich::{BrowserBody, BrowserReadSpec, BrowserResponse};

use super::ProjectAccess;
use checklist_domain::identity::BrowserCapability;
use checklist_store_core::{AuthError, Error};
use checklist_store_identity_access::browser::{BrowserRead, BrowserRequest, coverage};
pub use checklist_store_identity_service::activity::CursorKey;
use checklist_store_identity_service::activity::{Cursor, prepare_covered_bootstrap};
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Transaction};

async fn ticket_content(
    db: &mut PgConnection,
    reader: &BrowserRead,
    project: &str,
) -> Result<(i64, i64, i64), Error> {
    reader.require(project, BrowserCapability::TicketsRead)?;
    Ok(sqlx::query_as(include_str!("browser/ticket_head.sql"))
        .bind(project)
        .fetch_one(db)
        .await?)
}

struct CompactCursor {
    backward: bool,
    order: i64,
}

impl CompactCursor {
    fn encode(backward: bool, order: i64) -> [u8; 9] {
        let mut bytes = [0u8; 9];
        bytes[0] = u8::from(backward);
        bytes[1..].copy_from_slice(&order.to_be_bytes());
        bytes
    }

    fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let [dir, rest @ ..] = bytes else {
            return Err(Error::CursorReset);
        };
        let backward = match dir {
            0 => false,
            1 => true,
            _ => return Err(Error::CursorReset),
        };
        let order = i64::from_be_bytes(rest.try_into().map_err(|_| Error::CursorReset)?);
        Ok(Self { backward, order })
    }
}

async fn tickets(
    db: &mut PgConnection,
    reader: &BrowserRead,
    project: &str,
    after: Option<&CompactCursor>,
    limit: i64,
) -> Result<Vec<(i64, Value)>, Error> {
    reader.require(project, BrowserCapability::TicketsRead)?;
    let (clause, dir, bound) = match after {
        None => ("", "", 0_i64),
        Some(cursor) if !cursor.backward => ("AND t.storage_order>$2", "", cursor.order),
        Some(cursor) => ("AND t.storage_order<$2", "DESC", cursor.order),
    };
    let sql = format!(
        "SELECT t.storage_order,jsonb_build_object('id',t.id,'project_id',t.project_id,
                 'key',left(t.key,128),'title',left(t.title,512),'status_name',left(s.name,128))
         FROM checklist.tickets t
         LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         WHERE t.project_id=$1 AND NOT t.archived AND NOT t.trashed AND NOT t.purged {clause}
         ORDER BY t.storage_order {dir} LIMIT $3"
    );
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(project)
        .bind(bound)
        .bind(limit)
        .fetch_all(db)
        .await?)
}

fn seal_compact(cursor: &Cursor<'_>, backward: bool, order: i64) -> Result<String, Error> {
    let bytes = CompactCursor::encode(backward, order);
    cursor.seal_stable_payload(&bytes)
}

struct CompactPage {
    tasks: Vec<Value>,
    more: bool,
    next: Option<String>,
    previous: Option<String>,
}

fn compact_window(
    mut rows: Vec<(i64, Value)>,
    limit: usize,
    page_cursor: Option<&CompactCursor>,
    cursor: &Cursor<'_>,
) -> Result<CompactPage, Error> {
    let backward = page_cursor.is_some_and(|c| c.backward);
    let extra = rows.len() > limit;
    rows.truncate(limit);
    if backward {
        rows.reverse();
    }
    let more = if backward { !rows.is_empty() } else { extra };
    let has_prev = if backward {
        extra && !rows.is_empty()
    } else {
        page_cursor.is_some() && !rows.is_empty()
    };
    let next = more
        .then(|| {
            rows.last()
                .map(|(order, _)| seal_compact(cursor, false, *order))
        })
        .flatten()
        .transpose()?;
    let previous = has_prev
        .then(|| {
            rows.first()
                .map(|(order, _)| seal_compact(cursor, true, *order))
        })
        .flatten()
        .transpose()?;
    let tasks = rows.into_iter().map(|(_, row)| row).collect();
    Ok(CompactPage {
        tasks,
        more,
        next,
        previous,
    })
}

/// The project list (with an optional continuation cursor) or the bootstrap
/// snapshot, whose first project page shares the covered event cursor.
pub enum BrowserProjection {
    Projects(Option<String>),
    Bootstrap,
}

impl ProjectAccess<'_> {
    pub async fn browser_read(
        &self,
        request: BrowserRequest,
        key: &CursorKey,
        projection: BrowserProjection,
        owner_writes: bool,
    ) -> Result<Value, AuthError> {
        let (tx, reader) = self
            .identity
            .browser_snapshot(&request.access, request.peer())
            .await?;
        self.read_snapshot(tx, &reader, key, projection, owner_writes)
            .await
    }

    pub async fn owner_web_read(
        &self,
        access: &str,
        key: &CursorKey,
        projection: BrowserProjection,
    ) -> Result<Value, AuthError> {
        let (tx, reader) = self.identity.owner_web_snapshot(access).await?;
        self.read_snapshot(tx, &reader, key, projection, true).await
    }

    async fn read_snapshot(
        &self,
        mut tx: Transaction<'static, Postgres>,
        reader: &BrowserRead,
        key: &CursorKey,
        projection: BrowserProjection,
        owner_writes: bool,
    ) -> Result<Value, AuthError> {
        let bootstrap = matches!(projection, BrowserProjection::Bootstrap);
        let cursor = match &projection {
            BrowserProjection::Projects(cursor) => cursor.as_deref(),
            BrowserProjection::Bootstrap => None,
        };
        let page = list::ListPage {
            key,
            binding: reader.binding(self.primary.identity()),
            cursor,
        };
        let events_covered = bootstrap
            && reader
                .grants()
                .iter()
                .any(|grant| grant.capabilities.contains(&BrowserCapability::EventsRead));
        if events_covered {
            let coverage = coverage(reader, None, true)?;
            let mut snapshot = prepare_covered_bootstrap(self.primary, tx, &coverage, key).await?;
            let data = list::projects(snapshot.connection(), reader, owner_writes, &page).await?;
            let cursor = snapshot.finish().await?;
            return Ok(json!({"data":data,"events_covered":true,"event_cursor":cursor}));
        }
        let data = list::projects(&mut tx, reader, owner_writes, &page).await?;
        tx.commit().await?;
        let body = if bootstrap {
            json!({"data":data,"events_covered":false,"event_cursor":null})
        } else {
            json!({"data":data})
        };
        Ok(body)
    }

    pub async fn browser_compact(
        &self,
        request: BrowserRequest,
        key: &CursorKey,
        selector: &str,
        query: &browser_protocol::ReadQuery,
        validator: Option<&str>,
    ) -> Result<BrowserResponse, AuthError> {
        let (mut tx, reader) = self
            .identity
            .browser_snapshot(&request.access, request.peer())
            .await?;
        let project =
            checklist_domain::browser_selector::decode(selector).ok_or(Error::InvalidInput)?;
        let (fence, window, now) = ticket_content(&mut tx, &reader, &project).await?;
        let limit = query.limit(50) as i64;
        let binding = reader.binding(self.primary.identity());
        let selector = json!([&project, limit, fence, window]);
        let bucket = now.div_euclid(3600);
        let cursor = Cursor::new(key, now, "browser-tickets-v1", &binding, &selector)?;
        let page_cursor = query
            .get("cursor")
            .map(|value| CompactCursor::decode(&cursor.open_payload(value)?))
            .transpose()?;
        let rows = tickets(&mut tx, &reader, &project, page_cursor.as_ref(), limit + 1).await?;
        let CompactPage {
            tasks,
            more,
            next,
            previous,
        } = compact_window(rows, limit as usize, page_cursor.as_ref(), &cursor)?;
        let body = json!({"data":{"tasks":tasks,"has_more":more,"next_cursor":next,"previous_cursor":previous}});
        let scoped = json!([binding, request.session]);
        let etag = rich::tag(
            &scoped,
            &json!(["compact_tickets", selector, query]),
            &body,
            bucket,
        )?;
        let not_modified = validator == Some(etag.as_str());
        tx.commit().await?;
        Ok(BrowserResponse {
            body: BrowserBody::Json(body),
            etag: Some(etag),
            not_modified,
        })
    }
}
