//! HTTP read/stream routes and media/records/activity named query dispatch.

mod communication;
mod integrations;
mod media;
mod records;
mod routes;
mod work_activity;
mod workflow;

pub use workflow::{
    POLICY_PREVIEW, SESSION_LIST, read_named as read_workflow, router as workflow_router,
};

use communication::{all_inbox, deliveries, human_request, project_inbox};
use routes::{backup_receipt, events, health, history, triages};

use axum::{
    Router,
    extract::{Path, Request, State},
    http::StatusCode,
    response::Response,
    routing::get,
};
use checklist_api::base::QueryJson;
use checklist_api_registry_core::{RegistryCore, RegistryDispatch, bearer, validation};
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use checklist_store_runtime::identity::ActivityAuthority;
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use std::sync::Arc;
use tracing::Instrument as _;

#[derive(Clone)]
pub(crate) struct Reads(pub(crate) RegistryCore);

#[derive(Clone)]
struct QueryRoutes {
    core: RegistryCore,
    dispatch: Arc<dyn RegistryDispatch>,
}

pub fn router(core: RegistryCore, dispatch: Arc<dyn RegistryDispatch>) -> Router {
    integrations::ensure_provider_meta_synced();
    let query_router = Router::new()
        .route("/v1/queries/{name}", get(query))
        .with_state(QueryRoutes {
            core: core.clone(),
            dispatch,
        });
    Router::new()
        .route("/v1/service", get(service))
        .route("/v1/workspace/bootstrap", get(bootstrap))
        .route("/v1/orchestrator", get(orchestrator))
        .route(checklist_api::triages::LIST_PATH, get(triages))
        .route(checklist_api::communication::DELIVERIES, get(deliveries))
        .route(checklist_api::communication::REQUEST, get(human_request))
        .route("/v1/backups/{backup_id}", get(backup_receipt))
        .route(checklist_api::activity::HEALTH_PATH, get(health))
        .with_state(Reads(core))
        .merge(query_router)
}

pub fn read_named<'a>(
    core: &'a RegistryCore,
    access: &'a str,
    method: &'a str,
    args: &'a Value,
) -> BoxFuture<'a, Result<Value, ReadError>> {
    Box::pin(async move {
        if let Some(value) = media::dispatch(core, access, method, args).await? {
            return Ok(value);
        }
        if let Some(value) = work_activity::read_work_activity(core, access, method, args).await? {
            return Ok(value);
        }
        if let Some(value) = records::read_records(core, access, method, args).await? {
            return Ok(value);
        }
        if let Some(value) = integrations::read_integrations(core, access, method, args).await? {
            return Ok(value);
        }
        Err(Error::NotFound.into())
    })
}

pub fn stream_router(core: RegistryCore) -> Router {
    Router::new()
        .route(checklist_api::activity::EVENTS_PATH, get(events))
        .route(checklist_api::activity::HISTORY_PATH, get(history))
        .route(
            checklist_api::communication::PROJECT_INBOX,
            get(project_inbox),
        )
        .route(
            checklist_api::communication::ALL_PROJECTS_INBOX,
            get(all_inbox),
        )
        .with_state(Reads(core))
}

async fn service(State(reads): State<Reads>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    if parts.uri.query().is_some() {
        return reads
            .0
            .reject(&parts.extensions, Error::InvalidInput.into());
    }
    match reads.0.service_info(None, None).await {
        Ok(data) => reads
            .0
            .json(&parts.extensions, &json!({"data":data}), StatusCode::OK),
        Err(error) => reads.0.read_result(&parts.extensions, Err(error)),
    }
}

async fn orchestrator(State(reads): State<Reads>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    let ext = &parts.extensions;
    let headers = &parts.headers;
    let result = async {
        checklist_api::base::target::require_queryless(&parts.uri, Error::InvalidInput)?;
        reads
            .0
            .config()
            .identity
            .orchestrator_projection(bearer(headers)?)
            .await
    }
    .await;
    match result {
        Ok(view) => reads.0.view(ext, headers, view),
        Err(error) => reads.0.reject(ext, error),
    }
}

async fn bootstrap(State(reads): State<Reads>, request: Request) -> Response {
    let span = tracing::info_span!(
        target: "checklist_server::read",
        "read_route",
        route = "bootstrap",
        status = tracing::field::Empty,
    );
    let (parts, _) = request.into_parts();
    let result = run_bootstrap(&reads.0, &parts)
        .instrument(span.clone())
        .await;
    let response = match result {
        Ok(data) => reads.0.json(&parts.extensions, &data, StatusCode::OK),
        Err(error) => reads.0.reject(&parts.extensions, error),
    };
    span.record("status", response.status().as_u16());
    response
}

async fn run_bootstrap(
    core: &RegistryCore,
    parts: &axum::http::request::Parts,
) -> Result<Value, checklist_store_core::AuthError> {
    checklist_api::base::target::require_queryless(&parts.uri, Error::InvalidInput)?;
    let auth = ActivityAuthority::new(core.config().identity.clone(), bearer(&parts.headers)?)?;
    let (cursor, data) = core
        .config()
        .store
        .workspace_bootstrap(&auth, core.cursor())
        .await?;
    Ok(json!({"data":data,"event_cursor":cursor}))
}

pub(crate) async fn with_query<T, F, Fut>(
    reads: Reads,
    query: Result<axum::extract::Query<T>, axum::extract::rejection::QueryRejection>,
    request: Request,
    run: F,
) -> Response
where
    F: FnOnce(Reads, T, Request) -> Fut,
    Fut: std::future::Future<Output = Response>,
{
    match reads.0.parse_query(request.extensions(), query) {
        Ok(value) => run(reads, value, request).await,
        Err(response) => response,
    }
}

async fn query(
    State(routes): State<QueryRoutes>,
    Path(method): Path<String>,
    request: Request,
) -> Response {
    let safe_query = match method.as_str() {
        "project_resolve"
        | "import_receipt_get"
        | "diagnostics_summary"
        | "delivery_host_status"
        | "source_execution_get"
        | "agent_resolve"
        | "storage_status"
        | "task_context"
        | "review_batch_inputs"
        | "work_submit_prepare"
        | "review_prepare_assessment"
        | "work_validate"
        | "task_find_related"
        | "work_impact_preview"
        | "external_item_get"
        | "media_intake_get"
        | "policy_get"
        | "session_list"
        | "human_request_get"
        | "work_health_get"
        | "review_prepare"
        | "triage_overview" => method.as_str(),
        _ => "other",
    };
    let span = tracing::info_span!(
        target: "checklist_server::read",
        "read_query",
        query = safe_query,
        status = tracing::field::Empty,
    );
    let (parts, _) = request.into_parts();
    let result = run_query(&routes.dispatch, &parts, &method)
        .instrument(span.clone())
        .await;
    let response = routes.core.read_result(&parts.extensions, result);
    span.record("status", response.status().as_u16());
    response
}

async fn run_query(
    dispatch: &Arc<dyn RegistryDispatch>,
    parts: &axum::http::request::Parts,
    method: &str,
) -> Result<Value, ReadError> {
    let mut decoder = QueryJson::new(&parts.extensions);
    let args = validation::query_arguments(&parts.uri, method, &mut decoder)?;
    if method == "policy_preview" {
        return Err(Error::NotFound.into());
    }
    dispatch
        .read_named(bearer(&parts.headers)?, method, &args)
        .await
}

#[cfg(test)]
mod query_rejection_tests;
