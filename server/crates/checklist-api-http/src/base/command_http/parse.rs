use super::Reply;
use crate::base::limits::decoded_json_charge;
use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, StatusCode, request::Parts},
    response::Response,
};
use checklist_api_base::{StrictJson, headers::single};
use checklist_domain::identity::identifier_valid;
use checklist_store_admission::CommandId;
use checklist_store_core::Error;
use serde_json::{Map, Value, json};

/// Validate header vs body `command_id` without requiring one to be present.
pub(crate) fn match_command_ids<'a>(
    head: Option<&'a str>,
    body: Option<&'a str>,
) -> Result<(Option<&'a str>, Option<CommandId>), Error> {
    let parsed_head = head.map(str::parse::<CommandId>).transpose()?;
    let parsed_body = body.map(str::parse::<CommandId>).transpose()?;
    if parsed_head.zip(parsed_body).is_some_and(|(a, b)| a != b) {
        return Err(Error::InvalidInput);
    }
    Ok((head.or(body), parsed_head.or(parsed_body)))
}

/// Remove optional `command_id` from body args, reconcile with header, and update `command_id`.
pub(crate) fn resolve_command_id(
    header_id: Option<&str>,
    args: &mut Map<String, Value>,
    command_id: &mut Option<CommandId>,
) -> Result<Option<String>, Error> {
    let from_body = args.remove("command_id");
    let body_str = from_body
        .as_ref()
        .map(|v| v.as_str().ok_or(Error::InvalidInput))
        .transpose()?;
    let (wire_id, resolved_id) = match match_command_ids(header_id, body_str) {
        Ok(pair) => pair,
        Err(err) => {
            *command_id = None;
            return Err(err);
        }
    };
    *command_id = resolved_id;
    Ok(wire_id.map(str::to_owned))
}

pub(crate) enum ParsedWrite<'a> {
    Ready(&'a str, String, String, Map<String, Value>),
    Refused(Response),
}

/// Shared write-command ingress: bearer token, query guard, bounded JSON body, project ID and required command ID.
pub(crate) async fn parse_write_command<'a>(
    reply: &Reply<'_>,
    parts: &'a Parts,
    body: Body,
    (wire_limit, decoded_limit): (usize, usize),
    command_id: &mut Option<CommandId>,
) -> Result<ParsedWrite<'a>, Error> {
    let access = crate::identity::bearer(&parts.headers)?;
    let header_id = single(&parts.headers, "checklist-command-id")?;
    *command_id = header_id.map(str::parse::<CommandId>).transpose()?;
    if parts.uri.query().is_some() {
        return Err(Error::InvalidInput);
    }
    let mut args = match read_command_object(&parts.headers, body, wire_limit, decoded_limit).await?
    {
        Ok(args) => args,
        Err((status, code)) => {
            return Ok(ParsedWrite::Refused(reply.refuse(
                status,
                (code, json!({})),
                *command_id,
                "unknown",
            )));
        }
    };
    let project = take_project_id(&mut args)?;
    let wire = resolve_command_id(header_id, &mut args, command_id)?
        .ok_or(Error::AdmissionRequired)?;
    Ok(ParsedWrite::Ready(access, project, wire, args))
}

/// Read and strictly decode a bounded JSON object command body after checking `Content-Encoding`.
pub(crate) async fn read_command_object(
    headers: &HeaderMap,
    body: Body,
    wire_limit: usize,
    decoded_limit: usize,
) -> Result<Result<Map<String, Value>, (StatusCode, &'static str)>, Error> {
    if single(headers, "content-encoding")?
        .is_some_and(|value| !value.trim().eq_ignore_ascii_case("identity"))
    {
        return Ok(Err((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "UNSUPPORTED_ENCODING",
        )));
    }
    let too_large = (StatusCode::PAYLOAD_TOO_LARGE, "PAYLOAD_TOO_LARGE");
    let Ok(bytes) = to_bytes(body, wire_limit).await else {
        return Ok(Err(too_large));
    };
    if decoded_json_charge(&bytes, decoded_limit).is_err() {
        return Ok(Err(too_large));
    }
    let StrictJson(Value::Object(args)) =
        serde_json::from_slice(&bytes).map_err(|_| Error::InvalidInput)?
    else {
        return Err(Error::InvalidInput);
    };
    Ok(Ok(args))
}

/// Extract and validate a required `project_id` string field from JSON args.
pub(crate) fn take_project_id(args: &mut Map<String, Value>) -> Result<String, Error> {
    match args.remove("project_id") {
        Some(Value::String(id)) if identifier_valid(&id) => Ok(id),
        _ => Err(Error::InvalidInput),
    }
}
