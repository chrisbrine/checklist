//! Axum HTTP router for integration credential staging, app-flow start, queries, and commands (§7.1–§7.2).

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Query, Request, State};
use axum::http::{Extensions, HeaderMap, StatusCode as S, request::Parts};
use axum::response::Response;
use axum::routing::{get, post};
use checklist_api_base::headers::{bearer, field, owner_headers};
use checklist_api_base::{ProjectResponse, StrictJson};
use checklist_store_admission::CommandId;
use checklist_store_core::Error as StoreError;
use checklist_store_runtime::identity::Mutation;
use serde_json::{Map, Value, json};

pub use crate::types::receipt_to_wire;

use crate::IntegrationApiService as Svc;
use crate::app_flow::start_app_flow;
use crate::auth::reject_browser_token;
use crate::commands::checks::{check_start_wire_json, start_check_with_observer};
use crate::commands::{CommandInput, dispatch_command};
use crate::error::{ApiError, ApiRes, bad, bad_req, encode_json_response};
use crate::queries::dispatch_query;
use crate::sanitize::zeroize_bytes;
use crate::staging::stage_credential;
use crate::take_opt_str;
use crate::types::query_pairs_to_json;

pub const ROUTE_STAGE_CREDENTIAL: &str = "/v1/integrations/credentials/stage";
pub const ROUTE_APP_FLOW_START: &str = "/v1/integrations/app-flow/start";
const STAGE_LIMIT: usize = 64 * 1024;
const CMD_LIMIT: usize = 128 * 1024;

pub const INTEGRATION_QUERY_ROUTES: &[&str] = &[
    "/v1/queries/integration_providers",
    "/v1/queries/integration_list",
    "/v1/queries/integration_status",
    "/v1/queries/integration_scopes_list",
    "/v1/queries/integration_link_preview",
];

pub const INTEGRATION_COMMAND_ROUTES: &[&str] = &[
    "/v1/commands/integration_connect",
    "/v1/commands/integration_connection_edit",
    "/v1/commands/integration_disconnect",
    "/v1/commands/integration_link_create",
    "/v1/commands/integration_link_edit",
    "/v1/commands/integration_link_remove",
    "/v1/commands/integration_links_resume",
    "/v1/commands/integration_settings_save",
    "/v1/commands/integration_check_start",
];

pub fn router(service: Svc) -> Router {
    let mut app = Router::new()
        .route(
            ROUTE_STAGE_CREDENTIAL,
            post(|State(s): State<Svc>, r: Request| handle_ephemeral(s, true, r)),
        )
        .route(
            ROUTE_APP_FLOW_START,
            post(|State(s): State<Svc>, r: Request| handle_ephemeral(s, false, r)),
        );
    for &route in INTEGRATION_QUERY_ROUTES {
        let m = route.strip_prefix("/v1/queries/").unwrap_or(route);
        app = app.route(
            route,
            get(move |State(s): State<Svc>, r: Request| handle_query(s, m, r)),
        );
    }
    for &route in INTEGRATION_COMMAND_ROUTES {
        let m = route.strip_prefix("/v1/commands/").unwrap_or(route);
        app = app.route(
            route,
            post(move |State(s): State<Svc>, r: Request| handle_command(s, m, r)),
        );
    }
    app.with_state(service)
}

fn ok_data(respond: Option<ProjectResponse>, ext: &Extensions, res: ApiRes) -> Response {
    match res {
        Ok(data) => encode_json_response(respond, Some(ext), S::OK, json!({ "data": data })),
        Err(e) => e.into_http_response_with(respond, Some(ext)),
    }
}

async fn handle_ephemeral(svc: Svc, is_stage: bool, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let res = async {
        let (access, parsed) = read_json_post(&parts, body, STAGE_LIMIT, is_stage).await?;
        if is_stage {
            serde_json::to_value(stage_credential(&svc, access, &parts.headers, parsed).await?)
                .map_err(|_| ApiError::from(StoreError::Conflict))
        } else {
            start_app_flow(&svc, access, &parts.headers, parsed).await
        }
    }
    .await;
    ok_data(svc.respond, &parts.extensions, res)
}

async fn handle_query(svc: Svc, method: &'static str, req: Request) -> Response {
    let (parts, _) = req.into_parts();
    let res = async {
        let access = client_bearer(&parts.headers)?;
        let pairs: Query<Vec<(String, String)>> =
            Query::try_from_uri(&parts.uri).map_err(|_| bad_req("invalid query"))?;
        dispatch_query(&svc, access, method, &query_pairs_to_json(method, pairs.0)?).await
    }
    .await;
    ok_data(svc.respond, &parts.extensions, res)
}

async fn handle_command(svc: Svc, method: &'static str, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let mut cmd_id = None;
    match run_command(&svc, method, &parts, body, &mut cmd_id).await {
        Ok((st, wire)) => encode_json_response(svc.respond, Some(&parts.extensions), st, wire),
        Err(e) => {
            e.into_command_response_with(cmd_id.as_deref(), svc.respond, Some(&parts.extensions))
        }
    }
}

async fn run_command(
    svc: &Svc,
    method: &'static str,
    parts: &Parts,
    body: Body,
    cmd_id_out: &mut Option<String>,
) -> ApiRes<(S, Value)> {
    let _ = client_bearer(&parts.headers)?;
    *cmd_id_out = header_command_id(&parts.headers);
    let (access, val) = read_json_post(parts, body, CMD_LIMIT, false).await?;
    let Value::Object(mut map) = val else {
        return Err(bad_req("body must be JSON object"));
    };
    let (project_id, cmd_id) = extract_envelope(&mut map, &parts.headers)?;
    *cmd_id_out = Some(cmd_id.clone());
    let admission = field(&parts.headers, "checklist-command-admission")?;
    let sig = owner_headers(&parts.headers)?;
    let args = Value::Object(map);
    let input = CommandInput {
        access,
        method,
        project_id: project_id.as_deref(),
        args: &args,
        mutation: Mutation {
            command_id: &cmd_id,
            admission,
            signature: sig.as_ref(),
        },
    };
    dispatch_or_start_check(svc, method, input).await
}

fn header_command_id(headers: &HeaderMap) -> Option<String> {
    field(headers, "checklist-command-id")
        .ok()
        .flatten()
        .and_then(|raw| raw.parse::<CommandId>().ok())
        .map(|id| id.to_string())
}

async fn dispatch_or_start_check(
    svc: &Svc,
    method: &'static str,
    input: CommandInput<'_>,
) -> ApiRes<(S, Value)> {
    if method != "integration_check_start" {
        return Ok(receipt_to_wire(&dispatch_command(svc, input).await?));
    }
    let outcome = start_check_with_observer(svc, input).await?;
    if let (Some(hook), Some(run_id)) = (&svc.on_check_started, outcome.run_id.as_ref()) {
        hook(run_id.clone());
    }
    Ok(check_start_wire_json(&outcome))
}

async fn read_json_post(
    parts: &Parts,
    body: Body,
    limit: usize,
    zeroize: bool,
) -> ApiRes<(&str, Value)> {
    let access = client_bearer(&parts.headers)?;
    if parts.uri.query().is_some() {
        return Err(bad_req("unexpected query on POST"));
    }
    let ct = field(&parts.headers, "content-type")?
        .and_then(|v| v.split(';').next())
        .map(str::trim);
    if ct != Some("application/json") {
        return Err(bad("content-type", "must be application/json"));
    }
    let too_big = || {
        ApiError::new(
            S::PAYLOAD_TOO_LARGE,
            "PAYLOAD_TOO_LARGE",
            "too large",
            json!({}),
        )
    };
    let mut raw = to_bytes(body, limit).await.map_err(|_| too_big())?.to_vec();
    let parsed = std::str::from_utf8(&raw)
        .map_err(|_| bad_req("body must be UTF-8"))
        .and_then(|t| {
            serde_json::from_str::<StrictJson>(t)
                .map(|j| j.0)
                .map_err(|_| bad_req("invalid JSON"))
        });
    if zeroize {
        zeroize_bytes(&mut raw);
    }
    Ok((access, parsed?))
}

fn client_bearer(headers: &HeaderMap) -> ApiRes<&str> {
    let t = bearer(headers)?;
    reject_browser_token(t)?;
    Ok(t)
}

fn extract_envelope(
    map: &mut Map<String, Value>,
    h: &HeaderMap,
) -> ApiRes<(Option<String>, String)> {
    let pid = take_opt_str(map, "project_id")?;
    let h_id = field(h, "checklist-command-id")?
        .map(str::parse::<CommandId>)
        .transpose()
        .map_err(|_| bad("checklist-command-id", "invalid UUID"))?;
    let b_id = match map.remove("command_id") {
        Some(Value::String(s)) => Some(
            s.parse::<CommandId>()
                .map_err(|_| bad("command_id", "invalid UUID"))?,
        ),
        Some(_) => return Err(bad("command_id", "invalid UUID")),
        None => None,
    };
    if h_id.zip(b_id).is_some_and(|(a, b)| a != b) {
        return Err(bad("command_id", "command_id mismatch"));
    }
    let id = h_id
        .or(b_id)
        .ok_or_else(|| ApiError::from(StoreError::AdmissionRequired))?;
    Ok((pid, id.to_string()))
}
