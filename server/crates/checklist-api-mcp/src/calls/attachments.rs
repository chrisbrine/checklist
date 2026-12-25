use super::*;

impl McpService {
    pub(super) async fn attachment_tool(
        &self,
        access: &str,
        name: &str,
        input: (&Option<String>, Value, (bool, bool)),
        mutation: Mutation<'_>,
        output: &mut ToolOutput,
    ) -> Value {
        let (objects, project) = match self.object_commands(input.0.as_deref()) {
            Ok(scoped) => scoped,
            Err(error) => return tool_failure(error),
        };
        let command_id = mutation.command_id;
        let Ok(id) = Uuid::parse_str(command_id) else {
            return tool_failure(Error::InvalidInput.into());
        };
        let args = input.1;
        let (bounded, stream_whole) = input.2;
        let command = match name {
            "attachment_read" => AttachmentCommand::read(args)
                .map(|command| command.apply_read_mode(bounded, stream_whole)),
            "attachment_read_release" => AttachmentCommand::release(args),
            "attachment_add" => AttachmentCommand::add(args, id),
            "attachment_update" => AttachmentCommand::update(args),
            "attachment_missing_settle" => AttachmentCommand::settle_original(args),
            "storage_missing_settle" => AttachmentCommand::settle_storage(args),
            _ => return tool_failure(Error::NotFound.into()),
        };
        let result = match command {
            Ok(command) => objects.attachment(access, project, command, mutation).await,
            Err(error) => Err(error),
        };
        match result {
            Ok(data) => {
                output.receipt_id = data["command_id"].as_str().map(str::to_owned);
                tool_result(false, data)
            }
            Err(error) => attachment_failure(error, Some(command_id), output),
        }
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
    ) -> Value {
        let fields = args.as_object_mut().expect("validated tool arguments");
        let requested = fields.remove("project_id");
        let (objects, project) =
            match self.object_commands(requested.as_ref().and_then(Value::as_str)) {
                Ok(scoped) => scoped,
                Err(error) => return tool_failure(error),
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
        match result {
            Ok(data) => tool_result(false, data),
            Err(error) => attachment_failure(error, None, &mut ToolOutput::default()),
        }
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
    tool_result(true, data)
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
        let reply = attachment_failure(err, Some(&cmd), &mut output);
        let data = &reply["structuredContent"];
        assert_eq!(data["error"]["code"], "STORE_UNAVAILABLE");
        assert_eq!(data["error"]["http_status"], 503);
        assert_eq!(data["command_id"], cmd);
        assert_eq!(data["command_outcome"], "unknown");
        assert!(output.receipt_id.is_none());

        let read_err = AttachmentCommandFailure {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "STORE_UNAVAILABLE".into(),
            details: json!({}),
            command: None,
        };
        let read_reply = attachment_failure(read_err, None, &mut ToolOutput::default());
        assert!(read_reply["structuredContent"].get("command_id").is_none());

        let definite = AttachmentCommandFailure {
            status: StatusCode::NOT_FOUND,
            code: "NOT_FOUND".into(),
            details: json!({}),
            command: None,
        };
        let def_reply = attachment_failure(definite, Some(&cmd), &mut ToolOutput::default());
        assert!(def_reply["structuredContent"].get("command_id").is_none());
    }
}
