use super::receipt::{Reply, project_receipt};
use super::{Routes, bearer, field, refuse, reject_auth};
use crate::base::receipt::ReceiptKind;
use crate::{
    base::limits::decoded_json_charge,
    identity::{StrictJson, owner_headers},
};
use axum::{
    body::to_bytes,
    extract::Request,
    http::{HeaderMap, StatusCode},
    response::Response,
};
use checklist_domain::identity::identifier_valid;
use checklist_store_admission::CommandId;
use checklist_store_core::Error;
use checklist_store_runtime::identity::Mutation;
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) async fn command(routes: Routes, method: &'static str, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let kind = ReceiptKind::of_method(method);
    let reply = Reply::new(routes.project, &parts.extensions, kind);
    let mut command_id = None;
    let result = async {
        if parts.uri.query().is_some() {
            return Err(Error::InvalidInput.into());
        }
        let token = bearer(&parts.headers)?;
        let bytes = match command_bytes(&parts.headers, body).await? {
            Ok(bytes) => bytes,
            Err((status, code)) => {
                return Ok(refuse(
                    routes.project,
                    &parts.extensions,
                    status,
                    (code, json!({})),
                    None,
                    "rejected",
                ));
            }
        };
        let StrictJson(args) = serde_json::from_slice(&bytes).map_err(|_| Error::InvalidInput)?;
        let mut args = args.as_object().cloned().ok_or(Error::InvalidInput)?;
        let project = args.remove("project_id");
        let pid = project_id(method, project.as_ref())?;
        let body_id = args.remove("command_id");
        let body_id = body_id
            .as_ref()
            .map(|v| v.as_str().ok_or(Error::InvalidInput))
            .transpose()?;
        let head = field(&parts.headers, "checklist-command-id")?;
        command_id = matching_command_id(head, body_id)?;
        let wire = head.or(body_id).ok_or(Error::AdmissionRequired)?;
        apply_revision_tag(&parts.headers, &mut args)?;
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
        project_receipt(&reply, receipt, true)
    }
    .await;
    result.unwrap_or_else(|error| reject_auth(&reply, error, command_id))
}

pub(super) async fn operation(routes: Routes, id: Uuid, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    let reply = Reply::new(routes.project, &parts.extensions, ReceiptKind::Command);
    let result = async {
        let token = bearer(&parts.headers)?;
        let receipt = routes.service.project_operation(token, id).await?;
        project_receipt(&reply, receipt, false)
    }
    .await;
    result.unwrap_or_else(|error| reject_auth(&reply, error, None))
}

fn project_id<'a>(method: &str, project: Option<&'a Value>) -> Result<Option<&'a str>, Error> {
    let id = project
        .map(|id| {
            id.as_str()
                .filter(|s| identifier_valid(s))
                .ok_or(Error::InvalidInput)
        })
        .transpose()?;
    if (method == "project_create") != id.is_none() {
        return Err(Error::InvalidInput);
    }
    Ok(id)
}

fn matching_command_id(head: Option<&str>, body: Option<&str>) -> Result<Option<CommandId>, Error> {
    let head = head.map(str::parse::<CommandId>).transpose()?;
    let body = body.map(str::parse::<CommandId>).transpose()?;
    if head.zip(body).is_some_and(|(a, b)| a != b) {
        return Err(Error::InvalidInput);
    }
    Ok(head.or(body))
}

async fn command_bytes(
    headers: &HeaderMap,
    body: axum::body::Body,
) -> Result<Result<axum::body::Bytes, (StatusCode, &'static str)>, Error> {
    if field(headers, "content-encoding")?
        .is_some_and(|value| !value.eq_ignore_ascii_case("identity"))
    {
        return Ok(Err((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "UNSUPPORTED_ENCODING",
        )));
    }
    let too_large = (StatusCode::PAYLOAD_TOO_LARGE, "PAYLOAD_TOO_LARGE");
    let Ok(bytes) = to_bytes(body, 256 * 1024).await else {
        return Ok(Err(too_large));
    };
    if decoded_json_charge(&bytes, 2 * 1024 * 1024).is_err() {
        return Ok(Err(too_large));
    }
    Ok(Ok(bytes))
}

fn apply_revision_tag(
    headers: &HeaderMap,
    args: &mut serde_json::Map<String, Value>,
) -> Result<(), Error> {
    // Keep compound expected revisions in the signed logical request.
    if let Some(tag) = field(headers, "if-match")? {
        if args.contains_key("if_match") || tag.len() > 128 {
            return Err(Error::InvalidInput);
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
            return Err(Error::InvalidInput);
        }
        args.entry("expected_revision").or_insert(json!(rev));
        args.insert("if_match".into(), json!(tag));
    } else if args.contains_key("if_match") {
        return Err(Error::InvalidInput);
    }
    Ok(())
}
