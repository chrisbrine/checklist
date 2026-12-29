//! Registration fragment for project_settings_get and the owner switch save.

mod read;
mod reply;

use crate::base::receipt::ReceiptKind;
use crate::identity::{ProjectResponse, owner_headers};
use crate::identity::{bearer, field};
use axum::{
    Router,
    body::to_bytes,
    extract::{Request, State},
    http::{Extensions, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use checklist_domain::{identity::identifier_valid, owner_settings_slice::Policy};
use checklist_store_admission::{CommandId, ReceiptBody, ReceiptOutcome, Terminal};
use checklist_store_core::{AuthError, Error};
use checklist_store_owner_service::owner_settings_slice::{ContextPatch, Decision, SettingsPatch};
use checklist_store_runtime::{
    identity::{IdentityService, Mutation},
    owner_settings_slice as settings,
    owner_settings_slice::Save,
};
use reply::{auth_error, cache_control, refusal, save_receipt, tag_revision};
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
        .route(SETTINGS_PATH, get(read::read))
        .route(SAVE_PATH, post(save))
        .with_state(Routes {
            identity,
            project,
            extended,
        })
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
                    routes.project,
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
                routes.project,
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
        save_receipt(routes.project, &parts.extensions, receipt, command_id)
    }
    .await;
    result.unwrap_or_else(|error| {
        auth_error(routes.project, &parts.extensions, error, command_id, true)
    })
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
    // Reject duplicate keys at every depth, including inside dynamic Value fields
    // such as work_health_settings.
    let args: SaveArgs =
        checklist_domain::json_input::decode_unique(bytes).map_err(|_| Error::InvalidInput)?;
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

#[cfg(test)]
mod receipt_tests;
