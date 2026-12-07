//! Registration fragment for project_settings_get and the owner switch save.

use crate::identity::{ProjectResponse, owner_headers};
use crate::identity::{bearer, field};
use axum::{
    Router,
    body::to_bytes,
    extract::{Path, Query, Request, State},
    http::{Extensions, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use checklist_domain::{
    identity::{Audience, identifier_valid},
    owner_settings_slice::{Policy, REVISION_CONFLICT},
};
use checklist_store_admission::{CommandId, ReceiptBody, ReceiptOutcome, Terminal};
use checklist_store_core::{AuthError, Error};
use checklist_store_owner_service::owner_settings_slice::{
    ContextPatch, Decision, SettingsPatch, View, view,
};
use checklist_store_runtime::{
    identity::{IdentityService, Mutation},
    owner_settings_slice as settings,
    owner_settings_slice::Save,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

pub const SETTINGS_PATH: &str = "/v1/projects/{project_id}/settings";
pub const SAVE_PATH: &str = "/v1/commands/project_settings_save";
const BODY_BYTES: usize = 8 * 1024;
const MAX_EXACT_JSON_INTEGER: i64 = 9_007_199_254_740_991;

#[derive(Clone)]
struct Routes {
    identity: Arc<IdentityService>,
    project: ProjectResponse,
    extended: bool,
}

pub fn router(identity: Arc<IdentityService>, project: ProjectResponse) -> Router {
    settings_router(identity, project, false)
}

pub fn application_router(identity: Arc<IdentityService>, project: ProjectResponse) -> Router {
    settings_router(identity, project, true)
}

fn settings_router(
    identity: Arc<IdentityService>,
    project: ProjectResponse,
    extended: bool,
) -> Router {
    Router::new()
        .route(SETTINGS_PATH, get(read))
        .route(SAVE_PATH, post(save))
        .with_state(Routes {
            identity,
            project,
            extended,
        })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    // Swift accepts this optional argument and still reads current settings.
    #[serde(rename = "revision")]
    _revision: Option<i64>,
}

async fn read(
    State(routes): State<Routes>,
    Path(project): Path<String>,
    query: Result<Query<ReadArgs>, axum::extract::rejection::QueryRejection>,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let result = async {
        if query.is_err() || !identifier_valid(&project) {
            return Err(Error::InvalidInput.into());
        }
        let access = bearer(&parts.headers)?;
        let conditional = field(&parts.headers, "if-none-match")?;
        let view = if routes.extended && access.starts_with("owner.access.") {
            read_owner_settings(&routes.identity, access, &project).await?
        } else {
            settings::read(&routes.identity, access, &project).await?
        };
        let mut response = if conditional.is_some_and(|tags| {
            tags.split(',')
                .map(str::trim)
                .any(|tag| tag.strip_prefix("W/").unwrap_or(tag) == view.etag)
        }) {
            StatusCode::NOT_MODIFIED.into_response()
        } else {
            let data = if routes.extended {
                view.projection()
            } else {
                json!(view.data)
            };
            (routes.project)(&parts.extensions, &json!({"data":data}))
        };
        if response.status().is_success() || response.status() == StatusCode::NOT_MODIFIED {
            response.headers_mut().insert(
                header::ETAG,
                HeaderValue::from_str(&view.etag).expect("ASCII settings tag"),
            );
            cache_control(&mut response, "private, no-cache");
        }
        Ok(response)
    }
    .await;
    result.unwrap_or_else(|error| auth_error(&routes, &parts.extensions, error, None, false))
}

async fn read_owner_settings(
    identity: &IdentityService,
    access: &str,
    project: &str,
) -> Result<View, AuthError> {
    let (mut tx, subject) = identity.scoped_snapshot(access, Audience::Owner).await?;
    let settings =
        view(&mut tx, project, subject.issuer_id())
            .await
            .map_err(|error| match error {
                Error::NotFound => Error::Unauthorized,
                other => other,
            })?;
    tx.commit().await.map_err(Error::from)?;
    Ok(settings)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveArgs {
    project_id: String,
    command_id: Option<String>,
    expected_revision: Option<i64>,
    policy: Option<Policy>,
    mode: Option<ApplyMode>,
    reason: Option<String>,
    ticket_cleanup: Option<checklist_domain::retention_records::ClosedPolicy>,
    work_health_settings: Option<Value>,
    brief: Option<String>,
    pinned_decisions: Option<Vec<Decision>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ApplyMode {
    FutureAttempts,
}

async fn save(State(routes): State<Routes>, request: Request) -> Response {
    if routes.extended
        && bearer(request.headers()).is_ok_and(|token| token.starts_with("agent.access."))
    {
        return crate::projects::agent_settings_command(routes.identity, routes.project, request)
            .await;
    }
    save_owner(routes, request).await
}

async fn save_owner(routes: Routes, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let mut command_id = None;
    let result = async {
        let access = bearer(&parts.headers)?;
        if parts.uri.query().is_some() {
            return Err(Error::InvalidInput.into());
        }
        let limit = if routes.extended {
            256 * 1024
        } else {
            BODY_BYTES
        };
        let bytes = match to_bytes(body, limit).await {
            Ok(bytes) => bytes,
            Err(_) => {
                return Ok(refusal(
                    &routes,
                    &parts.extensions,
                    StatusCode::PAYLOAD_TOO_LARGE,
                    ("PAYLOAD_TOO_LARGE", json!({})),
                    None,
                    "rejected",
                ));
            }
        };
        let args = decode_save_args(&bytes, routes.extended)?;
        let (wire_id, id) = save_command_id(&parts.headers, args.command_id.as_deref())?;
        command_id = id;
        let if_match = field(&parts.headers, "if-match")?.map(|tag| tag.trim_matches([' ', '\t']));
        let Some(expected_revision) = save_revision(args.expected_revision, if_match)? else {
            return Ok(refusal(
                &routes,
                &parts.extensions,
                StatusCode::PRECONDITION_REQUIRED,
                ("REVISION_REQUIRED", json!({})),
                command_id,
                "rejected",
            ));
        };
        let receipt = submit_save(
            &routes,
            &parts.headers,
            access,
            args,
            (wire_id, expected_revision, if_match),
        )
        .await?;
        save_receipt(&routes, &parts.extensions, receipt, command_id)
    }
    .await;
    result.unwrap_or_else(|error| auth_error(&routes, &parts.extensions, error, command_id, true))
}

fn save_command_id<'a>(
    headers: &'a axum::http::HeaderMap,
    body_id: Option<&str>,
) -> Result<(Option<&'a str>, Option<CommandId>), Error> {
    let wire_id = field(headers, "checklist-command-id")?;
    let head = wire_id.map(str::parse::<CommandId>).transpose()?;
    let body = body_id.map(str::parse::<CommandId>).transpose()?;
    if head.zip(body).is_some_and(|(a, b)| a != b) {
        return Err(Error::InvalidInput);
    }
    Ok((wire_id, head.or(body)))
}

fn decode_save_args(bytes: &[u8], extended: bool) -> Result<SaveArgs, Error> {
    // The closed structs reject repeated and unknown keys at both levels.
    let args: SaveArgs = serde_json::from_slice(bytes).map_err(|_| Error::InvalidInput)?;
    if !identifier_valid(&args.project_id)
        || !extended && (args.brief.is_some() || args.pinned_decisions.is_some())
        || args
            .reason
            .as_ref()
            .is_some_and(|reason| reason.len() > 2000)
    {
        return Err(Error::InvalidInput);
    }
    Ok(args)
}

fn save_revision(body: Option<i64>, if_match: Option<&str>) -> Result<Option<i64>, Error> {
    let tagged = if_match.map(tag_revision).transpose()?;
    let selected = body.or(tagged);
    if tagged.zip(body).is_some_and(|(tag, body)| tag != body)
        || selected.is_some_and(|value| !(1..=MAX_EXACT_JSON_INTEGER).contains(&value))
    {
        return Err(Error::InvalidInput);
    }
    Ok(selected)
}

async fn submit_save(
    routes: &Routes,
    headers: &axum::http::HeaderMap,
    access: &str,
    args: SaveArgs,
    (wire_id, expected_revision, if_match): (Option<&str>, i64, Option<&str>),
) -> Result<checklist_store_admission::Receipt, AuthError> {
    let signature = owner_headers(headers)?;
    settings::save_with_settings(
        &routes.identity,
        access,
        Save {
            project: &args.project_id,
            mutation: Mutation {
                command_id: wire_id
                    .or(args.command_id.as_deref())
                    .ok_or(Error::AdmissionRequired)?,
                admission: field(headers, "checklist-command-admission")?,
                signature: signature.as_ref(),
            },
            expected_revision,
            if_match,
            policy: args.policy,
            reason: args.reason.as_deref(),
            explicit_mode: args.mode.is_some(),
        },
        SettingsPatch {
            ticket_cleanup: args.ticket_cleanup,
            work_health_settings: args.work_health_settings,
            context: ContextPatch {
                brief: args.brief,
                pinned_decisions: args.pinned_decisions,
            },
        },
    )
    .await
}

fn save_receipt(
    routes: &Routes,
    extensions: &Extensions,
    receipt: checklist_store_admission::Receipt,
    command_id: Option<CommandId>,
) -> Result<Response, AuthError> {
    match receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(data))) => {
            let mut response = (routes.project)(
                extensions,
                &json!({
                    "data":data,"command_id":receipt.command_id,"command_outcome":"succeeded",
                }),
            );
            if !response.status().is_success() {
                return Ok(crate::base::receipt_unavailable_response(
                    &receipt.command_id,
                ));
            }
            cache_control(&mut response, "no-store");
            Ok(response)
        }
        ReceiptOutcome::Terminal(Terminal::Failure {
            code,
            body: Some(ReceiptBody::Inline(details)),
        }) if code == REVISION_CONFLICT => Ok(refusal(
            routes,
            extensions,
            StatusCode::PRECONDITION_FAILED,
            (REVISION_CONFLICT, details),
            command_id,
            "rejected",
        )),
        _ => Err(Error::receipt_unavailable(&receipt.command_id, Error::Conflict).into()),
    }
}
fn tag_revision(tag: &str) -> Result<i64, Error> {
    let (number, digest) = tag
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .and_then(|s| s.split_once('-'))
        .ok_or(Error::InvalidInput)?;
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(Error::InvalidInput);
    }
    number.parse().map_err(|_| Error::InvalidInput)
}

fn auth_error(
    routes: &Routes,
    extensions: &Extensions,
    error: AuthError,
    id: Option<CommandId>,
    owner: bool,
) -> Response {
    if let AuthError::Store(Error::ReceiptUnavailable { command_id, .. }) = &error {
        return crate::base::receipt_unavailable_response(command_id);
    }
    let status = match &error {
        AuthError::Unauthenticated => StatusCode::UNAUTHORIZED,
        AuthError::Store(Error::InvalidInput) => StatusCode::BAD_REQUEST,
        AuthError::Store(Error::Unauthorized | Error::OwnerProofRefused) => StatusCode::FORBIDDEN,
        AuthError::Store(Error::NotFound) => StatusCode::NOT_FOUND,
        AuthError::Store(
            Error::AdmissionRequired | Error::Conflict | Error::IdempotencyConflict,
        ) => StatusCode::CONFLICT,
        AuthError::Store(Error::ResultExpired) => StatusCode::GONE,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    };
    let code = if owner && matches!(error, AuthError::Store(Error::Unauthorized)) {
        "HUMAN_CHANNEL_REQUIRED"
    } else {
        error.code()
    };
    // A pre-admission failure proves nothing about earlier transport attempts.
    let id = id.filter(|_| !matches!(error, AuthError::Store(Error::OwnerProofRefused)));
    refusal(routes, extensions, status, (code, json!({})), id, "unknown")
}

fn refusal(
    routes: &Routes,
    extensions: &Extensions,
    status: StatusCode,
    (code, details): (&str, Value),
    id: Option<CommandId>,
    outcome: &str,
) -> Response {
    let mut reply =
        json!({"error":{"code":code,"message":code,"details":details},"request_id":Uuid::new_v4()});
    if let Some(id) = id {
        reply["command_id"] = json!(id.as_uuid());
        reply["command_outcome"] = json!(outcome);
    }
    let mut response = (routes.project)(extensions, &reply);
    if response.status().is_success() {
        *response.status_mut() = status;
    } else if outcome == "rejected"
        && code == REVISION_CONFLICT
        && let Some(id) = id
    {
        return crate::base::receipt_unavailable_response(&id.to_string());
    }
    cache_control(&mut response, "no-store");
    response
}

fn cache_control(response: &mut Response, value: &'static str) {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static(value));
}
