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
) -> Result<(i64, i64, i64, i64, i64), Error> {
    reader.require(project, BrowserCapability::TicketsRead)?;
    Ok(sqlx::query_as(include_str!("browser/ticket_head.sql"))
        .bind(project)
        .fetch_one(db)
        .await?)
}

async fn tickets(
    db: &mut PgConnection,
    reader: &BrowserRead,
    project: &str,
    after: i64,
    limit: i64,
) -> Result<Vec<Value>, Error> {
    reader.require(project, BrowserCapability::TicketsRead)?;
    Ok(sqlx::query_scalar(
        "SELECT jsonb_build_object('id',t.id,'project_id',t.project_id,'key',left(t.key,128),
                 'title',left(t.title,512),'status_name',left(s.name,128))
         FROM checklist.tickets t
         LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         WHERE t.project_id=$1 AND NOT t.archived AND NOT t.trashed AND NOT t.purged
         ORDER BY t.storage_order OFFSET $2 LIMIT $3",
    )
    .bind(project)
    .bind(after)
    .bind(limit)
    .fetch_all(db)
    .await?)
}

/// The project list (with an optional continuation cursor) or the bootstrap
/// snapshot, whose first project page shares the covered event cursor.
pub enum BrowserProjection {
    Projects(Option<String>),
    Bootstrap,
}

fn not_modified_response(etag: String) -> BrowserResponse {
    BrowserResponse { body: BrowserBody::Json(Value::Null), etag: Some(etag), not_modified: true }
}

struct ReadListOptions<'a> {
    key: &'a CursorKey,
    projection: BrowserProjection,
    owner_writes: bool,
    session: &'a str,
    validator: Option<&'a str>,
}

impl ProjectAccess<'_> {
    pub async fn browser_read(
        &self,
        request: BrowserRequest,
        key: &CursorKey,
        projection: BrowserProjection,
        owner_writes: bool,
        validator: Option<&str>,
    ) -> Result<BrowserResponse, AuthError> {
        let (tx, reader) = self
            .identity
            .browser_snapshot(&request.access, request.peer())
            .await?;
        let options = ReadListOptions {
            key, projection, owner_writes, session: &request.session, validator,
        };
        self.read_snapshot(tx, &reader, options).await
    }

    pub async fn owner_web_read(
        &self,
        access: &str,
        key: &CursorKey,
        projection: BrowserProjection,
        validator: Option<&str>,
    ) -> Result<BrowserResponse, AuthError> {
        let (tx, reader) = self.identity.owner_web_snapshot(access).await?;
        let options = ReadListOptions {
            key, projection, owner_writes: true, session: "owner_web", validator,
        };
        self.read_snapshot(tx, &reader, options).await
    }

    async fn read_snapshot(
        &self,
        tx: Transaction<'static, Postgres>,
        reader: &BrowserRead,
        options: ReadListOptions<'_>,
    ) -> Result<BrowserResponse, AuthError> {
        let bootstrap = matches!(options.projection, BrowserProjection::Bootstrap);
        let events_covered = bootstrap
            && reader
                .grants()
                .iter()
                .any(|grant| grant.capabilities.contains(&BrowserCapability::EventsRead));
        if events_covered {
            return self.read_covered_bootstrap(tx, reader, options).await;
        }
        self.read_projects_page(tx, reader, options, bootstrap)
            .await
    }

    async fn read_covered_bootstrap(
        &self,
        tx: Transaction<'static, Postgres>,
        reader: &BrowserRead,
        options: ReadListOptions<'_>,
    ) -> Result<BrowserResponse, AuthError> {
        let identity_binding = reader.binding(self.primary.identity());
        let scoped = json!([&identity_binding, options.session]);
        let projects_state = reader.projects_state();
        let coverage = coverage(reader, None, true)?;
        let mut snapshot =
            prepare_covered_bootstrap(self.primary, tx, &coverage, options.key).await?;
        let (epoch, head, now) = snapshot.validator_state();
        let key_fp = options.key.fingerprint()?;
        let etag = rich::validator_tag(
            &scoped,
            &json!(["bootstrap", options.owner_writes]),
            &json!([&projects_state, true, epoch, head]),
            Some((now.div_euclid(3600), &key_fp)),
        )?;
        if options.validator == Some(etag.as_str()) {
            snapshot.commit().await?;
            return Ok(not_modified_response(etag));
        }
        let page = list::ListPage {
            key: options.key,
            binding: identity_binding,
            cursor: None,
        };
        let data =
            list::projects(snapshot.connection(), reader, options.owner_writes, &page).await?;
        let cursor = snapshot.finish().await?;
        Ok(BrowserResponse {
            body: BrowserBody::Json(
                json!({"data":data,"events_covered":true,"event_cursor":cursor}),
            ),
            etag: Some(etag),
            not_modified: false,
        })
    }

    async fn read_projects_page(
        &self,
        mut tx: Transaction<'static, Postgres>,
        reader: &BrowserRead,
        options: ReadListOptions<'_>,
        bootstrap: bool,
    ) -> Result<BrowserResponse, AuthError> {
        let cursor = match &options.projection {
            BrowserProjection::Projects(cursor) => cursor.as_deref(),
            BrowserProjection::Bootstrap => None,
        };
        let identity_binding = reader.binding(self.primary.identity());
        let scoped = json!([&identity_binding, options.session]);
        let selector = projects_selector(bootstrap, options.owner_writes, cursor);
        let state = json!([reader.projects_state(), false]);
        let tag_plain = rich::validator_tag(&scoped, &selector, &state, None)?;
        if cursor.is_none() && options.validator == Some(tag_plain.as_str()) {
            tx.commit().await?;
            return Ok(not_modified_response(tag_plain));
        }
        let page = list::ListPage { key: options.key, binding: identity_binding, cursor };
        let data = list::projects(&mut tx, reader, options.owner_writes, &page).await?;
        let etag =
            projects_etag(&mut tx, options.key, (&scoped, &selector, &state), &data, tag_plain)
                .await?;
        let not_modified = options.validator == Some(etag.as_str());
        tx.commit().await?;
        if not_modified {
            return Ok(not_modified_response(etag));
        }
        Ok(projects_response(bootstrap, data, etag))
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
        let options = CompactReadOptions { session: &request.session, key, project: &project, query, validator };
        let response = self.read_compact_tickets(&mut tx, &reader, options).await?;
        tx.commit().await?;
        Ok(response)
    }

    async fn read_compact_tickets(
        &self,
        tx: &mut PgConnection,
        reader: &BrowserRead,
        options: CompactReadOptions<'_>,
    ) -> Result<BrowserResponse, Error> {
        let (fence, validator_seq, event_count, window, now) =
            ticket_content(tx, reader, options.project).await?;
        let limit = options.query.limit(50) as i64;
        let binding = reader.binding(self.primary.identity());
        let sel = json!([options.project, limit, fence, window]);
        let cursor = Cursor::new(options.key, now, "browser-tickets-v1", &binding, &sel)?;
        let offset = options.query.get("cursor").map(|v| cursor.open(v)).transpose()?.unwrap_or(0);
        let (tag_plain, tag_bucketed) = compact_tags(
            &json!([binding, options.session]),
            &json!(["compact_tickets", &sel, options.query]),
            &json!([validator_seq, event_count, window]),
            now.div_euclid(3600),
            options.key,
        )?;
        if let Some(matched) = rich::match_paged_tag(options.validator, offset == 0, &tag_plain, &tag_bucketed) {
            return Ok(not_modified_response(matched.to_owned()));
        }
        let tasks = tickets(tx, reader, options.project, offset, limit + 1).await?;
        compact_page_response(&cursor, tasks, offset, limit, tag_plain, tag_bucketed)
    }
}

struct CompactReadOptions<'a> {
    session: &'a str,
    key: &'a CursorKey,
    project: &'a str,
    query: &'a browser_protocol::ReadQuery,
    validator: Option<&'a str>,
}

fn compact_tags(
    scoped: &Value,
    key_selector: &Value,
    state: &Value,
    bucket: i64,
    key: &CursorKey,
) -> Result<(String, String), Error> {
    let key_fp = key.fingerprint()?;
    Ok((
        rich::validator_tag(scoped, key_selector, state, None)?,
        rich::validator_tag(scoped, key_selector, state, Some((bucket, &key_fp)))?,
    ))
}

fn projects_selector(bootstrap: bool, owner_writes: bool, cursor: Option<&str>) -> Value {
    if bootstrap { json!(["bootstrap", owner_writes]) } else { json!(["projects", owner_writes, cursor]) }
}

async fn projects_etag(
    tx: &mut PgConnection,
    key: &CursorKey,
    (scoped, selector, state): (&Value, &Value, &Value),
    data: &Value,
    tag_plain: String,
) -> Result<String, Error> {
    if data["has_more"] != true {
        return Ok(tag_plain);
    }
    let now: i64 = sqlx::query_scalar("SELECT extract(epoch from statement_timestamp())::bigint")
        .fetch_one(tx)
        .await?;
    let key_fp = key.fingerprint()?;
    rich::validator_tag(scoped, selector, state, Some((now.div_euclid(3600), &key_fp)))
}

fn projects_response(bootstrap: bool, data: Value, etag: String) -> BrowserResponse {
    let body = if bootstrap {
        json!({"data":data,"events_covered":false,"event_cursor":null})
    } else {
        json!({"data":data})
    };
    BrowserResponse { body: BrowserBody::Json(body), etag: Some(etag), not_modified: false }
}

fn compact_page_response(
    cursor: &Cursor<'_>,
    mut tasks: Vec<Value>,
    offset: i64,
    limit: i64,
    tag_plain: String,
    tag_bucketed: String,
) -> Result<BrowserResponse, Error> {
    let more = tasks.len() > limit as usize;
    tasks.truncate(limit as usize);
    let next = more.then(|| cursor.seal_stable(offset + limit)).transpose()?;
    let previous = (offset != 0).then(|| cursor.seal_stable((offset - limit).max(0))).transpose()?;
    let etag = if more || previous.is_some() { tag_bucketed } else { tag_plain };
    let body = json!({"data":{"tasks":tasks,"has_more":more,"next_cursor":next,"previous_cursor":previous}});
    Ok(BrowserResponse { body: BrowserBody::Json(body), etag: Some(etag), not_modified: false })
}
