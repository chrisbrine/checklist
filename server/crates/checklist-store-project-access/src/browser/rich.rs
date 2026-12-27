use super::*;
use browser_protocol::{ReadKind, ReadPath, ReadQuery, dto::*};
use checklist_domain::{browser_selector, identity::Digest};
use checklist_store_core::DraftReadiness;
use checklist_store_media_browser::json_bytes;
use checklist_store_projects::keys::{KeyKind, resolve_id};

mod agents;
mod dispatch;
mod fence_families;
mod page_fence;
mod pages;
mod projects;
mod requests;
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
            dispatch::require_project_caps(reader, project, capability, path.kind)?;
        }
        let ids = reader
            .grants()
            .iter()
            .filter(|grant| {
                grant.capabilities.contains(&capability)
                    && match project.as_deref() {
                        Some(id) => id == grant.project_id,
                        None => !grant.project_archived || path.kind == ReadKind::NeedsYou,
                    }
            })
            .map(|grant| grant.project_id.as_str())
            .collect();
        let media_ids = reader
            .grants()
            .iter()
            .filter(|grant| {
                !grant.project_archived
                    && grant.capabilities.contains(&BrowserCapability::MediaRead)
            })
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

    fn needs_you_projects(&self) -> Vec<&'a str> {
        self.ids
            .iter()
            .copied()
            .filter(|id| {
                self.reader
                    .require(id, BrowserCapability::NeedsYouRead)
                    .is_ok()
            })
            .collect()
    }

    fn can_read_project_cap(&self, cap: BrowserCapability) -> bool {
        self.project
            .as_deref()
            .is_some_and(|p| self.reader.require(p, cap).is_ok())
    }

    fn reader_rights<'b>(
        &self,
        needs_you: &'b [&'b str],
    ) -> checklist_store_ticket_browser::ReaderRights<'b> {
        checklist_store_ticket_browser::ReaderRights {
            is_owner: self.reader.is_owner(),
            can_read_agents: self.can_read_project_cap(BrowserCapability::AgentsRead),
            can_read_needs_you: self.can_read_project_cap(BrowserCapability::NeedsYouRead),
            needs_you_projects: needs_you,
        }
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
                .map_err(dispatch::store_error)?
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

    async fn resolve_scoped_object(&mut self, db: &mut PgConnection) -> Result<(), Error> {
        if dispatch::needs_ticket_resolution(self.kind) {
            return self.resolve_ticket(db, false).await;
        }
        if self.kind == ReadKind::History && self.query.has("triage_id") {
            return validator::require_triage(db, self.project()?, self.object()?).await;
        }
        if self.kind == ReadKind::History {
            return self.resolve_ticket(db, true).await;
        }
        Ok(())
    }

    async fn read(
        &mut self,
        db: &mut PgConnection,
        key: &CursorKey,
        binding: &Value,
        validator: Option<&str>,
    ) -> Result<BrowserResponse, Error> {
        self.resolve_scoped_object(db).await?;
        if let Some(response) = dispatch::read_external(self, db, key, binding, validator).await? {
            return Ok(response);
        }
        if let Some(response) = self.prepare_received(db).await? {
            return Ok(response);
        }
        if self.kind == ReadKind::Triages
            && validator.is_some()
            && let Some(triage) = self.object.as_deref()
        {
            validator::require_triage(db, self.project()?, triage).await?;
        }
        if self.kind.paged() {
            return pages::read(db, self, key, binding, validator).await;
        }
        validator::read_detail(db, self, binding, validator).await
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
