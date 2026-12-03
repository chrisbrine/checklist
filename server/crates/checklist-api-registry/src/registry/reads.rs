mod communication;
mod named;

pub(super) use communication::{all_inbox, project_inbox};
use communication::{deliveries, human_request};

use super::{Registry, bearer, no_store};
use axum::{
    Router,
    extract::{Path, Query, Request, State},
    http::StatusCode,
    response::Response,
    routing::{get, post},
};
use checklist_store::{
    Error,
    activity::HistoryQuery,
    identity::ActivityAuthority,
    projects::{Read, ReadError},
};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) const SESSION_LIST: &str = "/v1/projects/{project_id}/sessions";
pub(super) const POLICY_PREVIEW: &str = "/v1/commands/policy_preview";

pub(super) fn router(registry: Registry) -> Router {
    let router = Router::new()
        .route("/v1/service", get(service))
        .route("/v1/workspace/bootstrap", get(bootstrap))
        .route("/v1/orchestrator", get(orchestrator))
        .route(checklist_api_http::triages::LIST_PATH, get(triages))
        .route(
            checklist_api_http::communication::DELIVERIES,
            get(deliveries),
        )
        .route(
            checklist_api_http::communication::REQUEST,
            get(human_request),
        )
        .route("/v1/backups/{backup_id}", get(backup_receipt))
        .route(checklist_api_http::activity::HEALTH_PATH, get(health))
        .route("/v1/queries/{name}", get(query))
        .route("/v1/commands/review_prepare", post(review_prepare))
        .route(POLICY_PREVIEW, post(policy_preview))
        .route(SESSION_LIST, get(session_list));
    workflow_routes(router).with_state(registry)
}

fn workflow_routes(mut router: Router<Registry>) -> Router<Registry> {
    for (path, method, selector) in [
        (
            "/v1/projects/{project_id}/tickets/{task_id}/context",
            "task_context",
            "task_id",
        ),
        (
            checklist_api_http::review::REVIEW_CONTEXT,
            "review_context",
            "review_request_id",
        ),
        (
            "/v1/projects/{project_id}/review-requests/{review_request_id}",
            "review_request_get",
            "review_request_id",
        ),
        (
            checklist_api_http::review::BATCH_GET,
            "batch_get",
            "batch_id",
        ),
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
    router.route(
        checklist_api_http::review::BATCH_LIST,
        get(
            |State(registry): State<Registry>,
             Path(project): Path<String>,
             Query(query): Query<Vec<(String, String)>>,
             request: Request| {
                workflow(registry, request, "batch_list", project, None, query)
            },
        ),
    )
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
        registry
            .read_named(bearer(&parts.headers)?, "session_list", &fields)
            .await
    }
    .await;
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
                .map(str::trim)
                != Some("application/json")
        {
            return Err(Error::InvalidInput.into());
        }
        let access = bearer(&parts.headers)?;
        let bytes = axum::body::to_bytes(body, 256 * 1024)
            .await
            .map_err(|_| ReadError::Rule("PAYLOAD_TOO_LARGE", json!({})))?;
        let checklist_api_http::identity::StrictJson(args) =
            serde_json::from_slice(&bytes).map_err(|_| Error::InvalidInput)?;
        registry.read_named(access, "policy_preview", &args).await
    }
    .await;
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
        let args = checklist_api_http::review::decode_command_args(&body)?;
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
        .route(checklist_api_http::activity::EVENTS_PATH, get(events))
        .route(checklist_api_http::activity::HISTORY_PATH, get(history))
        .route(
            checklist_api_http::communication::PROJECT_INBOX,
            get(project_inbox),
        )
        .route(
            checklist_api_http::communication::ALL_PROJECTS_INBOX,
            get(all_inbox),
        )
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
    Query(input): Query<checklist_api_http::activity::HistoryInput>,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let ext = &parts.extensions;
    let result = async {
        let auth =
            ActivityAuthority::new(registry.0.config.identity.clone(), bearer(&parts.headers)?)?;
        let subject = input.subject()?;
        checklist_api_http::activity::history_response(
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
        checklist_api_http::backup_records::receipt(
            &registry.0.backups,
            bearer(&parts.headers)?,
            &id,
        )
        .await
    }
    .await;
    match result {
        Ok(data) => registry.json(&parts.extensions, &json!({"data":data}), StatusCode::OK),
        Err(error) => registry.reject(&parts.extensions, error),
    }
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
