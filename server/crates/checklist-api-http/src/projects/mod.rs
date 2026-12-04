//! HTTP registration fragment for projects, taxonomy, Epics, and their ticket routes.

mod commands;
mod receipt;

use crate::base::limits::{ORDINARY_FRAME_BYTES, decoded_json_charge};
use crate::identity::{ProjectResponse, StrictJson, bearer, field};
use axum::{
    Router,
    extract::{Path, Query, Request, State},
    http::{Extensions, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use checklist_domain::media_authoring::{canonical_query_filter, decode_query_filter};
use checklist_store_admission::CommandId;
use checklist_store_core::{AuthError, Error};
use checklist_store_projects::{Read, ReadError, ResourceView};
use checklist_store_runtime::identity::IdentityService;
use commands::{command, operation};
use receipt::rule_status;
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
    let mut routes = Router::new()
        .route(
            "/v1/projects",
            get(|State(s): State<Routes>, request| async {
                read(s, Read::Projects, request).await
            }),
        )
        .route(
            "/v1/queries/project_resolve",
            get(|State(s): State<Routes>, request| async { read(s, Read::Resolve, request).await }),
        );
    if !composed {
        routes = routes.route(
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
        let token = bearer(&parts.headers)?;
        let args = query(&parts, matches!(read, Read::Tickets(_)))?;
        let ResourceView { data, etag } = routes
            .service
            .read_project_resource(token, read, &args)
            .await?;
        let no_store = cursor_bearing(&data) || data.get("tickets_page").is_some();
        let unchanged = !no_store
            && field(&parts.headers, "if-none-match")?.is_some_and(|tags| {
                tags.split(',')
                    .map(str::trim)
                    .any(|tag| tag.strip_prefix("W/").unwrap_or(tag) == etag)
            });
        let mut response = if unchanged {
            StatusCode::NOT_MODIFIED.into_response()
        } else {
            (routes.project)(&parts.extensions, &json!({"data":data}))
        };
        if no_store {
            cache(&mut response, "no-store");
        } else if response.status().is_success() || unchanged {
            response.headers_mut().insert(
                header::ETAG,
                HeaderValue::from_str(&etag).map_err(|_| Error::Conflict)?,
            );
            cache(&mut response, "private, no-cache");
        }
        Ok(response)
    }
    .await;
    result.unwrap_or_else(|error| match error {
        ReadError::Auth(error) => reject_auth(&routes, &parts.extensions, error, None),
        ReadError::Rule(code, details) => refuse(
            &routes,
            &parts.extensions,
            rule_status(code),
            (code, details),
            None,
            "rejected",
        ),
    })
}

pub fn cursor_bearing(data: &Value) -> bool {
    data.as_object().is_some_and(|fields| {
        fields
            .iter()
            .any(|(key, value)| (key == "cursor" || key.ends_with("_cursor")) && value.is_string())
    })
}

fn query(parts: &axum::http::request::Parts, tickets: bool) -> Result<Value, Error> {
    // Foundation sends a literal plus in URL query items. Form decoding would
    // otherwise treat it as a space. Keep form decoding for the legacy view.
    let Query(mut raw): Query<Vec<(String, String)>> =
        Query::try_from_uri(&parts.uri).map_err(|_| Error::InvalidInput)?;
    let legacy_view =
        raw.iter().any(|(key, _)| key == "view") && !raw.iter().any(|(key, _)| key == "filter");
    if let Some(query) = parts
        .uri
        .query()
        .filter(|query| tickets && !legacy_view && query.contains('+'))
    {
        let escaped = format!("/?{}", query.replace('+', "%2B"))
            .parse()
            .map_err(|_| Error::InvalidInput)?;
        raw = Query::try_from_uri(&escaped)
            .map_err(|_| Error::InvalidInput)?
            .0;
    }
    let mut result = BTreeMap::new();
    for (key, value) in raw {
        if value.len() > 64 * 1024 || value.contains('\0') {
            return Err(Error::InvalidInput);
        }
        let (key, projected) = query_field(key, value, tickets)?;
        if result.insert(key, projected).is_some() {
            return Err(Error::InvalidInput);
        }
    }
    if let Some(locale) =
        field(&parts.headers, "accept-language")?.and_then(|raw| raw.split([',', ';']).next())
        && locale.trim() != "*"
        && !locale.trim().is_empty()
        && tickets
    {
        result
            .entry("locale".into())
            .or_insert_with(|| json!(locale.trim()));
    }
    Ok(json!(result))
}

fn query_field(key: String, value: String, tickets: bool) -> Result<(String, Value), Error> {
    if tickets && key == "filter" {
        return filter_view(&value).map(|view| ("view".to_owned(), view));
    }
    let projected = match key.as_str() {
        "view" | "fields" | "keys" | "status_ids" => {
            decoded_json_charge(value.as_bytes(), ORDINARY_FRAME_BYTES)
                .map_err(|_| Error::InvalidInput)?;
            serde_json::from_str::<StrictJson>(&value)
                .map_err(|_| Error::InvalidInput)?
                .0
        }
        "archived" | "include_archived" => {
            json!(value.parse::<bool>().map_err(|_| Error::InvalidInput)?)
        }
        "limit" | "revision" => json!(value.parse::<i64>().map_err(|_| Error::InvalidInput)?),
        _ => json!(value),
    };
    Ok((key, projected))
}

fn filter_view(value: &str) -> Result<Value, Error> {
    let bytes = decode_query_filter(value).ok_or(Error::InvalidInput)?;
    decoded_json_charge(&bytes, ORDINARY_FRAME_BYTES).map_err(|_| Error::InvalidInput)?;
    let StrictJson(filter) = serde_json::from_slice(&bytes).map_err(|_| Error::InvalidInput)?;
    if canonical_query_filter(&filter).as_deref() != Some(bytes.as_slice()) {
        return Err(Error::InvalidInput);
    }
    filter
        .as_object()
        .filter(|fields| fields.len() == 1)
        .and_then(|fields| fields.get("view"))
        .filter(|view| view.is_object())
        .cloned()
        .ok_or(Error::InvalidInput)
}

fn reject_auth(
    routes: &Routes,
    ext: &Extensions,
    error: AuthError,
    id: Option<CommandId>,
) -> Response {
    if let AuthError::Store(Error::ReceiptUnavailable { command_id, .. }) = &error {
        return crate::base::receipt_unavailable_response(command_id);
    }
    let (status, details) = match &error {
        AuthError::Unauthenticated => (StatusCode::UNAUTHORIZED, json!({})),
        AuthError::Store(Error::Unauthorized | Error::OwnerProofRefused) => {
            (StatusCode::FORBIDDEN, json!({}))
        }
        AuthError::Store(Error::NotFound) => (StatusCode::NOT_FOUND, json!({})),
        AuthError::Store(Error::InvalidInput) => (StatusCode::BAD_REQUEST, json!({})),
        AuthError::Store(Error::ResultExpired) => (StatusCode::GONE, json!({})),
        AuthError::Store(Error::CursorReset) => (
            StatusCode::CONFLICT,
            json!({"reason":"projection_invalidated"}),
        ),
        AuthError::Store(
            Error::Conflict | Error::IdempotencyConflict | Error::AdmissionRequired,
        ) => (StatusCode::CONFLICT, json!({})),
        _ => (StatusCode::SERVICE_UNAVAILABLE, json!({})),
    };
    let id = id.filter(|_| matches!(error, AuthError::Store(Error::AdmissionRequired)));
    refuse(routes, ext, status, (error.code(), details), id, "unknown")
}

fn refuse(
    routes: &Routes,
    ext: &Extensions,
    status: StatusCode,
    (code, details): (&str, Value),
    id: Option<CommandId>,
    outcome: &str,
) -> Response {
    let wire = error_wire(code, details, id, outcome);
    error_response(routes, ext, status, &wire)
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

fn error_response(routes: &Routes, ext: &Extensions, status: StatusCode, data: &Value) -> Response {
    let mut response = (routes.project)(ext, data);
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

    fn nested(depth: usize) -> String {
        format!("{}0{}", "[".repeat(depth), "]".repeat(depth))
    }

    #[test]
    fn each_query_json_field_checks_depth_and_decoded_charge() {
        for key in ["view", "fields", "keys", "status_ids"] {
            assert!(query_field(key.into(), nested(64), false).is_ok());
            assert!(query_field(key.into(), nested(65), false).is_err());
            let many_nodes = format!("[{}0]", "0,".repeat(5000));
            assert!(query_field(key.into(), many_nodes, false).is_err());
        }
    }

    #[test]
    fn encoded_filter_checks_the_decoded_json_before_projection() {
        for depth in [64, 65] {
            let json = format!("{{\"view\":{{\"nested\":{}}}}}", nested(depth - 2));
            let wire = checklist_domain::identity::encode_secret(json.as_bytes());
            assert_eq!(
                query_field("filter".into(), wire, true).is_ok(),
                depth == 64
            );
        }
        let many_nodes = format!("{{\"view\":{{\"nested\":[{}0]}}}}", "0,".repeat(5000));
        let wire = checklist_domain::identity::encode_secret(many_nodes.as_bytes());
        assert!(query_field("filter".into(), wire, true).is_err());
    }
}
