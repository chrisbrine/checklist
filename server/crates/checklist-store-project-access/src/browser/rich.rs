use super::*;
use browser_protocol::{ReadKind, ReadPath, ReadQuery, dto::*};
use checklist_domain::{browser_selector, identity::Digest};
use checklist_store_core::DraftReadiness;
use checklist_store_projects::keys::{KeyKind, resolve_id};

mod agents;
mod pages;
mod projects;
mod requests;
mod tickets;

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
    kind: ReadKind,
    draft_readiness: DraftReadiness,
    project: Option<String>,
    object: Option<String>,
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
        let body = scope.read(&mut tx, key, &binding).await?;
        let etag = scope.validator(&mut tx, &binding, &body).await?;
        let not_modified = etag.is_some() && etag.as_deref() == spec.validator;
        tx.commit().await?;
        Ok(BrowserResponse {
            body,
            etag,
            not_modified,
        })
    }
}

pub(super) fn tag(
    binding: &Value,
    selector: &Value,
    value: &Value,
    bucket: i64,
) -> Result<String, Error> {
    let hash = Digest::canonical(&(
        "checklist-browser-read-v1",
        binding,
        selector,
        bucket,
        value,
    ))?;
    Ok(format!("\"{hash}\""))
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
        Ok(Self {
            kind: path.kind,
            draft_readiness,
            project,
            object,
            ids,
            media_ids,
            query,
        })
    }

    fn project(&self) -> Result<&str, Error> {
        self.project.as_deref().ok_or(Error::InvalidInput)
    }

    fn object(&self) -> Result<&str, Error> {
        self.object.as_deref().ok_or(Error::InvalidInput)
    }

    async fn validator(
        &self,
        db: &mut PgConnection,
        binding: &Value,
        body: &BrowserBody,
    ) -> Result<Option<String>, Error> {
        if !self.kind.cacheable(self.query) {
            return Ok(None);
        }
        let BrowserBody::Json(value) = body else {
            return Err(Error::Conflict);
        };
        let bucket = if self.kind.paged() {
            pages::bucket(db).await?
        } else {
            0
        };
        tag(binding, &self.selector(), value, bucket).map(Some)
    }

    fn selector(&self) -> Value {
        json!([self.kind, self.project, self.object, self.query])
    }

    async fn resolve_ticket(&mut self, db: &mut PgConnection, exact: bool) -> Result<(), Error> {
        let project = self.project()?;
        let selector = self.object()?;
        let id = if exact {
            selector.to_owned()
        } else {
            resolve_id(db, project, KeyKind::Task, "task_id", selector)
                .await
                .map_err(store_error)?
        };
        let visible: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.tickets
            WHERE project_id=$1 AND id=$2 AND NOT trashed AND NOT purged)",
        )
        .bind(project)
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
    ) -> Result<BrowserBody, Error> {
        use ReadKind::*;
        if matches!(
            self.kind,
            Ticket | Attempts | Review | Relations | Attachments | History
        ) {
            self.resolve_ticket(db, self.kind == History).await?;
        }
        if self.kind == Received
            && let Some(message) = self.query.get("message_id")
        {
            return agents::message(db, self, message)
                .await
                .map(BrowserBody::Text);
        }
        let value = if self.kind.paged() {
            pages::read(db, self, key, binding).await?
        } else {
            self.detail(db).await?
        };
        if json_bytes(&json!({"data":value}))? > self.kind.byte_limit(self.query) {
            return Err(Error::ResultTooLarge);
        }
        Ok(BrowserBody::Json(json!({"data":value})))
    }

    async fn detail(&self, db: &mut PgConnection) -> Result<Value, Error> {
        use ReadKind::*;
        match self.kind {
            Project | Policy | Taxonomy => projects::detail(db, self).await,
            Ticket => tickets::detail(db, self.project()?, self.object()?).await,
            Request => requests::detail(db, self).await,
            _ => Err(Error::InvalidInput),
        }
    }
}

fn store_error(fault: checklist_store_projects::Fault) -> Error {
    match fault {
        checklist_store_projects::Fault::Store(error) => error,
        checklist_store_projects::Fault::Rule("NOT_FOUND", _) => Error::NotFound,
        checklist_store_projects::Fault::Rule(_, _) => Error::InvalidInput,
    }
}

fn json_bytes(value: &Value) -> Result<usize, Error> {
    let mut count = ByteCount(0);
    serde_json::to_writer(&mut count, value).map_err(|_| Error::Conflict)?;
    Ok(count.0)
}

struct ByteCount(usize);

impl std::io::Write for ByteCount {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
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
    query: String,
    max_rows: usize,
) -> Result<Vec<Value>, Error> {
    let rows: Vec<Value> = sqlx::query_scalar(sqlx::AssertSqlSafe(query))
        .bind(ids)
        .fetch_all(db)
        .await?;
    if rows.len() > max_rows {
        return Err(Error::ResultTooLarge);
    }
    Ok(rows)
}
