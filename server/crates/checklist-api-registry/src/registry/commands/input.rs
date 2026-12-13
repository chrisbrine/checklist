use super::super::single;
use axum::http::HeaderMap;
use checklist_domain::identity::identifier_valid;
use checklist_store_admission::CommandId;
use checklist_store_core::Error;
use serde_json::{Value, json, value::RawValue};
use std::collections::BTreeMap;

pub(in crate::registry) fn is_communication(method: &str) -> bool {
    checklist_api::communication::OWNER_COMMANDS.contains(&method)
        || checklist_api::communication::WORKER_COMMANDS.contains(&method)
}

pub(in crate::registry) struct Input {
    pub project: Option<String>,
    pub id: String,
    pub args: Value,
    pub communication: Option<Vec<u8>>,
    pub file_scope_proof: Option<Value>,
}

impl Input {
    pub(in crate::registry) fn decode(
        method: &str,
        raw: &[u8],
        headers: &HeaderMap,
    ) -> Result<Self, Error> {
        Self::decode_with_id(
            method,
            raw,
            single(headers, "checklist-command-id")?
                .map(str::parse)
                .transpose()?,
            single(headers, "if-match")?,
            false,
        )
    }

    pub(in crate::registry) fn decode_mcp(
        method: &str,
        raw: &[u8],
        transport_id: Option<CommandId>,
        ignore_revision: bool,
    ) -> Result<Self, Error> {
        Self::decode_with_id(method, raw, transport_id, None, ignore_revision)
    }

    fn decode_with_id(
        method: &str,
        raw: &[u8],
        transport_id: Option<CommandId>,
        validator: Option<&str>,
        ignore_revision: bool,
    ) -> Result<Self, Error> {
        let checklist_api::identity::StrictJson(value) =
            serde_json::from_slice(raw).map_err(|_| Error::InvalidInput)?;
        let mut args = match value {
            Value::Object(args) => args,
            _ => return Err(Error::InvalidInput),
        };
        let project = args
            .remove("project_id")
            .map(|id| {
                id.as_str()
                    .filter(|id| identifier_valid(id))
                    .map(str::to_owned)
                    .ok_or(Error::InvalidInput)
            })
            .transpose()?;
        let body_id: Option<CommandId> = args
            .remove("command_id")
            .map(|id| id.as_str().ok_or(Error::InvalidInput)?.parse())
            .transpose()?;
        if body_id.zip(transport_id).is_some_and(|(a, b)| a != b) || args.contains_key("if_match") {
            return Err(Error::InvalidInput);
        }
        if let Some(validator) = validator {
            apply_validator(method, validator, &mut args)?;
        }
        if ignore_revision {
            args.remove("expected_revision");
        }
        let id = transport_id
            .or(body_id)
            .ok_or(Error::AdmissionRequired)?
            .to_string();
        let communication = communication_args(method, raw, ignore_revision)?;
        Ok(Self {
            project,
            id,
            args: Value::Object(args),
            communication,
            file_scope_proof: None,
        })
    }
}

fn communication_args(
    method: &str,
    raw: &[u8],
    ignore_revision: bool,
) -> Result<Option<Vec<u8>>, Error> {
    if !is_communication(method) {
        return Ok(None);
    }
    let mut fields: BTreeMap<String, &RawValue> =
        serde_json::from_slice(raw).map_err(|_| Error::InvalidInput)?;
    fields.remove("command_id");
    fields.remove("project_id");
    if ignore_revision {
        fields.remove("expected_revision");
    }
    serde_json::to_vec(&fields)
        .map(Some)
        .map_err(|_| Error::InvalidInput)
}

fn apply_validator(
    method: &str,
    validator: &str,
    args: &mut serde_json::Map<String, Value>,
) -> Result<(), Error> {
    if !matches!(
        method,
        "task_archive"
            | "group_membership"
            | "triage_edit"
            | "triage_transition"
            | "triage_orchestrate"
    ) {
        return Err(Error::InvalidInput);
    }
    let revision = validator
        .strip_prefix('"')
        .and_then(|tag| tag.strip_suffix('"'))
        .and_then(|tag| tag.split_once('-'))
        .filter(|(_, digest)| digest.len() == 64 && digest.bytes().all(|ch| ch.is_ascii_hexdigit()))
        .and_then(|(revision, _)| revision.parse::<i64>().ok())
        .filter(|rev| *rev > 0)
        .ok_or(Error::InvalidInput)?;
    if args
        .get("expected_revision")
        .is_some_and(|value| value.as_i64() != Some(revision))
    {
        return Err(Error::InvalidInput);
    }
    args.insert("expected_revision".into(), json!(revision));
    args.insert("if_match".into(), json!(validator));
    Ok(())
}
