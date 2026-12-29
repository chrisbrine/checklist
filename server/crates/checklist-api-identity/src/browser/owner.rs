//! Private owner writes, available only through the verified browser ingress.

mod receipt;

use crate::{base::communication_input::decode_command_args, browser::BrowserApi, identity::field};
use axum::{
    Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode},
    response::Response,
    routing::post,
};
use checklist_domain::{
    browser_write::{
        BrowserAction, CHALLENGE_PATH, COMMAND_PREFIX, command_body_limit, command_method,
        is_owner_challenge_method, is_owner_read_path, optional_command_id,
        owner_http_write_method,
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
use serde_json::{Value, value::RawValue};
use uuid::Uuid;

const PRIVATE_OVERHEAD: usize = 4096;

pub fn owner_route(method: &Method, path: &str) -> bool {
    (*method == Method::POST
        && (path == CHALLENGE_PATH
            || command_method(path).is_some()
            || owner_http_write_method(path).is_some()))
        || (*method == Method::GET && is_owner_read_path(path))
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
    let (parts, body) = request.into_parts();
    handle(&api, &parts, body)
        .await
        .unwrap_or_else(|error| api.reject_in(&parts.extensions, error))
}

async fn handle(
    api: &BrowserApi,
    parts: &axum::http::request::Parts,
    body: axum::body::Body,
) -> Result<Response, AuthError> {
    let reader = browser_request(api, &parts.headers)?;
    let path_action = BrowserAction::path(parts.uri.path());
    let proof = path_action
        .map(|_| ProofHeaders::parse(&parts.headers))
        .transpose()
        .map_err(|_| Error::OwnerProofRefused)?;
    let bytes = read_body(parts, body, path_action).await?;
    let (method, wire) = input(path_action, &bytes)?;
    let chosen = command_id(wire.command_id.as_deref(), path_action.is_none())?;
    let normalized = normalize_wire_args(&method, wire.args)?;
    let intent = BrowserOwnerIntent {
        method: &method,
        project: wire.project_id.as_deref(),
        command_id: chosen,
        args: &normalized,
    };
    submit_owner_intent(api, &parts.extensions, &reader, proof, intent, &normalized).await
}

fn normalize_wire_args(method: &str, raw_args: &RawValue) -> Result<Value, Error> {
    if BrowserAction::from_method(method).is_some() {
        Ok(decode_command_args(method, raw_args.get().as_bytes())?
            .normalized()
            .clone())
    } else {
        serde_json::from_str(raw_args.get()).map_err(|_| Error::InvalidInput)
    }
}

async fn submit_owner_intent(
    api: &BrowserApi,
    extensions: &axum::http::Extensions,
    reader: &BrowserRequest,
    proof: Option<ProofHeaders<'_>>,
    intent: BrowserOwnerIntent<'_>,
    normalized: &Value,
) -> Result<Response, AuthError> {
    let identity = api.identity.access_handle();
    let Some(proof) = proof else {
        let challenge = identity.browser_owner_challenge(reader, intent).await?;
        let data = serde_json::to_value(challenge).map_err(|_| Error::Conflict)?;
        return Ok(api.json_status(extensions, StatusCode::OK, &data));
    };
    let action = BrowserAction::from_method(intent.method).ok_or(Error::InvalidInput)?;
    let project = intent.project.ok_or(Error::InvalidInput)?.to_owned();
    let result_project = project.clone();
    let args = normalized.clone();
    let submission = BrowserOwnerSubmission {
        intent,
        admission: proof.admission,
        challenge_id: proof.challenge_id,
        signature: proof.signature,
    };
    let result = identity
        .submit_browser_owner(reader, submission, move |db, owner| {
            let (project, args) = (project.clone(), args.clone());
            Box::pin(async move {
                apply(db, action.method(), &project, &args, Author::Owner(&owner)).await
            })
        })
        .await?;
    let (status, data) = receipt::response(result, action, &result_project)?;
    Ok(api.json_status(extensions, status, &data))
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
    let limit = path.map_or(
        checklist_domain::browser_write::LARGE_COMMAND_BODY_LIMIT,
        BrowserAction::body_limit,
    );
    to_bytes(body, limit + PRIVATE_OVERHEAD)
        .await
        .map_err(|_| Error::ResultTooLarge)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWriteInput<'a> {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(borrow)]
    args: &'a RawValue,
    #[serde(default, deserialize_with = "optional_command_id")]
    command_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawChallengeInput<'a> {
    method: String,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(borrow)]
    args: &'a RawValue,
    #[serde(default, deserialize_with = "optional_command_id")]
    command_id: Option<String>,
}

fn input<'a>(
    path: Option<BrowserAction>,
    bytes: &'a [u8],
) -> Result<(String, RawWriteInput<'a>), Error> {
    let (method, input) = match path {
        Some(action) => (
            action.method().to_owned(),
            json_input::decode_unique(bytes).map_err(|_| Error::InvalidInput)?,
        ),
        None => {
            let RawChallengeInput {
                method,
                project_id,
                args,
                command_id,
            } = json_input::decode_unique(bytes).map_err(|_| Error::InvalidInput)?;
            if !is_owner_challenge_method(&method) {
                return Err(Error::CapabilityForbidden);
            }
            (
                method,
                RawWriteInput {
                    project_id,
                    args,
                    command_id,
                },
            )
        }
    };
    if bytes.len() > command_body_limit(&method) + PRIVATE_OVERHEAD {
        return Err(Error::ResultTooLarge);
    }
    Ok((method, input))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_owner_args_preserve_exact_numeric_tokens_without_reserialization() {
        let body_a = br#"{"project_id":"proj-1","args":{"body":"note","content":{"x":18446744073709551616,"scale":1.2300e+03}}}"#;
        let body_b = br#"{"project_id":"proj-1","args":{"body":"note","content":{"x":18446744073709551617,"scale":1.2300e+03}}}"#;
        let (method_a, wire_a) = input(Some(BrowserAction::MessageSend), body_a).unwrap();
        let (method_b, wire_b) = input(Some(BrowserAction::MessageSend), body_b).unwrap();
        let norm_a = normalize_wire_args(&method_a, wire_a.args).unwrap();
        let norm_b = normalize_wire_args(&method_b, wire_b.args).unwrap();
        assert_eq!(
            norm_a["content"],
            serde_json::json!("{\"scale\":1230,\"x\":18446744073709551616}")
        );
        assert_eq!(
            norm_b["content"],
            serde_json::json!("{\"scale\":1230,\"x\":18446744073709551617}")
        );
        assert_ne!(norm_a, norm_b);

        // Duplicate keys inside raw args are rejected at decode_unique time.
        let dup = br#"{"project_id":"proj-1","args":{"body":"a","body":"b"}}"#;
        assert!(input(Some(BrowserAction::MessageSend), dup).is_err());
    }
}
