use super::super::single;
use axum::http::HeaderMap;
use checklist_domain::identity::identifier_valid;
use checklist_store_admission::CommandId;
use checklist_store_core::Error;
use serde_json::{Map, Value, json, value::RawValue};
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
        let args = parse_strict_object(raw)?;
        let id = single(headers, "checklist-command-id")?
            .map(str::parse)
            .transpose()?;
        Self::from_object(method, args, raw, (id, single(headers, "if-match")?, false))
    }

    pub(in crate::registry) fn from_mcp_value(
        method: &str,
        args: Value,
        raw_params: &str,
        transport_id: Option<CommandId>,
        ignore_revision: bool,
    ) -> Result<Self, Error> {
        let Value::Object(args) = args else {
            return Err(Error::InvalidInput);
        };
        // Only communication commands keep their exact argument text.
        let raw: &[u8] = if is_communication(method) {
            mcp_arguments(raw_params)?.as_bytes()
        } else {
            b"{}"
        };
        Self::from_object(method, args, raw, (transport_id, None, ignore_revision))
    }

    fn from_object(
        method: &str,
        mut args: Map<String, Value>,
        raw: &[u8],
        (transport_id, validator, ignore_revision): (Option<CommandId>, Option<&str>, bool),
    ) -> Result<Self, Error> {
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
        let args = Value::Object(args);
        Ok(Self {
            project,
            id,
            args,
            communication,
            file_scope_proof: None,
        })
    }
}

#[cfg(test)]
impl Input {
    pub(in crate::registry) fn decode_mcp(
        method: &str,
        raw: &[u8],
        transport_id: Option<CommandId>,
        ignore_revision: bool,
    ) -> Result<Self, Error> {
        Self::from_object(
            method,
            parse_strict_object(raw)?,
            raw,
            (transport_id, None, ignore_revision),
        )
    }
}

fn parse_strict_object(raw: &[u8]) -> Result<Map<String, Value>, Error> {
    let text = std::str::from_utf8(raw).map_err(|_| Error::InvalidInput)?;
    let checklist_api::identity::StrictJson(Value::Object(args)) =
        serde_json::from_str(text).map_err(|_| Error::InvalidInput)?
    else {
        return Err(Error::InvalidInput);
    };
    Ok(args)
}

/// The exact text of the `arguments` member of MCP params.
fn mcp_arguments(raw_params: &str) -> Result<&str, Error> {
    let fields: BTreeMap<String, &RawValue> =
        serde_json::from_str(raw_params).map_err(|_| Error::InvalidInput)?;
    Ok(fields.get("arguments").copied().map_or("{}", RawValue::get))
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
    args: &mut Map<String, Value>,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_mcp_value_reuses_parsed_arguments_and_scans_params_only_for_communication() {
        let command: CommandId = "00000000-0000-4000-8000-000000000001".parse().unwrap();
        let args = json!({"project_id": "proj-1", "title": "hello", "expected_revision": 3});
        // Ordinary commands never read the params text, even when it is not JSON.
        let input =
            Input::from_mcp_value("task_edit", args, "{invalid-raw", Some(command), true).unwrap();
        assert_eq!(input.project.as_deref(), Some("proj-1"));
        assert_eq!(input.args, json!({"title": "hello"}));
        assert!(input.communication.is_none());
        let refused = Input::from_mcp_value("task_edit", json!([1]), "{}", Some(command), true);
        assert!(matches!(refused, Err(Error::InvalidInput)));

        let arguments = r#"{"project_id":"proj-1","body":"hi","content":{"amount":1.2300e+03}}"#;
        let params = format!(r#"{{"name":"message_send","arguments":{arguments}}}"#);
        let parsed: Value = serde_json::from_str(arguments).unwrap();
        let message =
            Input::from_mcp_value("message_send", parsed, &params, Some(command), false).unwrap();
        let text = String::from_utf8(message.communication.unwrap()).unwrap();
        assert!(text.contains("1.2300e+03") && !text.contains("project_id"));
    }
}
