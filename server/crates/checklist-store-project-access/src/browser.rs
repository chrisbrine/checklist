mod compact;
mod list;
pub(crate) mod rich;
pub use checklist_store_project_service::browser_protocol;
pub use rich::{BrowserBody, BrowserReadSpec, BrowserResponse};

use super::ProjectAccess;
use checklist_domain::identity::BrowserCapability;
use checklist_store_core::{AuthError, Error};
use checklist_store_identity_access::browser::{BrowserRead, BrowserRequest, coverage};
pub use checklist_store_identity_service::activity::CursorKey;
use checklist_store_identity_service::activity::prepare_covered_bootstrap;
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Transaction};

/// The active project list, archived project list (each with an optional
/// continuation cursor), or the bootstrap snapshot whose first active project
/// page shares the covered event cursor.
pub enum BrowserProjection {
    Projects(Option<String>),
    ArchivedProjects(Option<String>),
    Bootstrap,
}

fn not_modified_response(etag: String) -> BrowserResponse {
    BrowserResponse {
        body: BrowserBody::Json(Value::Null),
        etag: Some(etag),
        not_modified: true,
    }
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
            key,
            projection,
            owner_writes,
            session: &request.session,
            validator,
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
            key,
            projection,
            owner_writes: true,
            session: "owner_web",
            validator,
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
            && reader.grants().iter().any(|grant| {
                !grant.project_archived
                    && grant.capabilities.contains(&BrowserCapability::EventsRead)
            });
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
        let has_integrations = has_integrations(snapshot.connection(), reader).await?;
        let key_fp = options.key.fingerprint()?;
        let etag = rich::validator_tag(
            &scoped,
            &json!(["bootstrap", options.owner_writes]),
            &json!([&projects_state, true, epoch, head, has_integrations]),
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
        let data = list::projects(
            snapshot.connection(),
            reader,
            (options.owner_writes, false),
            &page,
        )
        .await?;
        let cursor = snapshot.finish().await?;
        Ok(BrowserResponse {
            body: BrowserBody::Json(
                json!({"data":data,"events_covered":true,"event_cursor":cursor,"has_integrations":has_integrations}),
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
        let (archived, cursor) = match &options.projection {
            BrowserProjection::Projects(cursor) => (false, cursor.as_deref()),
            BrowserProjection::ArchivedProjects(cursor) => (true, cursor.as_deref()),
            BrowserProjection::Bootstrap => (false, None),
        };
        let identity_binding = reader.binding(self.primary.identity());
        let scoped = json!([&identity_binding, options.session]);
        let selector = projects_selector(bootstrap, archived, options.owner_writes, cursor);
        let (has_int, state) = bootstrap_state(&mut tx, reader, bootstrap).await?;
        let tag_plain = rich::validator_tag(&scoped, &selector, &state, None)?;
        if cursor.is_none() && options.validator == Some(tag_plain.as_str()) {
            tx.commit().await?;
            return Ok(not_modified_response(tag_plain));
        }
        let page = list::ListPage {
            key: options.key,
            binding: identity_binding,
            cursor,
        };
        let data = list::projects(&mut tx, reader, (options.owner_writes, archived), &page).await?;
        let etag = projects_etag(
            &mut tx,
            options.key,
            (&scoped, &selector, &state),
            &data,
            tag_plain,
        )
        .await?;
        let not_modified = options.validator == Some(etag.as_str());
        tx.commit().await?;
        if not_modified {
            return Ok(not_modified_response(etag));
        }
        Ok(projects_response(bootstrap, has_int, data, etag))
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
        let options = compact::CompactReadOptions {
            session: &request.session,
            key,
            project: &project,
            query,
            validator,
        };
        let binding = reader.binding(self.primary.identity());
        let response = compact::read(&mut tx, &reader, binding, options).await?;
        tx.commit().await?;
        Ok(response)
    }
}

fn projects_selector(
    bootstrap: bool,
    archived: bool,
    owner_writes: bool,
    cursor: Option<&str>,
) -> Value {
    if bootstrap {
        json!(["bootstrap", owner_writes])
    } else if archived {
        json!(["archived_projects", owner_writes, cursor])
    } else {
        json!(["projects", owner_writes, cursor])
    }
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

async fn bootstrap_state(
    db: &mut PgConnection,
    reader: &BrowserRead,
    bootstrap: bool,
) -> Result<(bool, Value), Error> {
    if !bootstrap {
        return Ok((false, json!([reader.projects_state(), false])));
    }
    let has_int = has_integrations(db, reader).await?;
    Ok((has_int, json!([reader.projects_state(), false, has_int])))
}

async fn has_integrations(db: &mut PgConnection, reader: &BrowserRead) -> Result<bool, Error> {
    let ids: Vec<&str> = reader
        .grants()
        .iter()
        .filter(|g| !g.project_archived && g.capabilities.contains(&BrowserCapability::ProjectsRead))
        .map(|g| g.project_id.as_str())
        .collect();
    if ids.is_empty() {
        return Ok(false);
    }
    Ok(sqlx::query_scalar(include_str!("browser/has_integrations.sql"))
        .bind(&ids)
        .fetch_one(db)
        .await?)
}

fn projects_response(
    bootstrap: bool,
    has_integrations: bool,
    data: Value,
    etag: String,
) -> BrowserResponse {
    let body = if bootstrap {
        json!({"data":data,"events_covered":false,"event_cursor":null,"has_integrations":has_integrations})
    } else {
        json!({"data":data})
    };
    BrowserResponse {
        body: BrowserBody::Json(body),
        etag: Some(etag),
        not_modified: false,
    }
}
