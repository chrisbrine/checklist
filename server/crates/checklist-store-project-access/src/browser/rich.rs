use super::*;
use browser_protocol::{ReadKind, ReadPath, ReadQuery, dto::*};
use checklist_domain::{browser_selector, identity::Digest};
use checklist_store_core::DraftReadiness;
use checklist_store_media_browser::json_bytes;
use checklist_store_projects::keys::{KeyKind, resolve_id};

mod agents;
mod page_fence;
mod pages;
mod projects;
mod requests;
mod tickets;
mod validator;

pub(super) use validator::{match_paged_tag, validator_tag};

pub enum BrowserBody {
    Json(Value),
    Text(String),
}

pub struct BrowserResponse {
    pub body: BrowserBody,
    pub etag: Option<String>,
    pub not_modified: bool,
}

pub struct BrowserReadSpec<'a> {
    pub path: ReadPath<'a>,
    pub query: &'a ReadQuery,
    pub capability: BrowserCapability,
    pub validator: Option<&'a str>,
    pub draft_readiness: DraftReadiness,
}

struct Scope<'a> {
    reader: &'a BrowserRead,
    kind: ReadKind,
    draft_readiness: DraftReadiness,
    project: Option<String>,
    object: Option<String>,
    item: Option<String>,
    ids: Vec<&'a str>,
    media_ids: Vec<&'a str>,
    query: &'a ReadQuery,
}

impl ProjectAccess<'_> {
    pub async fn browser_rich(
        &self,
        request: BrowserRequest,
        key: &CursorKey,
        spec: BrowserReadSpec<'_>,
    ) -> Result<BrowserResponse, AuthError> {
        let (tx, reader) = self
            .identity
            .browser_snapshot(&request.access, request.peer())
            .await?;
        self.rich_snapshot(tx, &reader, key, spec, &request.session)
            .await
    }

    pub async fn owner_web_rich(
        &self,
        access: &str,
        key: &CursorKey,
        spec: BrowserReadSpec<'_>,
    ) -> Result<BrowserResponse, AuthError> {
        let (tx, reader) = self.identity.owner_web_snapshot(access).await?;
        self.rich_snapshot(tx, &reader, key, spec, "owner_web")
            .await
    }

    async fn rich_snapshot(
        &self,
        mut tx: Transaction<'static, Postgres>,
        reader: &BrowserRead,
        key: &CursorKey,
        spec: BrowserReadSpec<'_>,
        session: &str,
    ) -> Result<BrowserResponse, AuthError> {
        let mut scope = Scope::new(reader, &spec)?;
        let binding = json!([reader.binding(self.primary.identity()), session]);
        let response = scope.read(&mut tx, key, &binding, spec.validator).await?;
        tx.commit().await?;
        Ok(response)
    }
}

impl<'a> Scope<'a> {
    fn new(reader: &'a BrowserRead, spec: &BrowserReadSpec<'a>) -> Result<Self, Error> {
        let BrowserReadSpec {
            path,
            query,
            capability,
            draft_readiness,
            ..
        } = *spec;
        let project = path
            .project
            .or_else(|| query.get("project_id"))
            .map(|id| browser_selector::decode(id).ok_or(Error::InvalidInput))
            .transpose()?;
        if let Some(project) = &project {
            reader.require(project, BrowserCapability::ProjectsRead)?;
            reader.require(project, capability)?;
        }
        let ids = reader
            .grants()
            .iter()
            .filter(|grant| {
                grant.capabilities.contains(&capability)
                    && project.as_ref().is_none_or(|id| *id == grant.project_id)
            })
            .map(|grant| grant.project_id.as_str())
            .collect();
        let media_ids = reader
            .grants()
            .iter()
            .filter(|grant| grant.capabilities.contains(&BrowserCapability::MediaRead))
            .map(|grant| grant.project_id.as_str())
            .collect();
        let object = path.object.and_then(browser_protocol::path_id).or_else(|| {
            query
                .get("task_id")
                .or_else(|| query.get("triage_id"))
                .map(str::to_owned)
        });
        let item = path.item.and_then(browser_protocol::path_id);
        Ok(Self {
            reader,
            kind: path.kind,
            draft_readiness,
            project,
            object,
            item,
            ids,
            media_ids,
            query,
        })
    }

    fn project_grant(
        &self,
    ) -> Result<&checklist_store_identity_access::browser::BrowserProjectGrant, Error> {
        let project = self.project()?;
        self.reader
            .grants()
            .iter()
            .find(|grant| grant.project_id == project)
            .ok_or(Error::NotFound)
    }

    fn project(&self) -> Result<&str, Error> {
        self.project.as_deref().ok_or(Error::InvalidInput)
    }

    fn object(&self) -> Result<&str, Error> {
        self.object.as_deref().ok_or(Error::InvalidInput)
    }

    fn selector(&self) -> Value {
        json!([self.kind, self.project, self.object, self.item, self.query])
    }

    async fn resolve_ticket_id(
        &mut self,
        db: &mut PgConnection,
        exact: bool,
    ) -> Result<String, Error> {
        let project = self.project()?;
        let selector = self.object()?;
        let id = if exact {
            selector.to_owned()
        } else {
            resolve_id(db, project, KeyKind::Task, "task_id", selector)
                .await
                .map_err(store_error)?
        };
        Ok(id)
    }

    async fn resolve_ticket(&mut self, db: &mut PgConnection, exact: bool) -> Result<(), Error> {
        let id = self.resolve_ticket_id(db, exact).await?;
        let visible: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.tickets
            WHERE project_id=$1 AND id=$2 AND NOT trashed AND NOT purged)",
        )
        .bind(self.project()?)
        .bind(&id)
        .fetch_one(db)
        .await?;
        if !visible {
            return Err(Error::NotFound);
        }
        self.object = Some(id);
        Ok(())
    }

    async fn read(
        &mut self,
        db: &mut PgConnection,
        key: &CursorKey,
        binding: &Value,
        validator: Option<&str>,
    ) -> Result<BrowserResponse, Error> {
        use ReadKind::*;
        if checklist_store_media_browser::is_media_kind(self.kind) {
            return self.read_media(db, key, binding, validator).await;
        }
        if matches!(
            self.kind,
            Attempts | Review | Relations | Attachments | History
        ) {
            self.resolve_ticket(db, self.kind == History).await?;
        }
        if let Some(response) = self.prepare_received(db).await? {
            return Ok(response);
        }
        let triage = (self.kind == Triages && validator.is_some())
            .then_some(self.object.as_deref())
            .flatten();
        if let Some(triage) = triage {
            validator::require_triage(db, self.project()?, triage).await?;
        }
        if self.kind.paged() {
            return pages::read(db, self, key, binding, validator).await;
        }
        validator::read_detail(db, self, binding, validator).await
    }

    async fn read_media(
        &self, db: &mut PgConnection, key: &CursorKey, binding: &Value, validator: Option<&str>,
    ) -> Result<BrowserResponse, Error> {
        let project = self.project()?;
        let can_read_tickets = self.reader.require(project, BrowserCapability::TicketsRead).is_ok();
        let scope = checklist_store_media_browser::MediaScope {
            kind: self.kind, project, round: self.object.as_deref(), item: self.item.as_deref(),
            query: self.query, can_read_tickets, draft_readiness: self.draft_readiness,
        };
        let r = checklist_store_media_browser::read(db, &scope, key, binding, validator).await?;
        Ok(BrowserResponse { body: BrowserBody::Json(r.body), etag: r.etag, not_modified: r.not_modified })
    }

    async fn prepare_received(
        &self,
        db: &mut PgConnection,
    ) -> Result<Option<BrowserResponse>, Error> {
        if self.kind != ReadKind::Received {
            return Ok(None);
        }
        if let Some(message) = self.query.get("message_id") {
            return Ok(Some(BrowserResponse {
                body: BrowserBody::Text(agents::message(db, self, message).await?),
                etag: None,
                not_modified: false,
            }));
        }
        agents::require_session(db, self).await?;
        Ok(None)
    }

    fn wrap_detail(&self, value: Value, etag: Option<String>) -> Result<BrowserResponse, Error> {
        let wrapped = json!({"data":value});
        if json_bytes(&wrapped)? > self.kind.byte_limit(self.query) {
            return Err(Error::ResultTooLarge);
        }
        Ok(BrowserResponse {
            body: BrowserBody::Json(wrapped),
            etag,
            not_modified: false,
        })
    }
}

fn store_error(fault: checklist_store_projects::Fault) -> Error {
    match fault {
        checklist_store_projects::Fault::Store(error) => error,
        checklist_store_projects::Fault::Rule("NOT_FOUND", _) => Error::NotFound,
        checklist_store_projects::Fault::Rule(_, _) => Error::InvalidInput,
    }
}

macro_rules! typed {
    ($ty:ty, $value:expr) => {{
        let value: $ty = serde_json::from_value($value).map_err(|_| Error::Conflict)?;
        serde_json::to_value(value).map_err(|_| Error::Conflict)
    }};
}
use typed;

macro_rules! detail {
    ($ty:ty, $value:expr) => {{
        let item = typed!($ty, $value)?;
        Ok(json!({"schema_version":1,"item":item}))
    }};
}
use detail;
use pages::keyed_batch;

async fn facet_rows(
    db: &mut PgConnection,
    ids: &[&str],
    query: &'static str,
    max_rows: usize,
) -> Result<Vec<Value>, Error> {
    let rows: Vec<Value> = sqlx::query_scalar(query)
        .bind(ids)
        .bind((max_rows + 1) as i64)
        .fetch_all(db)
        .await?;
    if rows.len() > max_rows {
        return Err(Error::ResultTooLarge);
    }
    Ok(rows)
}
