//! Workflow, compatibility, human-request, and project named reads and routes.

mod human_request;
mod project;
mod startup_context;
mod workflow;

use axum::{
    Router,
    extract::{Path, Request, State},
    response::Response,
    routing::{get, post},
};
use checklist_api::base::QueryJson;
use checklist_api_registry_core::{RegistryCore, bearer, single, validation};
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use futures_util::future::BoxFuture;
use serde_json::{Value, json};

pub const SESSION_LIST: &str = "/v1/projects/{project_id}/sessions";
pub const POLICY_PREVIEW: &str = "/v1/commands/policy_preview";

pub fn router(core: RegistryCore) -> Router {
    let router = Router::new()
        .route(checklist_api::review::REVIEW_PREPARE, post(review_prepare))
        .route(POLICY_PREVIEW, post(policy_preview))
        .route(SESSION_LIST, get(session_list));
    workflow_routes(router).with_state(core)
}

pub fn read_named<'a>(
    core: &'a RegistryCore,
    access: &'a str,
    method: &'a str,
    args: &'a Value,
) -> BoxFuture<'a, Result<Option<Value>, ReadError>> {
    Box::pin(async move {
        if let Some(value) = workflow::dispatch(core, access, method, args).await? {
            return Ok(Some(value));
        }
        project::dispatch(core, access, method, args).await
    })
}

fn workflow_routes(mut router: Router<RegistryCore>) -> Router<RegistryCore> {
    for (path, method, selector) in [
        (
            "/v1/projects/{project_id}/tickets/{task_id}/context",
            "task_context",
            "task_id",
        ),
        (
            checklist_api::review::REVIEW_CONTEXT,
            "review_context",
            "review_request_id",
        ),
        (
            "/v1/projects/{project_id}/review-requests/{review_request_id}",
            "review_request_get",
            "review_request_id",
        ),
        (checklist_api::review::BATCH_GET, "batch_get", "batch_id"),
    ] {
        router = router.route(
            path,
            get(
                move |State(core): State<RegistryCore>,
                      Path((project, value)): Path<(String, String)>,
                      request: Request| {
                    workflow_http(core, request, method, project, Some((selector, value)))
                },
            ),
        );
    }
    router.route(
        checklist_api::review::BATCH_LIST,
        get(
            |State(core): State<RegistryCore>, Path(project): Path<String>, request: Request| {
                workflow_http(core, request, "batch_list", project, None)
            },
        ),
    )
}

async fn workflow_http(
    core: RegistryCore,
    request: Request,
    method: &'static str,
    project: String,
    selector: Option<(&'static str, String)>,
) -> Response {
    let (parts, _) = request.into_parts();
    let result = parse_and_run_workflow(&core, &parts, method, &project, selector).await;
    core.read_result(&parts.extensions, result)
}

async fn parse_and_run_workflow(
    core: &RegistryCore,
    parts: &axum::http::request::Parts,
    method: &'static str,
    project: &str,
    selector: Option<(&'static str, String)>,
) -> Result<Value, ReadError> {
    let mut decoder = QueryJson::new(&parts.extensions);
    let mut fields = validation::query_arguments(&parts.uri, method, &mut decoder)?;
    if fields
        .get("project_id")
        .is_some_and(|value| value != project)
    {
        return Err(Error::InvalidInput.into());
    }
    if let Some((field, value)) = selector {
        if fields.get(field).is_some_and(|other| other != &value) {
            return Err(Error::InvalidInput.into());
        }
        fields[field] = json!(value);
    }
    let access = bearer(&parts.headers)?;
    workflow::run_with_cursor(core, access, project, method, &fields).await
}

async fn session_list(
    State(core): State<RegistryCore>,
    Path(project): Path<String>,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let result = run_session_list(&core, &parts, project).await;
    core.read_result(&parts.extensions, result)
}

async fn run_session_list(
    core: &RegistryCore,
    parts: &axum::http::request::Parts,
    project: String,
) -> Result<Value, ReadError> {
    let mut decoder = QueryJson::new(&parts.extensions);
    let mut fields = validation::query_arguments(&parts.uri, "session_list", &mut decoder)?;
    if fields.get("project_id").is_some() {
        return Err(Error::InvalidInput.into());
    }
    fields["project_id"] = json!(project);
    validation::validate("session_list", &fields)?;
    workflow::dispatch(core, bearer(&parts.headers)?, "session_list", &fields)
        .await?
        .ok_or_else(|| Error::NotFound.into())
}

async fn policy_preview(State(core): State<RegistryCore>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let result = run_policy_preview(&core, &parts, body).await;
    core.read_result(&parts.extensions, result)
}

async fn run_policy_preview(
    core: &RegistryCore,
    parts: &axum::http::request::Parts,
    body: axum::body::Body,
) -> Result<Value, ReadError> {
    let content = single(&parts.headers, "content-type")?
        .and_then(|value| value.split(';').next())
        .map(str::trim);
    if parts.uri.query().is_some() || content != Some("application/json") {
        return Err(Error::InvalidInput.into());
    }
    let access = bearer(&parts.headers)?;
    let bytes = axum::body::to_bytes(body, 256 * 1024)
        .await
        .map_err(|_| ReadError::Rule("PAYLOAD_TOO_LARGE", json!({})))?;
    let checklist_api_base::StrictJson(args) =
        serde_json::from_slice(&bytes).map_err(|_| Error::InvalidInput)?;
    validation::validate("policy_preview", &args)?;
    workflow::dispatch(core, access, "policy_preview", &args)
        .await?
        .ok_or_else(|| Error::NotFound.into())
}

async fn review_prepare(State(core): State<RegistryCore>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let result = run_review_prepare(&core, &parts, body).await;
    core.read_result(&parts.extensions, result)
}

async fn run_review_prepare(
    core: &RegistryCore,
    parts: &axum::http::request::Parts,
    body: axum::body::Body,
) -> Result<Value, ReadError> {
    checklist_api::base::target::require_queryless(&parts.uri, Error::InvalidInput)?;
    let access = bearer(&parts.headers)?;
    let body = axum::body::to_bytes(body, 256 * 1024)
        .await
        .map_err(|_| Error::InvalidInput)?;
    let args = checklist_api::review::decode_command_args(&body)?;
    validation::validate("review_prepare", &args)?;
    workflow::dispatch(core, access, "review_prepare", &args)
        .await?
        .ok_or_else(|| Error::NotFound.into())
}
