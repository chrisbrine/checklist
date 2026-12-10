use crate::{
    Error, REQUEST_TIME,
    http::{read_command_reply, read_success, with_json},
};
use reqwest::{RequestBuilder, header::HeaderValue};
use serde::Deserialize;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use uuid::Uuid;

/// A command body and its send history. Keep both for an exact replay.
pub struct CommandRequest {
    args: Value,
    id_in_body: bool,
    sent: AtomicBool,
}

impl CommandRequest {
    pub fn new(args: Value, id_in_body: bool) -> Self {
        Self {
            args,
            id_in_body,
            sent: AtomicBool::new(false),
        }
    }

    pub async fn send(
        &self,
        request: RequestBuilder,
        command: Uuid,
        admission_proof: &str,
    ) -> Result<Value, Error> {
        let mut proof = HeaderValue::from_str(admission_proof)
            .map_err(|_| Error::Protocol("invalid server command admission"))?;
        proof.set_sensitive(true);
        let mut request = request.header("checklist-command-admission", proof);
        let mut args = self.args.clone();
        if self.id_in_body {
            args["command_id"] = serde_json::json!(command);
        } else {
            request = request.header("checklist-command-id", command.to_string());
        }
        let request = with_json(request, &args)?;
        let replay = self.sent.swap(true, Ordering::Relaxed);
        match read_command_reply(request).await {
            Ok(value) if known_outcome(&value, command).is_some() => Ok(value),
            Ok(value)
                if !replay && value.get("command_id").is_none() && value["error"].is_object() =>
            {
                Ok(value)
            }
            Err(Error::Http(status)) if !replay && !status.is_server_error() => {
                Err(Error::Http(status))
            }
            Err(Error::Invalid(reason)) if !replay => Err(Error::Invalid(reason)),
            _ => Err(Error::Unknown(command)),
        }
    }
}

pub fn known_outcome(value: &Value, command: Uuid) -> Option<&str> {
    if value["command_id"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
        != Some(command)
    {
        return None;
    }
    match value["command_outcome"].as_str()? {
        outcome @ ("accepted" | "succeeded" | "committed" | "rejected" | "failed") => Some(outcome),
        _ => None,
    }
}

pub fn canonical_id(id: &str) -> Result<Uuid, Error> {
    let uuid = Uuid::parse_str(id).map_err(|_| Error::Invalid("invalid canonical UUID"))?;
    (uuid.to_string() == id)
        .then_some(uuid)
        .ok_or(Error::Invalid("invalid canonical UUID"))
}

pub fn validate_name(name: &str) -> Result<(), Error> {
    if name.is_empty()
        || name.len() > 96
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err(Error::Invalid("invalid Checklist command or query name"));
    }
    Ok(())
}

pub fn safe_segment(segment: &str) -> Result<(), Error> {
    if segment.is_empty()
        || segment.len() > 512
        || !segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(Error::Invalid("invalid route identifier"));
    }
    Ok(())
}

pub const MAX_COMMAND_ADMISSION_BYTES: usize = 512;
pub const COMMAND_ADMISSION: &str = "checklist/command-admission";

#[derive(Deserialize)]
pub struct Admission {
    pub command_id: Uuid,
    command_admission: String,
    pub file_scope_binding: Option<checklist_domain::authority::FileScopeBinding>,
    pub frozen_file_scopes: Option<Vec<checklist_domain::authority::RequestedFile>>,
}

impl Admission {
    pub fn proof(&self) -> &str {
        &self.command_admission
    }
}

pub async fn admit(request: RequestBuilder) -> Result<Admission, Error> {
    let admission: Admission = read_success(request.timeout(REQUEST_TIME)).await?;
    if admission.command_id.get_version_num() != 4
        || admission.command_admission.is_empty()
        || admission.command_admission.len() > MAX_COMMAND_ADMISSION_BYTES
        || !admission
            .command_admission
            .bytes()
            .all(|b| b.is_ascii_graphic())
    {
        return Err(Error::Protocol("invalid server command admission"));
    }
    Ok(admission)
}
