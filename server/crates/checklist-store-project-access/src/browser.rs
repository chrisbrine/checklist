mod rich;
pub use checklist_store_project_service::browser_protocol;
pub use rich::{BrowserBody, BrowserReadSpec, BrowserResponse};

use super::ProjectAccess;
use checklist_domain::{browser_write::BrowserAction, identity::BrowserCapability};
use checklist_store_core::{AuthError, Error};
use checklist_store_identity_access::browser::{BrowserRead, BrowserRequest, coverage};
pub use checklist_store_identity_service::activity::CursorKey;
use checklist_store_identity_service::activity::{Cursor, prepare_covered_bootstrap};
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Transaction};

async fn projects(
    db: &mut PgConnection,
    reader: &BrowserRead,
    owner_writes: bool,
) -> Result<Value, Error> {
    let ids: Vec<_> = reader
        .grants()
        .iter()
        .map(|grant| grant.project_id.as_str())
        .collect();
    let readable_tickets: Vec<_> = reader
        .grants()
        .iter()
        .filter(|grant| grant.capabilities.contains(&BrowserCapability::TicketsRead))
        .map(|grant| grant.project_id.as_str())
        .collect();
    let mut projects: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('id',id,'selector','p1_' || pg_catalog.encode(pg_catalog.convert_to(id,'UTF8'),'hex'),
                'name',left(name,256),'tickets_readable',id::text=ANY($2))
         FROM checklist.projects WHERE id::text=ANY($1) AND NOT archived ORDER BY name,id",
    )
    .bind(ids)
    .bind(readable_tickets)
    .fetch_all(db)
    .await?;
    for item in &mut projects {
        let capabilities = reader
            .grants()
            .iter()
            .find(|grant| item["id"].as_str() == Some(grant.project_id.as_str()))
            .map(|grant| grant.capabilities.as_slice())
            .unwrap_or_default();
        let actions: Vec<_> = BrowserAction::ALL
            .into_iter()
            .filter(|action| owner_writes && BrowserCapability::allows_write(capabilities, *action))
            .map(BrowserAction::method)
            .collect();
        item["writable_actions"] = json!(actions);
    }
    Ok(json!({"projects":projects}))
}

async fn ticket_content(
    db: &mut PgConnection,
    reader: &BrowserRead,
    project: &str,
) -> Result<(i64, i64, i64), Error> {
    reader.require(project, BrowserCapability::TicketsRead)?;
    Ok(sqlx::query_as(
        "SELECT COALESCE((SELECT seq FROM checklist.events WHERE project_id=$1 AND visibility='project'
                            AND entity_kind IN ('task','status','project') ORDER BY seq DESC LIMIT 1),0),
                event_window_epoch,extract(epoch from statement_timestamp())::bigint
         FROM checklist.installation WHERE singleton",
    )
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

pub enum BrowserProjection {
    Projects,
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
        let events_covered = bootstrap
            && reader
                .grants()
                .iter()
                .any(|grant| grant.capabilities.contains(&BrowserCapability::EventsRead));
        if events_covered {
            let coverage = coverage(reader, None, true)?;
            let mut snapshot = prepare_covered_bootstrap(self.primary, tx, &coverage, key).await?;
            let data = projects(snapshot.connection(), reader, owner_writes).await?;
            let cursor = snapshot.finish().await?;
            return Ok(json!({"data":data,"events_covered":true,"event_cursor":cursor}));
        }
        let data = projects(&mut tx, reader, owner_writes).await?;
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
        let offset = query
            .get("cursor")
            .map(|value| cursor.open(value))
            .transpose()?
            .unwrap_or(0);
        let mut tasks = tickets(&mut tx, &reader, &project, offset, limit + 1).await?;
        let more = tasks.len() > limit as usize;
        tasks.truncate(limit as usize);
        let next = more
            .then(|| cursor.seal_stable(offset + limit))
            .transpose()?;
        let previous = (offset != 0)
            .then(|| cursor.seal_stable((offset - limit).max(0)))
            .transpose()?;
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
