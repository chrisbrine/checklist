//! HTTP registration fragment for projects, taxonomy, Epics, and their ticket routes.

mod commands;
mod conditional;
mod receipt;

use crate::base::{QueryJson, receipt::ReceiptKind};
use crate::identity::{ProjectResponse, bearer, field};
use axum::{
    Router,
    extract::{Path, Request, State},
    http::{Extensions, HeaderValue, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use checklist_store_admission::CommandId;
use checklist_store_core::{AuthError, Error};
use checklist_store_projects::{Read, ReadError, ResourceView};
use checklist_store_runtime::identity::IdentityService;
use commands::{command, operation};
use receipt::{Reply, rule_status};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};
use uuid::Uuid;

#[derive(Clone)]
pub(crate) struct Routes {
    service: Arc<IdentityService>,
    project: ProjectResponse,
}

pub fn router(service: Arc<IdentityService>, project: ProjectResponse) -> Router {
    register(service, project, false)
}

pub fn application_router(service: Arc<IdentityService>, project: ProjectResponse) -> Router {
    register(service, project, true)
}

const PROJECT_WRITES: &[&str] = &[
    "project_create",
    "project_edit",
    "project_archive",
    "project_icon_import",
    "epic_create",
    "epic_edit",
    "epic_delete",
    "group_membership",
    "status_create",
    "status_edit",
    "status_retire",
    "tag_create",
    "tag_edit",
    "tag_retire",
];

fn register(service: Arc<IdentityService>, project: ProjectResponse, composed: bool) -> Router {
    let mut routes = Router::new().route(
        "/v1/projects",
        get(|State(s): State<Routes>, request| async { read(s, Read::Projects, request).await }),
    );
    if !composed {
        routes = routes
            .route(
                "/v1/queries/project_resolve",
                get(|State(s): State<Routes>, request| async {
                    read(s, Read::Resolve, request).await
                }),
            )
            .route(
                "/v1/operations/{operation_id}",
                get(
                    |State(s): State<Routes>, Path(id): Path<Uuid>, request| async move {
                        operation(s, id, request).await
                    },
                ),
            );
    }
    for (path, method) in [
        ("/v1/projects/{project_id}/taxonomy", "taxonomy_get"),
        ("/v1/projects/{project_id}/policy", "policy_get"),
        ("/v1/projects/{project_id}/epics", "epic_list"),
    ] {
        routes = routes.route(
            path,
            get(
                move |State(s): State<Routes>, Path(p): Path<String>, request| async move {
                    let route = match method {
                        "taxonomy_get" => Read::Taxonomy(&p),
                        "policy_get" => Read::Policy(&p),
                        _ => Read::Epics(&p),
                    };
                    read(s, route, request).await
                },
            ),
        );
    }
    for &method in PROJECT_WRITES {
        if !composed || method != "group_membership" {
            routes = command_route(routes, method);
        }
    }
    crate::tickets::register(routes, composed).with_state(Routes { service, project })
}

pub(crate) async fn agent_settings_command(
    service: Arc<IdentityService>,
    project: ProjectResponse,
    request: Request,
) -> Response {
    command(
        Routes { service, project },
        "project_settings_save",
        request,
    )
    .await
}

pub(crate) fn command_route(routes: Router<Routes>, method: &'static str) -> Router<Routes> {
    routes.route(&format!("/v1/commands/{method}"),
        post(move |State(s): State<Routes>, request| async move { command(s,method,request).await }))
}

pub(crate) async fn read(routes: Routes, read: Read<'_>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    let result = async {
        let (token, args) = (bearer(&parts.headers)?, read_arguments(&parts, read)?);
        let if_none_match = field(&parts.headers, "if-none-match")?;
        let view = routes
            .service
            .read_project_resource_conditional(token, read, &args, if_none_match)
            .await?;
        conditional::respond(routes.project, &parts, read, view)
    }
    .await;
    result.unwrap_or_else(|error| match error {
        ReadError::Auth(error) => {
            let reply = Reply::new(routes.project, &parts.extensions, ReceiptKind::Command);
            reject_auth(&reply, error, None)
        }
        ReadError::Rule(code, details) => refuse(
            routes.project,
            &parts.extensions,
            rule_status(code),
            (code, details),
            None,
            "rejected",
        ),
    })
}

pub fn cursor_bearing(data: &Value) -> bool {
    data.as_object()
        .into_iter()
        .flatten()
        .any(|(key, value)| (key == "cursor" || key.ends_with("_cursor")) && value.is_string())
}

fn read_arguments(parts: &Parts, read: Read<'_>) -> Result<Value, ReadError> {
    let mut decoder = QueryJson::new(&parts.extensions);
    let tickets = matches!(read, Read::Tickets(_));
    // Foundation sends a literal plus in URL query items. Form decoding would
    // otherwise treat it as a space. Keep form decoding for the legacy view.
    let mut raw = QueryJson::pairs(&parts.uri, false)?;
    let legacy_view =
        raw.iter().any(|(key, _)| key == "view") && !raw.iter().any(|(key, _)| key == "filter");
    if tickets && !legacy_view && parts.uri.query().is_some_and(|q| q.contains('+')) {
        raw = QueryJson::pairs(&parts.uri, true)?;
    }
    let mut result = BTreeMap::new();
    for (key, value) in raw {
        if value.len() > 64 * 1024 || value.contains('\0') {
            return Err(Error::InvalidInput.into());
        }
        let (key, projected) = query_field(key, value, tickets, &mut decoder)?;
        if result.insert(key, projected).is_some() {
            return Err(Error::InvalidInput.into());
        }
    }
    if tickets {
        let prev = field(&parts.headers, "if-none-match")?.unwrap_or_default();
        if result.insert("http_summary".into(), json!(prev)).is_some() {
            return Err(Error::InvalidInput.into());
        }
    }
    let locale = field(&parts.headers, "accept-language")?
        .and_then(|raw| raw.split([',', ';']).next())
        .map(str::trim)
        .filter(|l| tickets && !l.is_empty() && *l != "*");
    if let Some(locale) = locale {
        result
            .entry("locale".into())
            .or_insert_with(|| json!(locale));
    }
    Ok(json!(result))
}

fn query_field(
    key: String,
    value: String,
    tickets: bool,
    decoder: &mut QueryJson<'_>,
) -> Result<(String, Value), ReadError> {
    let projected = match (key.as_str(), tickets) {
        ("filter", true) => return Ok(("view".to_owned(), decode_filter(&value, decoder)?)),
        ("view" | "fields" | "keys" | "status_ids", _) => decoder.decode(value.as_bytes())?,
        ("ids", true) => json!(value.split(',').collect::<Vec<_>>()),
        ("archived" | "include_archived", _) => json!(parse_scalar::<bool>(&value)?),
        ("limit" | "revision", _) => json!(parse_scalar::<i64>(&value)?),
        _ => json!(value),
    };
    Ok((key, projected))
}

fn decode_filter(value: &str, decoder: &mut QueryJson<'_>) -> Result<Value, ReadError> {
    let mut fields = decoder.compound(value)?;
    let view = fields
        .remove("view")
        .filter(|v| v.is_object() && fields.is_empty());
    view.ok_or_else(|| Error::InvalidInput.into())
}

fn parse_scalar<T: std::str::FromStr>(value: &str) -> Result<T, Error> {
    value.parse().map_err(|_| Error::InvalidInput)
}

fn reject_auth(reply: &receipt::Reply<'_>, error: AuthError, id: Option<CommandId>) -> Response {
    let (project, ext) = (reply.project, reply.ext);
    if let Some(refusal) = crate::base::auth_receipt_response(&error, reply.kind) {
        return refusal;
    }
    let status = match &error {
        AuthError::Unauthenticated => StatusCode::UNAUTHORIZED,
        AuthError::Store(Error::Unauthorized | Error::OwnerProofRefused) => StatusCode::FORBIDDEN,
        AuthError::Store(Error::NotFound) => StatusCode::NOT_FOUND,
        AuthError::Store(Error::InvalidInput) => StatusCode::BAD_REQUEST,
        AuthError::Store(Error::ResultExpired) => StatusCode::GONE,
        AuthError::Store(
            Error::CursorReset
            | Error::Conflict
            | Error::IdempotencyConflict
            | Error::AdmissionRequired,
        ) => StatusCode::CONFLICT,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    };
    let details = match error {
        AuthError::Store(Error::CursorReset) => json!({"reason":"projection_invalidated"}),
        _ => json!({}),
    };
    let id = id.filter(|_| matches!(error, AuthError::Store(Error::AdmissionRequired)));
    refuse(project, ext, status, (error.code(), details), id, "unknown")
}

fn refuse(
    render: ProjectResponse,
    ext: &Extensions,
    status: StatusCode,
    (code, details): (&str, Value),
    id: Option<CommandId>,
    outcome: &str,
) -> Response {
    error_response(render, ext, status, &error_wire(code, details, id, outcome))
}

fn error_wire(code: &str, details: Value, id: Option<CommandId>, outcome: &str) -> Value {
    let mut data =
        json!({"error":{"code":code,"message":code,"details":details},"request_id":Uuid::new_v4()});
    if let Some(id) = id {
        data["command_id"] = json!(id.as_uuid());
        data["command_outcome"] = json!(outcome);
    }
    data
}

fn error_response(
    project: ProjectResponse,
    ext: &Extensions,
    status: StatusCode,
    data: &Value,
) -> Response {
    let mut response = project(ext, data);
    if response.status().is_success() {
        *response.status_mut() = status;
    }
    cache(&mut response, "no-store");
    response
}

fn cache(response: &mut Response, value: &'static str) {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static(value));
}

#[cfg(test)]
mod query_bounds_tests {
    use super::*;

    #[test]
    fn ticket_http_reads_use_summary_for_both_list_routes_only() {
        for (uri, read, text) in [
            (
                "/v1/tickets?text=hidden+brief",
                Read::Tickets(None),
                Some("hidden+brief"),
            ),
            (
                "/v1/projects/demo/tickets?text=hidden+brief",
                Read::Tickets(Some("demo")),
                Some("hidden+brief"),
            ),
            (
                "/v1/projects/demo/tickets/T-1",
                Read::Ticket("demo", "T-1"),
                None,
            ),
        ] {
            let request = Request::builder()
                .uri(uri)
                .body(axum::body::Body::empty())
                .unwrap();
            let (parts, _) = request.into_parts();
            let args = read_arguments(&parts, read).unwrap();
            assert_eq!(
                args.get("http_summary"),
                matches!(read, Read::Tickets(_)).then_some(&json!(""))
            );
            assert_eq!(args["text"].as_str(), text);
        }
    }

    #[test]
    fn ticket_http_summary_is_not_a_query_parameter() {
        let request = Request::builder()
            .uri("/v1/tickets?http_summary=false")
            .body(axum::body::Body::empty())
            .unwrap();
        let (parts, _) = request.into_parts();
        assert!(read_arguments(&parts, Read::Tickets(None)).is_err());
    }

    fn nested(depth: usize) -> String {
        format!("{}0{}", "[".repeat(depth), "]".repeat(depth))
    }

    #[test]
    fn each_query_json_field_checks_depth_and_decoded_charge() {
        let ext = Extensions::new();
        let mut decoder = QueryJson::new(&ext);
        for key in ["view", "fields", "keys", "status_ids"] {
            assert!(query_field(key.into(), nested(64), false, &mut decoder).is_ok());
            assert!(query_field(key.into(), nested(65), false, &mut decoder).is_err());
            let many_nodes = format!("[{}0]", "0,".repeat(5000));
            assert!(query_field(key.into(), many_nodes, false, &mut decoder).is_err());
        }
    }

    #[test]
    fn encoded_filter_checks_the_decoded_json_before_projection() {
        let ext = Extensions::new();
        let mut decoder = QueryJson::new(&ext);
        for depth in [64, 65] {
            let json = format!("{{\"view\":{{\"nested\":{}}}}}", nested(depth - 2));
            let wire = checklist_domain::identity::encode_secret(json.as_bytes());
            assert_eq!(
                query_field("filter".into(), wire, true, &mut decoder).is_ok(),
                depth == 64
            );
        }
        let many_nodes = format!("{{\"view\":{{\"nested\":[{}0]}}}}", "0,".repeat(5000));
        let wire = checklist_domain::identity::encode_secret(many_nodes.as_bytes());
        assert!(query_field("filter".into(), wire, true, &mut decoder).is_err());
    }
}
