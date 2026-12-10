use super::{Action, Failure, Read, scalar_header};
use crate::identity::StrictJson;
use axum::{
    body::{Body, to_bytes},
    http::{StatusCode, header, request::Parts},
};
use checklist_domain::identity::identifier_valid;
use checklist_object_operations::versions::{Error as ObjectsError, MAX_RANGE_BYTES};
use checklist_store_admission::{CommandId, ReceiptBody};
use checklist_store_core::Error;
use serde_json::{Map, Value, json};

pub(super) fn set_broker_read_mode(read: &mut Read, bounded: bool, stream_whole: bool) {
    if stream_whole {
        read.stream_whole = true;
    } else if bounded {
        (read.offset, read.length) = (Some(0), Some(MAX_RANGE_BYTES));
    }
}

pub(super) async fn command_input<'a>(
    action: &Action,
    parts: &'a Parts,
    body: Body,
) -> Result<(std::borrow::Cow<'a, str>, CommandId, String, Value), Failure> {
    if parts.uri.query().is_some()
        || scalar_header(&parts.headers, header::CONTENT_TYPE.as_str())?
            .and_then(|value| value.split(';').next())
            .map(str::trim)
            != Some("application/json")
    {
        return Err(Failure::invalid());
    }
    let bytes = to_bytes(body, 64 * 1024)
        .await
        .map_err(|_| Failure::new(StatusCode::PAYLOAD_TOO_LARGE, "PAYLOAD_TOO_LARGE"))?;
    let StrictJson(args) = serde_json::from_slice(&bytes).map_err(|_| Failure::invalid())?;
    let mut args = args.as_object().cloned().ok_or_else(Failure::invalid)?;
    let body_command = optional_string(&mut args, "command_id")?;
    let head_command = scalar_header(&parts.headers, "checklist-command-id")?;
    let parse = |value: &str| value.parse::<CommandId>().map_err(Failure::from);
    if let (Some(head), Some(body)) = (head_command, body_command.as_deref())
        && parse(head)? != parse(body)?
    {
        return Err(Failure::invalid());
    }
    let command_wire = head_command
        .map(std::borrow::Cow::Borrowed)
        .or(body_command.map(std::borrow::Cow::Owned))
        .ok_or(Error::AdmissionRequired)?;
    let command = parse(&command_wire)?;
    let body_project = optional_string(&mut args, "project_id")?;
    let project = match action {
        Action::Reserve(project) | Action::Commit(project, _) => {
            if body_project
                .as_ref()
                .is_some_and(|declared| declared != project)
            {
                return Err(Failure::invalid());
            }
            project
        }
        _ => body_project.as_ref().ok_or_else(Failure::invalid)?,
    };
    if !identifier_valid(project) {
        return Err(Failure::invalid());
    }

    let normalized = match action {
        Action::Commit(_, upload) => {
            let body_id = optional_string(&mut args, "upload_id")?;
            if !args.is_empty()
                || body_id
                    .as_deref()
                    .is_some_and(|id| id != upload.to_string())
            {
                return Err(Failure::invalid());
            }
            json!({ "upload_id": upload })
        }
        _ => Value::Object(args),
    };
    Ok((command_wire, command, project.to_owned(), normalized))
}

fn optional_string(args: &mut Map<String, Value>, field: &str) -> Result<Option<String>, Failure> {
    args.remove(field)
        .map(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .ok_or_else(Failure::invalid)
        })
        .transpose()
}

pub(super) fn write_failure(error: ObjectsError) -> (String, Option<ReceiptBody>) {
    let fault = Failure::from(error);
    (
        fault.code,
        Some(ReceiptBody::Inline(json!({
            "status": fault.status.as_u16(), "details": fault.details
        }))),
    )
}
