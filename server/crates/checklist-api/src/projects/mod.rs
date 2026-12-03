//! HTTP registration fragment for projects, taxonomy, Epics, and their ticket routes.

mod strict_json {
    include!("../identity/strict_json.rs");
}

use crate::{
    base::limits::decoded_json_charge,
    identity::{ProjectResponse, owner_headers},
};
use axum::{
    Router,
    body::to_bytes,
    extract::{Path, Query, Request, State},
    http::{Extensions, HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use checklist_domain::{
    identity::identifier_valid,
    media_authoring::{canonical_query_filter, decode_query_filter},
};
use checklist_store::{
    Error,
    admission::{
        CommandId, Interruption, OperationState, Receipt, ReceiptBody, ReceiptOutcome, Terminal,
    },
    identity::{AuthError, IdentityService, Mutation},
    projects::{Read, ReadError, ResourceView},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};
use strict_json::StrictJson;
use uuid::Uuid;

#[derive(Clone)]
pub(crate) struct Routes {
    service: Arc<IdentityService>,
    project: ProjectResponse,
}

pub fn router(service: Arc<IdentityService>, project: ProjectResponse) -> Router {
    register(service, project, false)
}

pub(crate) fn application_router(
    service: Arc<IdentityService>,
    project: ProjectResponse,
) -> Router {
    register(service, project, true)
}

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
    for method in [
        "project_create",
        "project_edit",
        "project_archive",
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
    ] {
        if !composed || method != "group_membership" {
            routes = command_route(routes, method);
        }
    }
    crate::tickets::register(routes, composed).with_state(Routes { service, project })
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
            code,
            details,
            None,
            "rejected",
        ),
    })
}

pub(crate) fn cursor_bearing(data: &Value) -> bool {
    data.as_object().is_some_and(|fields| {
        fields.iter().any(|(key, value)| {
            (key == "cursor" || key.ends_with("_cursor")) && value.is_string()
        })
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
        let projected = match key.as_str() {
            "filter" if tickets => {
                let bytes = decode_query_filter(&value).ok_or(Error::InvalidInput)?;
                let StrictJson(filter) =
                    serde_json::from_slice(&bytes).map_err(|_| Error::InvalidInput)?;
                if canonical_query_filter(&filter).as_deref() != Some(bytes.as_slice()) {
                    return Err(Error::InvalidInput);
                }
                let view = filter
                    .as_object()
                    .filter(|fields| fields.len() == 1)
                    .and_then(|fields| fields.get("view"))
                    .filter(|view| view.is_object())
                    .ok_or(Error::InvalidInput)?;
                if result.insert("view".into(), view.clone()).is_some() {
                    return Err(Error::InvalidInput);
                }
                continue;
            }
            "view" | "fields" | "keys" | "status_ids" => {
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

async fn command(routes: Routes, method: &'static str, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let mut command_id = None;
    let result = async {
        if parts.uri.query().is_some() {
            return Err(Error::InvalidInput.into());
        }
        let token = bearer(&parts.headers)?;
        if field(&parts.headers, "content-encoding")?
            .is_some_and(|value| !value.eq_ignore_ascii_case("identity"))
        {
            return Ok(refuse(
                &routes,
                &parts.extensions,
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "UNSUPPORTED_ENCODING",
                json!({}),
                None,
                "rejected",
            ));
        }
        let Ok(bytes) = to_bytes(body, 256 * 1024).await else {
            return Ok(refuse(
                &routes,
                &parts.extensions,
                StatusCode::PAYLOAD_TOO_LARGE,
                "PAYLOAD_TOO_LARGE",
                json!({}),
                None,
                "rejected",
            ));
        };
        if decoded_json_charge(&bytes, 2 * 1024 * 1024).is_err() {
            return Ok(refuse(
                &routes,
                &parts.extensions,
                StatusCode::PAYLOAD_TOO_LARGE,
                "PAYLOAD_TOO_LARGE",
                json!({}),
                None,
                "rejected",
            ));
        }
        let StrictJson(args) = serde_json::from_slice(&bytes).map_err(|_| Error::InvalidInput)?;
        let mut args = args.as_object().cloned().ok_or(Error::InvalidInput)?;
        let project = args.remove("project_id");
        let pid = project
            .as_ref()
            .map(|id| {
                id.as_str()
                    .filter(|s| identifier_valid(s))
                    .ok_or(Error::InvalidInput)
            })
            .transpose()?;
        if (method == "project_create") != pid.is_none() {
            return Err(Error::InvalidInput.into());
        }
        let body_id = args.remove("command_id");
        let body_id = body_id
            .as_ref()
            .map(|v| v.as_str().ok_or(Error::InvalidInput))
            .transpose()?;
        let head = field(&parts.headers, "checklist-command-id")?;
        let ids = (
            head.map(str::parse::<CommandId>).transpose()?,
            body_id.map(str::parse::<CommandId>).transpose()?,
        );
        if ids.0.zip(ids.1).is_some_and(|(a, b)| a != b) {
            return Err(Error::InvalidInput.into());
        }
        command_id = ids.0.or(ids.1);
        let wire = head.or(body_id).ok_or(Error::AdmissionRequired)?;
        // Keep compound expected revisions in the signed logical request.
        if let Some(tag) = field(&parts.headers, "if-match")? {
            if args.contains_key("if_match") || tag.len() > 128 {
                return Err(Error::InvalidInput.into());
            }
            let rev = tag
                .strip_prefix('"')
                .and_then(|t| t.strip_suffix('"'))
                .and_then(|t| t.split_once('-'))
                .and_then(|(revision, digest)| {
                    ((digest.len() == 64) && digest.bytes().all(|c| c.is_ascii_hexdigit()))
                        .then(|| revision.parse::<i64>().ok())
                        .flatten()
                })
                .ok_or(Error::InvalidInput)?;
            if rev < 1
                || args
                    .get("expected_revision")
                    .is_some_and(|v| v.as_i64() != Some(rev))
            {
                return Err(Error::InvalidInput.into());
            }
            args.entry("expected_revision").or_insert(json!(rev));
            args.insert("if_match".into(), json!(tag));
        } else if args.contains_key("if_match") {
            return Err(Error::InvalidInput.into());
        }
        let signature = owner_headers(&parts.headers)?;
        let receipt = routes
            .service
            .write_project_resource(
                token,
                method,
                pid,
                &Value::Object(args),
                Mutation {
                    command_id: wire,
                    admission: field(&parts.headers, "checklist-command-admission")?,
                    signature: signature.as_ref(),
                },
            )
            .await?;
        project_receipt(&routes, &parts.extensions, receipt, true)
    }
    .await;
    result.unwrap_or_else(|error| reject_auth(&routes, &parts.extensions, error, command_id))
}

async fn operation(routes: Routes, id: Uuid, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    let result = async {
        let token = bearer(&parts.headers)?;
        let receipt = routes.service.project_operation(token, id).await?;
        project_receipt(&routes, &parts.extensions, receipt, false)
    }
    .await;
    result.unwrap_or_else(|error| reject_auth(&routes, &parts.extensions, error, None))
}

fn project_receipt(
    routes: &Routes,
    ext: &Extensions,
    receipt: Receipt,
    admission: bool,
) -> Result<Response, AuthError> {
    let command_id = receipt.command_id.parse::<CommandId>()?;
    let (terminal, operation_id) = match receipt.outcome {
        ReceiptOutcome::Terminal(terminal) => (terminal, None),
        ReceiptOutcome::Operation(operation) => {
            let state = match operation.state {
                OperationState::Queued => "queued",
                OperationState::Running => "running",
                OperationState::Succeeded(body) => {
                    return terminal_response(
                        routes,
                        ext,
                        command_id,
                        Some(operation.id),
                        Terminal::Success(body),
                    );
                }
                OperationState::Failed(terminal) => {
                    return terminal_response(
                        routes,
                        ext,
                        command_id,
                        Some(operation.id),
                        terminal,
                    );
                }
                OperationState::Interrupted(reason) => {
                    let code = match reason {
                        Interruption::Interrupted => "OPERATION_INTERRUPTED",
                        Interruption::Restored => "OPERATION_RESTORED",
                    };
                    let outcome = if operation.outcome_unknown {
                        "unknown"
                    } else {
                        "rejected"
                    };
                    let response = refuse(
                        routes,
                        ext,
                        StatusCode::CONFLICT,
                        code,
                        json!({"operation_id":operation.id,
                        "recoverable":operation.recoverable}),
                        Some(command_id),
                        outcome,
                    );
                    return Ok(if response.status() == StatusCode::CONFLICT {
                        response
                    } else {
                        crate::registry::receipt_unavailable_response(&receipt.command_id)
                    });
                }
            };
            let data = json!({"command_id":receipt.command_id,"command_outcome":"accepted","operation_id":operation.id,
                "data":{"id":operation.id,"state":state,"revision":operation.revision}});
            let mut response = (routes.project)(ext, &data);
            if !response.status().is_success() {
                return Ok(crate::registry::receipt_unavailable_response(&receipt.command_id));
            }
            if admission {
                *response.status_mut() = StatusCode::ACCEPTED;
                response.headers_mut().insert(
                    header::LOCATION,
                    HeaderValue::from_str(&format!("/v1/operations/{}", operation.id))
                        .map_err(|_| Error::receipt_unavailable(&receipt.command_id, Error::Conflict))?,
                );
            }
            cache(&mut response, "no-store");
            return Ok(response);
        }
        _ => return Err(Error::receipt_unavailable(&receipt.command_id, Error::Conflict).into()),
    };
    terminal_response(routes, ext, command_id, operation_id, terminal)
}

fn terminal_response(
    routes: &Routes,
    ext: &Extensions,
    command_id: CommandId,
    operation_id: Option<Uuid>,
    terminal: Terminal,
) -> Result<Response, AuthError> {
    match terminal {
        Terminal::Success(ReceiptBody::Inline(data)) => {
            let mut wire = json!({"data":data,"command_id":command_id.as_uuid(),"command_outcome":"succeeded"});
            if let Some(operation_id) = operation_id {
                wire["operation_id"] = json!(operation_id);
            }
            let mut response = (routes.project)(ext, &wire);
            if !response.status().is_success() {
                return Ok(crate::registry::receipt_unavailable_response(&command_id.to_string()));
            }
            cache(&mut response, "no-store");
            Ok(response)
        }
        Terminal::Failure { code, body } => {
            let details = if let Some(ReceiptBody::Inline(data)) = body {
                data
            } else {
                json!({})
            };
            let mut wire = error_wire(&code, details, Some(command_id), "rejected");
            if let Some(operation_id) = operation_id {
                wire["operation_id"] = json!(operation_id);
            }
            let mut response = (routes.project)(ext, &wire);
            if !response.status().is_success() {
                return Ok(crate::registry::receipt_unavailable_response(&command_id.to_string()));
            }
            *response.status_mut() = rule_status(&code);
            cache(&mut response, "no-store");
            Ok(response)
        }
        _ => Err(Error::receipt_unavailable(&command_id.to_string(), Error::Conflict).into()),
    }
}

fn rule_status(code: &str) -> StatusCode {
    match code {
        "REVISION_REQUIRED" => StatusCode::PRECONDITION_REQUIRED,
        "REVISION_CONFLICT" => StatusCode::PRECONDITION_FAILED,
        "NOT_FOUND" => StatusCode::NOT_FOUND,
        "INVALID_INPUT" => StatusCode::BAD_REQUEST,
        "FORBIDDEN" | "HUMAN_CHANNEL_REQUIRED" | "POLICY_DENIED" => StatusCode::FORBIDDEN,
        "RESULT_TOO_LARGE" => StatusCode::PAYLOAD_TOO_LARGE,
        "CONTEXT_CHANGE_UNAVAILABLE" => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::CONFLICT,
    }
}

fn bearer(headers: &HeaderMap) -> Result<&str, AuthError> {
    field(headers, "authorization")?
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, secret)| {
            scheme.eq_ignore_ascii_case("bearer") && !secret.is_empty() && secret.len() <= 128
        })
        .map(|(_, value)| value)
        .ok_or(AuthError::Unauthenticated)
}

fn field<'a>(headers: &'a HeaderMap, name: &'static str) -> Result<Option<&'a str>, Error> {
    let mut values = headers.get_all(name).iter();
    let value = values
        .next()
        .map(HeaderValue::to_str)
        .transpose()
        .map_err(|_| Error::InvalidInput)?;
    if values.next().is_some() {
        return Err(Error::InvalidInput);
    }
    Ok(value)
}

fn reject_auth(
    routes: &Routes,
    ext: &Extensions,
    error: AuthError,
    id: Option<CommandId>,
) -> Response {
    if let AuthError::Store(Error::ReceiptUnavailable { command_id, .. }) = &error {
        return crate::registry::receipt_unavailable_response(command_id);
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
    refuse(routes, ext, status, error.code(), details, id, "unknown")
}

fn refuse(
    routes: &Routes,
    ext: &Extensions,
    status: StatusCode,
    code: &str,
    details: Value,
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
