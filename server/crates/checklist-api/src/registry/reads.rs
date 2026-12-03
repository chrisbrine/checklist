use super::{Registry, bearer, no_store};
use axum::{
    Router,
    body::{Body, Bytes},
    extract::{Path, Query, Request, State},
    http::{HeaderValue, StatusCode, header},
    response::Response,
    routing::{get, post},
};
use checklist_store::{
    Error,
    activity::HistoryQuery,
    communication::InboxBudget,
    identity::{ActivityAuthority, CommunicationProjection, CommunicationRead},
    projects::{Read, ReadError},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::OwnedSemaphorePermit;

pub(super) const SESSION_LIST: &str = "/v1/projects/{project_id}/sessions";
pub(super) const POLICY_PREVIEW: &str = "/v1/commands/policy_preview";

pub(super) fn router(registry: Registry) -> Router {
    let mut router = Router::new()
        .route("/v1/service", get(service))
        .route("/v1/workspace/bootstrap", get(bootstrap))
        .route("/v1/orchestrator", get(orchestrator))
        .route(crate::triages::LIST_PATH, get(triages))
        .route(crate::communication::DELIVERIES, get(deliveries))
        .route(crate::communication::REQUEST, get(human_request))
        .route("/v1/backups/{backup_id}", get(backup_receipt))
        .route(crate::activity::HEALTH_PATH, get(health))
        .route("/v1/queries/{name}", get(query))
        .route("/v1/commands/review_prepare", post(review_prepare))
        .route(POLICY_PREVIEW, post(policy_preview))
        .route(SESSION_LIST, get(session_list));
    for (path, method, selector) in [
        (
            "/v1/projects/{project_id}/tickets/{task_id}/context",
            "task_context",
            "task_id",
        ),
        (
            crate::review::REVIEW_CONTEXT,
            "review_context",
            "review_request_id",
        ),
        (
            "/v1/projects/{project_id}/review-requests/{review_request_id}",
            "review_request_get",
            "review_request_id",
        ),
        (crate::review::BATCH_GET, "batch_get", "batch_id"),
    ] {
        router = router.route(
            path,
            get(
                move |State(registry): State<Registry>,
                      Path((project, value)): Path<(String, String)>,
                      Query(query): Query<Vec<(String, String)>>,
                      request: Request| {
                    workflow(
                        registry,
                        request,
                        method,
                        project,
                        Some((selector, value)),
                        query,
                    )
                },
            ),
        );
    }
    router
        .route(
            crate::review::BATCH_LIST,
            get(
                |State(registry): State<Registry>,
                 Path(project): Path<String>,
                 Query(query): Query<Vec<(String, String)>>,
                 request: Request| {
                    workflow(registry, request, "batch_list", project, None, query)
                },
            ),
        )
        .with_state(registry)
}

async fn workflow(
    registry: Registry,
    request: Request,
    method: &'static str,
    project: String,
    selector: Option<(&'static str, String)>,
    query: Vec<(String, String)>,
) -> Response {
    let (parts, _) = request.into_parts();
    let result = async {
        let mut fields = query_arguments(query)?;
        if fields
            .get("project_id")
            .is_some_and(|value| value != &project)
        {
            return Err(Error::InvalidInput.into());
        }
        if let Some((field, value)) = selector {
            if fields.get(field).is_some_and(|other| other != &value) {
                return Err(Error::InvalidInput.into());
            }
            fields[field] = json!(value);
        }
        registry
            .0
            .config
            .identity
            .workflow_read(bearer(&parts.headers)?, Some(&project), method, &fields)
            .await
    }
    .await;
    match result {
        Ok(data) => registry.json(&parts.extensions, &json!({"data":data}), StatusCode::OK),
        Err(error) => registry.refused_read(&parts.extensions, error),
    }
}

async fn session_list(
    State(registry): State<Registry>,
    Path(project): Path<String>,
    Query(query): Query<Vec<(String, String)>>,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let result = async {
        let mut fields = query_arguments(query)?;
        if fields.get("project_id").is_some() {
            return Err(Error::InvalidInput.into());
        }
        fields["project_id"] = json!(project);
        registry.read_named(bearer(&parts.headers)?, "session_list", &fields).await
    }.await;
    match result {
        Ok(data) => registry.json(&parts.extensions, &json!({"data":data}), StatusCode::OK),
        Err(error) => registry.refused_read(&parts.extensions, error),
    }
}

async fn policy_preview(State(registry): State<Registry>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let result = async {
        if parts.uri.query().is_some()
            || super::single(&parts.headers, "content-type")?
                .and_then(|value| value.split(';').next())
                .map(str::trim) != Some("application/json")
        {
            return Err(Error::InvalidInput.into());
        }
        let access = bearer(&parts.headers)?;
        let bytes = axum::body::to_bytes(body, 256 * 1024).await
            .map_err(|_| ReadError::Rule("PAYLOAD_TOO_LARGE", json!({})))?;
        let crate::identity::StrictJson(args) = serde_json::from_slice(&bytes)
            .map_err(|_| Error::InvalidInput)?;
        registry.read_named(access, "policy_preview", &args).await
    }.await;
    match result {
        Ok(data) => registry.json(&parts.extensions, &json!({"data":data}), StatusCode::OK),
        Err(error) => registry.refused_read(&parts.extensions, error),
    }
}

async fn review_prepare(State(registry): State<Registry>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let result = async {
        if parts.uri.query().is_some() {
            return Err(Error::InvalidInput.into());
        }
        let access = bearer(&parts.headers)?;
        let body = axum::body::to_bytes(body, 256 * 1024)
            .await
            .map_err(|_| Error::InvalidInput)?;
        let args = crate::review::decode_command_args(&body)?;
        registry
            .0
            .config
            .identity
            .workflow_read(access, args["project_id"].as_str(), "review_prepare", &args)
            .await
    }
    .await;
    match result {
        Ok(data) => registry.json(&parts.extensions, &json!({"data":data}), StatusCode::OK),
        Err(error) => registry.refused_read(&parts.extensions, error),
    }
}

pub(super) fn stream_router(registry: Registry) -> Router {
    Router::new()
        .route(crate::activity::EVENTS_PATH, get(events))
        .route(crate::activity::HISTORY_PATH, get(history))
        .route(crate::communication::PROJECT_INBOX, get(project_inbox))
        .route(crate::communication::ALL_PROJECTS_INBOX, get(all_inbox))
        .with_state(registry)
}

async fn service(State(registry): State<Registry>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    if parts.uri.query().is_some() {
        return registry.reject(&parts.extensions, Error::InvalidInput.into());
    }
    match registry.service_info().await {
        Ok(data) => registry.json(&parts.extensions, &json!({"data":data}), StatusCode::OK),
        Err(error) => registry.reject(&parts.extensions, error.into()),
    }
}

async fn orchestrator(State(registry): State<Registry>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    let ext = &parts.extensions;
    let headers = &parts.headers;
    let result = async {
        if parts.uri.query().is_some() {
            return Err(Error::InvalidInput.into());
        }
        registry
            .0
            .config
            .identity
            .orchestrator_projection(bearer(headers)?)
            .await
    }
    .await;
    match result {
        Ok(view) => registry.view(ext, headers, view),
        Err(error) => registry.reject(ext, error),
    }
}

async fn bootstrap(State(registry): State<Registry>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    let result = async {
        if parts.uri.query().is_some() {
            return Err(Error::InvalidInput.into());
        }
        let auth =
            ActivityAuthority::new(registry.0.config.identity.clone(), bearer(&parts.headers)?)?;
        let (cursor, data) = registry
            .0
            .config
            .store
            .workspace_bootstrap(&auth, &registry.0.cursor)
            .await?;
        Ok(json!({"data":data,"event_cursor":cursor}))
    }
    .await;
    match result {
        Ok(data) => registry.json(&parts.extensions, &data, StatusCode::OK),
        Err(error) => registry.reject(&parts.extensions, error),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Resume {
    cursor: Option<String>,
}

async fn events(
    State(registry): State<Registry>,
    Query(query): Query<Resume>,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let mut response = match bearer(&parts.headers)
        .and_then(|access| ActivityAuthority::new(registry.0.config.identity.clone(), access))
    {
        Ok(authority) => {
            registry
                .0
                .events
                .response(authority, &parts.headers, query.cursor.as_deref())
                .await
        }
        Err(error) => registry.reject(&parts.extensions, error),
    };
    if response.status() == StatusCode::FORBIDDEN {
        *response.status_mut() = StatusCode::UNAUTHORIZED;
    }
    no_store(&mut response);
    response
}

async fn history(
    State(registry): State<Registry>,
    Path(project): Path<String>,
    Query(input): Query<crate::activity::HistoryInput>,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let ext = &parts.extensions;
    let result = async {
        let auth =
            ActivityAuthority::new(registry.0.config.identity.clone(), bearer(&parts.headers)?)?;
        let subject = input.subject()?;
        crate::activity::history_response(
            &registry.0.config.store,
            &auth,
            &registry.0.cursor,
            HistoryQuery {
                project: &project,
                subject,
                after: input.cursor.as_deref(),
                limit: input.limit,
            },
            |charge| (registry.0.reserve)(ext, charge),
        )
        .await
    }
    .await;
    result.unwrap_or_else(|error| registry.refused_read(ext, error))
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct TriageQuery {
    #[serde(skip_serializing_if = "Option::is_none")]
    triage_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    include_archived: Option<bool>,
}

async fn triages(
    State(registry): State<Registry>,
    Path(project): Path<String>,
    Query(args): Query<TriageQuery>,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let result = async {
        let access = bearer(&parts.headers)?;
        registry
            .0
            .config
            .identity
            .read_project_resource(access, Read::Triages(&project), &json!(args))
            .await
    }
    .await;
    match result {
        Ok(view) => registry.view(&parts.extensions, &parts.headers, view),
        Err(error) => registry.refused_read(&parts.extensions, error),
    }
}

async fn health(
    State(registry): State<Registry>,
    Path((project, task)): Path<(String, String)>,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let result = async {
        if parts.uri.query().is_some() {
            return Err(Error::InvalidInput.into());
        }
        let auth =
            ActivityAuthority::new(registry.0.config.identity.clone(), bearer(&parts.headers)?)?;
        checklist_store::activity::health_get(
            &registry.0.config.store,
            &auth,
            &checklist_store::production::Health,
            &project,
            &task,
        )
        .await
    }
    .await;
    match result {
        Ok(view) => registry.view(&parts.extensions, &parts.headers, view),
        Err(error) => registry.refused_read(&parts.extensions, error),
    }
}

async fn backup_receipt(
    State(registry): State<Registry>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let result = async {
        if parts.uri.query().is_some() {
            return Err(Error::InvalidInput.into());
        }
        crate::backup_records::receipt(&registry.0.backups, bearer(&parts.headers)?, &id).await
    }
    .await;
    match result {
        Ok(data) => registry.json(&parts.extensions, &json!({"data":data}), StatusCode::OK),
        Err(error) => registry.reject(&parts.extensions, error),
    }
}

async fn project_inbox(
    State(registry): State<Registry>,
    Path(project): Path<String>,
    request: Request,
) -> Response {
    communication(registry, request, CommunicationRead::Inbox(Some(&project))).await
}

async fn all_inbox(State(registry): State<Registry>, request: Request) -> Response {
    communication(registry, request, CommunicationRead::Inbox(None)).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeliveryQuery {
    task_id: Option<String>,
    triage_id: Option<String>,
}

async fn deliveries(
    State(registry): State<Registry>,
    Path((project, message)): Path<(String, String)>,
    Query(query): Query<DeliveryQuery>,
    request: Request,
) -> Response {
    communication(
        registry,
        request,
        CommunicationRead::Deliveries {
            project: &project,
            message: &message,
            task: query.task_id.as_deref(),
            triage: query.triage_id.as_deref(),
        },
    )
    .await
}

async fn human_request(
    State(registry): State<Registry>,
    Path((project, id)): Path<(String, String)>,
    request: Request,
) -> Response {
    communication(
        registry,
        request,
        CommunicationRead::Request {
            project: &project,
            request: &id,
        },
    )
    .await
}

async fn communication(
    registry: Registry,
    request: Request,
    query: CommunicationRead<'_>,
) -> Response {
    let (parts, _) = request.into_parts();
    let ext = &parts.extensions;
    let result = async {
        if matches!(
            &query,
            CommunicationRead::Inbox(_) | CommunicationRead::Request { .. }
        ) && parts.uri.query().is_some()
        {
            return Err(Error::InvalidInput.into());
        }
        registry
            .0
            .config
            .identity
            .communication_read_bounded(
                bearer(&parts.headers)?,
                query,
                Some(InboxBudget {
                    bytes: super::BOUNDED_RAW_BYTES - r#"{"data":}"#.len(),
                    include_text_copy: false,
                }),
            )
            .await
    }
    .await;
    match result {
        Ok(CommunicationProjection::View(view)) => registry.view(ext, &parts.headers, view),
        Ok(CommunicationProjection::Json(data)) => {
            registry.json(ext, &json!({"data":data}), StatusCode::OK)
        }
        Ok(CommunicationProjection::Raw(data)) => {
            let length = data.get().len() + 9;
            raw_response(&registry, ext, length, "application/json", || {
                format!("{{\"data\":{}}}", data.get()).into_bytes()
            })
        }
        Err(error) => registry.refused_read(ext, error),
    }
}

struct HeldBytes(
    Vec<u8>,
    #[allow(dead_code, reason = "charges the reserved response until its last byte is dropped")]
    OwnedSemaphorePermit,
);

impl AsRef<[u8]> for HeldBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

fn raw_response(
    registry: &Registry,
    ext: &axum::http::Extensions,
    length: usize,
    content_type: &'static str,
    encode: impl FnOnce() -> Vec<u8>,
) -> Response {
    let Some(permit) = (registry.0.reserve)(ext, length) else {
        return registry.fail(
            ext,
            StatusCode::TOO_MANY_REQUESTS,
            "PROJECTION_BUSY",
            json!({}),
        );
    };
    held_response(encode(), permit, content_type)
}

fn held_response(
    bytes: Vec<u8>,
    permit: OwnedSemaphorePermit,
    content_type: &'static str,
) -> Response {
    let mut response = Response::new(Body::from(Bytes::from_owner(HeldBytes(bytes, permit))));
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    no_store(&mut response);
    response
}

async fn query(
    State(registry): State<Registry>,
    Path(method): Path<String>,
    Query(raw): Query<Vec<(String, String)>>,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let result = async {
        let args = query_arguments(raw)?;
        if matches!(method.as_str(), "policy_preview" | "session_list") {
            return Err(Error::NotFound.into());
        }
        registry
            .read_named(bearer(&parts.headers)?, &method, &args)
            .await
    }
    .await;
    match result {
        Ok(data) => registry.json(&parts.extensions, &json!({"data":data}), StatusCode::OK),
        Err(error) => registry.refused_read(&parts.extensions, error),
    }
}

fn query_arguments(query: Vec<(String, String)>) -> Result<Value, Error> {
    let mut fields = serde_json::Map::new();
    for (key, raw) in query {
        let value = match key.as_str() {
            "limit" | "revision" => json!(raw.parse::<i64>().map_err(|_| Error::InvalidInput)?),
            "archived" | "include_archived" => {
                json!(raw.parse::<bool>().map_err(|_| Error::InvalidInput)?)
            }
            _ => json!(raw),
        };
        if fields.insert(key, value).is_some() {
            return Err(Error::InvalidInput);
        }
    }
    Ok(Value::Object(fields))
}

impl Registry {
    pub(super) async fn read_named(
        &self,
        access: &str,
        method: &str,
        args: &Value,
    ) -> Result<Value, ReadError> {
        let project = args["project_id"].as_str();
        let scoped = || project.ok_or(Error::InvalidInput);
        if method == "storage_status" {
            return Ok(self.0.backups.storage_status(access).await?);
        }
        if matches!(method, "policy_preview" | "session_list") {
            let allowed: &[&str] = if method == "policy_preview" {
                &["project_id", "policy", "mode"]
            } else {
                &["project_id", "task_id"]
            };
            if args.as_object().is_none_or(|fields| fields.keys().any(|field| !allowed.contains(&field.as_str())))
                || !checklist_domain::identity::identifier_valid(scoped()?)
            {
                return Err(Error::InvalidInput.into());
            }
            let identity = &self.0.config.identity;
            return if method == "policy_preview" {
                identity.policy_preview(access, scoped()?, args).await
            } else {
                identity.session_list(access, scoped()?, args).await
            };
        }
        if let Some(method) = [
            "task_context",
            "review_context",
            "review_prepare",
            "review_request_get",
            "batch_list",
            "batch_get",
            "review_batch_inputs",
        ]
        .into_iter()
        .find(|name| *name == method)
        {
            return self
                .0
                .config
                .identity
                .workflow_read(access, project, method, args)
                .await;
        }
        if method == "project_settings_get" {
            return Ok(checklist_store::owner_settings_slice::read(
                &self.0.config.identity,
                access,
                scoped()?,
            )
            .await?
            .projection());
        }
        if let Some(method) = checklist_store::media_authoring::METHODS
            .iter()
            .find(|m| m.read() && m.name() == method)
        {
            return Ok(self
                .0
                .config
                .identity
                .read_media(access, *method, scoped()?, args)
                .await
                .map_err(super::commands::media_error)?
                .data);
        }
        if let Some(method) = checklist_store::media_intake::METHODS
            .iter()
            .find(|m| m.name() == method && m.name() == "media_intake_get")
        {
            return Ok(self
                .0
                .intake
                .read(access, *method, scoped()?, args)
                .await
                .map_err(super::commands::media_error)?
                .data);
        }
        if let Some(method) = checklist_store::media_decisions::METHODS
            .iter()
            .find(|m| m.read() && m.name() == method)
        {
            return self
                .0
                .decisions
                .read(access, *method, scoped()?, args)
                .await
                .map_err(super::commands::media_error);
        }
        if method == "work_health_get" {
            let auth = ActivityAuthority::new(self.0.config.identity.clone(), access)?;
            let task = args["task_id"].as_str().ok_or(Error::InvalidInput)?;
            return Ok(checklist_store::activity::health_get(
                &self.0.config.store,
                &auth,
                &checklist_store::production::Health,
                scoped()?,
                task,
            )
            .await?
            .data);
        }
        if method == "message_delivery_list" {
            let query = CommunicationRead::Deliveries {
                project: scoped()?,
                message: args["message_id"].as_str().ok_or(Error::InvalidInput)?,
                task: args["task_id"].as_str(),
                triage: args["triage_id"].as_str(),
            };
            let CommunicationProjection::Json(data) = self
                .0
                .config
                .identity
                .communication_read(access, query)
                .await?
            else {
                return Err(Error::Conflict.into());
            };
            return Ok(data);
        }
        if let Some(method) = crate::backup_records::OWNER_QUERIES
            .iter()
            .find(|m| m.name() == method)
        {
            return Ok(
                crate::backup_records::read(&self.0.backups, access, project, *method).await?,
            );
        }
        if let Some(method) = crate::retention_records::QUERIES
            .iter()
            .find(|m| m.name() == method)
        {
            let mut fields = args.as_object().cloned().ok_or(Error::InvalidInput)?;
            fields.remove("project_id");
            return crate::retention_records::read(
                &self.0.retention,
                access,
                project.ok_or(Error::InvalidInput)?,
                *method,
                &Value::Object(fields),
            )
            .await
            .map_err(|error| ReadError::Rule(error.code(), json!({})));
        }
        if method == "import_receipt_get" {
            let mut fields = args.as_object().cloned().ok_or(Error::InvalidInput)?;
            fields.remove("project_id");
            return Ok(crate::project_transfer::receipt(
                &self.0.transfer,
                access,
                project.ok_or(Error::InvalidInput)?,
                &Value::Object(fields),
            )
            .await?);
        }
        let task = || {
            args["task_id"]
                .as_str()
                .or_else(|| args["key"].as_str())
                .ok_or(Error::InvalidInput)
        };
        let read = match method {
            "project_list" => Read::Projects,
            "project_resolve" => Read::Resolve,
            "task_list" => Read::Tickets(project),
            "task_get" => Read::Ticket(project.ok_or(Error::InvalidInput)?, task()?),
            "epic_list" => Read::Epics(project.ok_or(Error::InvalidInput)?),
            "triage_list" => Read::Triages(project.ok_or(Error::InvalidInput)?),
            "policy_get" => Read::Policy(project.ok_or(Error::InvalidInput)?),
            "taxonomy_get" => Read::Taxonomy(project.ok_or(Error::InvalidInput)?),
            "relation_list" => Read::Relations(project.ok_or(Error::InvalidInput)?, task().ok()),
            _ => return Err(Error::NotFound.into()),
        };
        let mut query = args.clone();
        if let Some(fields) = query.as_object_mut() {
            fields.remove("project_id");
            if method == "task_get" {
                fields.remove("task_id");
                fields.remove("key");
            }
        }
        Ok(self
            .0
            .config
            .identity
            .read_project_resource(access, read, &query)
            .await?
            .data)
    }
}
