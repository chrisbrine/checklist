//! Private owner writes, available only through the verified browser ingress.

mod receipt;

use crate::{
    base::communication_input::decode_command_args,
    browser::{BrowserApi, reject},
    identity::field,
};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, Method},
    response::{IntoResponse, Response},
    routing::post,
};
use checklist_domain::{
    browser_write::{
        BrowserAction, CHALLENGE_PATH, COMMAND_PREFIX, WriteInput, optional_command_id,
    },
    identity::Signature,
    json_input,
};
use checklist_store_admission::CommandId;
use checklist_store_core::{AuthError, Error};
use checklist_store_identity::browser::{BrowserOwnerIntent, BrowserOwnerSubmission};
use checklist_store_runtime::{
    communication::{Author, apply},
    identity::BrowserRequest,
};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

const PRIVATE_OVERHEAD: usize = 4096;

pub fn owner_route(method: &Method, path: &str) -> bool {
    *method == Method::POST && (path == CHALLENGE_PATH || BrowserAction::path(path).is_some())
}

pub(super) fn router() -> Router<BrowserApi> {
    let mut router = Router::new().route(CHALLENGE_PATH, post(dispatch));
    for action in BrowserAction::ALL {
        let path = format!("{COMMAND_PREFIX}{}", action.method());
        router = router.route(&path, post(dispatch));
    }
    router
}

async fn dispatch(State(api): State<BrowserApi>, request: Request) -> Response {
    handle(&api, request).await.unwrap_or_else(reject)
}

async fn handle(api: &BrowserApi, request: Request) -> Result<Response, AuthError> {
    let (parts, body) = request.into_parts();
    let reader = browser_request(api, &parts.headers)?;
    let path_action = BrowserAction::path(parts.uri.path());
    let proof = path_action
        .map(|_| ProofHeaders::parse(&parts.headers))
        .transpose()
        .map_err(|_| Error::OwnerProofRefused)?;
    let bytes = read_body(&parts, body, path_action).await?;
    let (action, wire) = input(path_action, &bytes)?;
    let chosen = command_id(wire.command_id.as_deref(), path_action.is_none())?;
    let args = serde_json::to_vec(&wire.args).map_err(|_| Error::InvalidInput)?;
    let args = decode_command_args(action.method(), &args)?;
    let intent = BrowserOwnerIntent {
        action,
        project: &wire.project_id,
        command_id: chosen,
        args: args.normalized(),
    };
    let identity = api.identity.access_handle();
    let Some(proof) = proof else {
        let challenge = identity.browser_owner_challenge(&reader, intent).await?;
        return Ok(output(Json(challenge).into_response()));
    };
    let submission = BrowserOwnerSubmission {
        intent,
        admission: proof.admission,
        challenge_id: proof.challenge_id,
        signature: proof.signature,
    };
    let project = wire.project_id.clone();
    let normalized = args.normalized().clone();
    let result = identity
        .submit_browser_owner(&reader, submission, move |db, owner| {
            let project = project.clone();
            let args = normalized.clone();
            Box::pin(async move {
                apply(db, action.method(), &project, &args, Author::Owner(&owner)).await
            })
        })
        .await?;
    Ok(output(receipt::response(result, action, &wire.project_id)?))
}

fn browser_request(api: &BrowserApi, headers: &HeaderMap) -> Result<BrowserRequest, AuthError> {
    api.reader(headers).map_err(|error| {
        if matches!(error, AuthError::Unauthenticated) && headers.contains_key("authorization") {
            Error::OwnerProofRefused.into()
        } else {
            error
        }
    })
}

async fn read_body(
    parts: &axum::http::request::Parts,
    body: axum::body::Body,
    path: Option<BrowserAction>,
) -> Result<axum::body::Bytes, Error> {
    if parts.uri.query().is_some()
        || field(&parts.headers, "content-type")? != Some("application/json")
    {
        return Err(Error::InvalidInput);
    }
    let limit = path.unwrap_or(BrowserAction::MessageSend).body_limit();
    to_bytes(body, limit + PRIVATE_OVERHEAD)
        .await
        .map_err(|_| Error::ResultTooLarge)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChallengeInput {
    method: BrowserAction,
    project_id: String,
    args: Value,
    #[serde(default, deserialize_with = "optional_command_id")]
    command_id: Option<String>,
}

fn input(path: Option<BrowserAction>, bytes: &[u8]) -> Result<(BrowserAction, WriteInput), Error> {
    let (action, input) = match path {
        Some(action) => (
            action,
            json_input::decode_unique(bytes).map_err(|_| Error::InvalidInput)?,
        ),
        None => {
            let ChallengeInput {
                method,
                project_id,
                args,
                command_id,
            } = json_input::decode_unique(bytes).map_err(|_| Error::InvalidInput)?;
            (
                method,
                WriteInput {
                    project_id,
                    args,
                    command_id,
                },
            )
        }
    };
    if bytes.len() > action.body_limit() + PRIVATE_OVERHEAD {
        return Err(Error::ResultTooLarge);
    }
    Ok((action, input))
}

fn command_id(value: Option<&str>, mint: bool) -> Result<CommandId, Error> {
    match value {
        None if mint => Ok(CommandId::generate()),
        Some(value) if checklist_domain::identity::browser_issuer_valid(value) => value.parse(),
        _ => Err(Error::InvalidInput),
    }
}

struct ProofHeaders<'a> {
    admission: &'a str,
    challenge_id: Uuid,
    signature: Signature,
}

impl<'a> ProofHeaders<'a> {
    fn parse(headers: &'a HeaderMap) -> Result<Self, Error> {
        let required = |name| field(headers, name)?.ok_or(Error::OwnerProofRefused);
        Ok(Self {
            admission: required("checklist-command-admission")?,
            challenge_id: Uuid::parse_str(required("checklist-challenge-id")?)
                .map_err(|_| Error::OwnerProofRefused)?,
            signature: Signature::parse(required("checklist-signature")?)?,
        })
    }
}

fn output(mut response: Response) -> Response {
    response
        .extensions_mut()
        .insert(crate::base::BoundedRawOutput);
    crate::browser::harden(response)
}
