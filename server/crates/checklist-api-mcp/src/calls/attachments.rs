use super::*;
use checklist_api::base::mcp::wire_format::maybe_compact_tool_result as tool_res;

impl McpService {
    pub(super) async fn attachment_tool(
        &self,
        (access, name, fmt): (&str, &str, McpResultFormat),
        input: (&Option<String>, Value, (bool, bool)),
        mutation: Mutation<'_>,
        output: &mut ToolOutput,
    ) -> (Value, Value) {
        let args = input.1;
        let (objects, project) = match self.object_commands(input.0.as_deref()) {
            Ok(scoped) => scoped,
            Err(error) => return (tool_failure_for(error, fmt), args),
        };
        let command_id = mutation.command_id;
        let Ok(id) = Uuid::parse_str(command_id) else {
            return (tool_failure_for(Error::InvalidInput.into(), fmt), args);
        };
        let (bounded, stream_whole) = input.2;
        let err_hint = super::small_error_hint(&args);
        let command = match name {
            "attachment_read" => AttachmentCommand::read(args)
                .map(|command| command.apply_read_mode(bounded, stream_whole)),
            "attachment_read_release" => AttachmentCommand::release(args),
            "attachment_add" => AttachmentCommand::add(args, id),
            "attachment_update" => AttachmentCommand::update(args),
            "attachment_missing_settle" => AttachmentCommand::settle_original(args),
            "storage_missing_settle" => AttachmentCommand::settle_storage(args),
            _ => return (tool_failure_for(Error::NotFound.into(), fmt), err_hint),
        };
        let (result, recovered) = match command {
            Ok(command) => {
                let res = objects
                    .attachment_borrowed(access, project, &command, mutation)
                    .await;
                (res, command.into_args())
            }
            Err(error) => (Err(error), err_hint),
        };
        let reply = match result {
            Ok(data) => {
                output.receipt_id = data["command_id"].as_str().map(str::to_owned);
                tool_res(false, data, fmt)
            }
            Err(error) => attachment_failure(error, Some(command_id), fmt, output),
        };
        (reply, recovered)
    }

    fn object_commands<'a>(
        &self,
        project: Option<&'a str>,
    ) -> Result<(ObjectCommands, &'a str), ReadError> {
        let project = project.ok_or(Error::InvalidInput)?;
        let Some(services) = &self.core.config().objects else {
            return Err(ReadError::Rule("TOOL_UNAVAILABLE", json!({})));
        };
        let objects = ObjectCommands::new(
            self.core.config().identity.clone(),
            self.core.config().pool.clone(),
            services.objects.clone(),
        );
        Ok((objects, project))
    }

    pub(super) async fn read_attachment_tool(
        &self,
        access: &str,
        name: &str,
        mut args: Value,
        fmt: McpResultFormat,
    ) -> (Value, Value) {
        let err_hint = super::small_error_hint(&args);
        let fields = args.as_object_mut().expect("validated tool arguments");
        let requested = fields.remove("project_id");
        let (objects, project) =
            match self.object_commands(requested.as_ref().and_then(Value::as_str)) {
                Ok(scoped) => scoped,
                Err(error) => {
                    restore_optional_project(fields, requested);
                    return (tool_failure_for(error, fmt), args);
                }
            };
        let result = match name {
            "attachment_read" => {
                fields.remove("command_id");
                objects.attachment_metadata(access, project, args).await
            }
            "attachment_missing_list" => objects.missing_originals(access, project, args).await,
            _ => {
                objects
                    .missing_storage(access, project, args, &self.core.config().cursor_key)
                    .await
            }
        };
        let reply = match result {
            Ok(data) => tool_res(false, data, fmt),
            Err(error) => attachment_failure(error, None, fmt, &mut ToolOutput::default()),
        };
        (reply, err_hint)
    }
}

pub(super) fn object_mutation(name: &str) -> bool {
    matches!(
        name,
        "attachment_read"
            | "attachment_read_release"
            | "attachment_add"
            | "attachment_update"
            | "attachment_missing_settle"
            | "storage_missing_settle"
    )
}

pub(super) fn metadata_representation(args: &Value) -> bool {
    args.get("representation")
        .is_none_or(|value| value == "metadata")
}

fn attachment_failure(
    error: checklist_api_objects::object_routes::AttachmentCommandFailure,
    command_id: Option<&str>,
    fmt: McpResultFormat,
    output: &mut ToolOutput,
) -> Value {
    let mut data = json!({"error":{
        "code":error.code,"details":error.details,"http_status":error.status.as_u16()
    }});
    let command = error.command.or_else(|| {
        (error.status == StatusCode::SERVICE_UNAVAILABLE || error.code == "STORE_UNAVAILABLE")
            .then_some(command_id)
            .flatten()
            .map(|id| (id.to_owned(), "unknown"))
    });
    if let Some((id, outcome)) = command {
        if outcome != "unknown" {
            output.receipt_id = Some(id.clone());
        }
        data["command_id"] = json!(id);
        data["command_outcome"] = json!(outcome);
    }
    tool_res(true, data, fmt)
}

fn restore_optional_project(fields: &mut serde_json::Map<String, Value>, project: Option<Value>) {
    if let Some(value) = project {
        fields.insert("project_id".into(), value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use checklist_api_objects::object_routes::AttachmentCommandFailure;

    #[test]
    fn attachment_metadata_uses_no_command_admission() {
        for (args, metadata) in [
            (json!({}), true),
            (json!({"representation":"metadata"}), true),
            (json!({"representation":"original"}), false),
            (json!({"representation":"preview"}), false),
            (json!({"representation":null}), false),
        ] {
            assert_eq!(metadata_representation(&args), metadata, "{args}");
        }
    }

    #[test]
    fn attachment_failure_preserves_command_id_on_ambiguous_store_unavailable() {
        let cmd = Uuid::new_v4().to_string();
        let err = AttachmentCommandFailure {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "STORE_UNAVAILABLE".into(),
            details: json!({}),
            command: None,
        };
        let mut output = ToolOutput::default();
        let reply = attachment_failure(err, Some(&cmd), McpResultFormat::LegacyDual, &mut output);
        let data = &reply["structuredContent"];
        assert_eq!(data["error"]["code"], "STORE_UNAVAILABLE");
        assert_eq!(data["error"]["http_status"], 503);
        assert_eq!(data["command_id"], cmd);
        assert_eq!(data["command_outcome"], "unknown");
        assert!(output.receipt_id.is_none());

        let compact = attachment_failure(
            AttachmentCommandFailure {
                status: StatusCode::NOT_FOUND,
                code: "NOT_FOUND".into(),
                details: json!({}),
                command: None,
            },
            Some(&cmd),
            McpResultFormat::StructuredV1,
            &mut ToolOutput::default(),
        );
        assert!(compact.get("content").is_none());
        assert_eq!(compact["isError"], true);
        assert_eq!(compact["structuredContent"]["error"]["code"], "NOT_FOUND");

        let read_err = AttachmentCommandFailure {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "STORE_UNAVAILABLE".into(),
            details: json!({}),
            command: None,
        };
        let read_reply = attachment_failure(
            read_err,
            None,
            McpResultFormat::LegacyDual,
            &mut ToolOutput::default(),
        );
        assert!(read_reply["structuredContent"].get("command_id").is_none());

        let definite = AttachmentCommandFailure {
            status: StatusCode::NOT_FOUND,
            code: "NOT_FOUND".into(),
            details: json!({}),
            command: None,
        };
        let def_reply = attachment_failure(
            definite,
            Some(&cmd),
            McpResultFormat::LegacyDual,
            &mut ToolOutput::default(),
        );
        assert!(def_reply["structuredContent"].get("command_id").is_none());
    }

    #[test]
    fn attachment_admission_required_without_arg_command_id_keeps_service_info_next_action() {
        use super::super::mutate::{OriginalFields, restore_fields};
        use crate::output::decorate_reply;
        use checklist_api_registry_core::Input;
        use checklist_store_admission::CommandId;

        let transport: CommandId = "33333333-3333-4333-8333-333333333333".parse().unwrap();
        let args = json!({
            "project_id": "proj-1",
            "attachment_id": "att-42",
            "representation": "original"
        });
        let orig = OriginalFields::capture(&args);
        let input =
            Input::from_mcp_value("attachment_read", args, "{}", Some(transport), false).unwrap();
        let mut recovered = input.args;
        restore_fields(&mut recovered, input.project, orig);
        assert!(recovered.get("command_id").is_none());

        let refusal = attachment_failure(
            AttachmentCommandFailure {
                status: StatusCode::BAD_REQUEST,
                code: "COMMAND_ADMISSION_REQUIRED".into(),
                details: json!({}),
                command: None,
            },
            Some(&input.id),
            McpResultFormat::LegacyDual,
            &mut ToolOutput::default(),
        );
        let decorated = decorate_reply("attachment_read", false, &recovered, refusal, false);
        let sc = &decorated["structuredContent"];
        assert!(sc["reconciliation"].get("command_id").is_none());
        assert_eq!(sc["recovery"]["next_action"]["tool"], "service_info");
    }

    #[test]
    fn storage_missing_list_cursor_reset_preserves_limit_in_next_action() {
        use crate::output::decorate_reply;

        let args = json!({
            "project_id": "proj-1",
            "limit": 25,
            "after": "stale-opaque-cursor"
        });
        let err_hint = super::super::small_error_hint(&args);
        let refusal = attachment_failure(
            AttachmentCommandFailure {
                status: StatusCode::CONFLICT,
                code: "CURSOR_RESET".into(),
                details: json!({}),
                command: None,
            },
            None,
            McpResultFormat::LegacyDual,
            &mut ToolOutput::default(),
        );
        let decorated = decorate_reply("storage_missing_list", true, &err_hint, refusal, false);
        let next = &decorated["structuredContent"]["recovery"]["next_action"];
        assert_eq!(next["tool"], "storage_missing_list");
        assert_eq!(
            next["arguments"],
            json!({"project_id": "proj-1", "limit": 25})
        );
    }
}
