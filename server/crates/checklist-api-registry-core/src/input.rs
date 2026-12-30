use crate::single;
use axum::http::HeaderMap;
use checklist_api_base::{
    communication_input::{CommandArgs, mcp_raw_arguments, normalize_communication_in_place},
    framing::JsonFrame,
};
use checklist_domain::identity::identifier_valid;
use checklist_store_admission::CommandId;
use checklist_store_core::Error;
use serde_json::{Map, Value, json};

const COMMUNICATION_FAST_LIMIT: usize = 256 * 1024;

pub fn is_communication(method: &str) -> bool {
    checklist_api_catalog::COMMUNICATION_OWNER_COMMANDS.contains(&method)
        || checklist_api_catalog::COMMUNICATION_WORKER_COMMANDS.contains(&method)
}

pub struct Input {
    pub project: Option<String>,
    pub id: String,
    pub args: Value,
    communication_invalid: bool,
    pub file_scope_proof: Option<Value>,
}

impl Input {
    /// Decode from a unique-validated ingress `JsonFrame` without UTF-8 or `StrictJson` re-validation.
    pub fn decode_frame(
        method: &str,
        frame: &JsonFrame,
        headers: &HeaderMap,
    ) -> Result<Self, Error> {
        let Value::Object(args) =
            serde_json::from_str(frame.as_str()).map_err(|_| Error::InvalidInput)?
        else {
            return Err(Error::InvalidInput);
        };
        let id = single(headers, "checklist-command-id")?
            .map(str::parse)
            .transpose()?;
        Self::from_object(
            method,
            args,
            frame.as_bytes(),
            (id, single(headers, "if-match")?, false),
        )
    }

    pub fn decode(method: &str, raw: &[u8], headers: &HeaderMap) -> Result<Self, Error> {
        let args = parse_strict_object(raw)?;
        let id = single(headers, "checklist-command-id")?
            .map(str::parse)
            .transpose()?;
        Self::from_object(method, args, raw, (id, single(headers, "if-match")?, false))
    }

    pub fn from_mcp_value(
        method: &str,
        args: Value,
        raw_params: &str,
        transport_id: Option<CommandId>,
        ignore_revision: bool,
    ) -> Result<Self, Error> {
        let Value::Object(args) = args else {
            return Err(Error::InvalidInput);
        };
        // Only inspect raw MCP params when a communication command carries rich content
        // or exceeds the standard 256 KiB ceiling.
        let needs_raw = is_communication(method)
            && ((method == "message_send" && args.contains_key("content"))
                || raw_params.len() > COMMUNICATION_FAST_LIMIT);
        let raw: &[u8] = if needs_raw {
            mcp_raw_arguments(raw_params)?.as_bytes()
        } else {
            b"{}"
        };
        Self::from_object(method, args, raw, (transport_id, None, ignore_revision))
    }

    /// Borrow already-normalized communication arguments without re-parsing or re-serializing.
    pub fn communication_args<'a>(&'a self, method: &'a str) -> Result<CommandArgs<'a>, Error> {
        if self.communication_invalid || !is_communication(method) {
            return Err(Error::InvalidInput);
        }
        CommandArgs::borrowed(method, &self.args)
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
        let communication_invalid = is_communication(method)
            && normalize_communication_in_place(method, &mut args, raw, ignore_revision).is_err();
        let args = Value::Object(args);
        Ok(Self {
            project,
            id,
            args,
            communication_invalid,
            file_scope_proof: None,
        })
    }
}

fn parse_strict_object(raw: &[u8]) -> Result<Map<String, Value>, Error> {
    let text = std::str::from_utf8(raw).map_err(|_| Error::InvalidInput)?;
    let checklist_api_base::StrictJson(Value::Object(args)) =
        serde_json::from_str(text).map_err(|_| Error::InvalidInput)?
    else {
        return Err(Error::InvalidInput);
    };
    Ok(args)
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
    fn from_mcp_value_reuses_parsed_arguments_and_scans_params_only_for_rich_communication() {
        let command: CommandId = "00000000-0000-4000-8000-000000000001".parse().unwrap();
        let args = json!({"project_id": "proj-1", "title": "hello", "expected_revision": 3});
        // Ordinary commands never read the params text, even when it is not JSON.
        let input =
            Input::from_mcp_value("task_edit", args, "{invalid-raw", Some(command), true).unwrap();
        assert_eq!(input.project.as_deref(), Some("proj-1"));
        assert_eq!(input.args, json!({"title": "hello"}));
        assert!(input.communication_args("task_edit").is_err());
        let refused = Input::from_mcp_value("task_edit", json!([1]), "{}", Some(command), true);
        assert!(matches!(refused, Err(Error::InvalidInput)));

        // Plain communication commands under 256 KiB never scan raw_params either.
        let plain = Input::from_mcp_value(
            "message_send",
            json!({"project_id": "proj-1", "body": "hi"}),
            "{invalid-raw",
            Some(command),
            false,
        )
        .unwrap();
        let plain_args = plain.communication_args("message_send").unwrap();
        assert_eq!(plain_args.normalized(), &json!({"body": "hi"}));

        let arguments = r#"{"project_id":"proj-1","body":"hi","content":{"amount":1.2300e+03}}"#;
        let params = format!(r#"{{"name":"message_send","arguments":{arguments}}}"#);
        let parsed: Value = serde_json::from_str(arguments).unwrap();
        let message =
            Input::from_mcp_value("message_send", parsed, &params, Some(command), false).unwrap();
        let comm = message.communication_args("message_send").unwrap();
        assert_eq!(comm.normalized()["content"], json!("{\"amount\":1230}"));
        assert!(comm.normalized().get("project_id").is_none());
    }
}
