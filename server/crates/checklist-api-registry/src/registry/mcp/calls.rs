use super::*;
use checklist_domain::identity::identifier_valid;

pub(super) struct ToolCall<'a> {
    pub(super) name: &'a str,
    pub(super) params: &'a Value,
    pub(super) raw: &'a str,
    pub(super) inbox_budget: InboxBudget,
    pub(super) transport: Option<&'a ReceiptWaitDeadline>,
}

impl Registry {
    pub(super) async fn call_tool(
        &self,
        access: &str,
        call: ToolCall<'_>,
        output: &mut ToolOutput,
    ) -> Value {
        let ToolCall {
            name, params, raw, ..
        } = call;
        let Some(tool) = find_tool(name) else {
            return tool_result(
                true,
                json!({"error":{"code":"TOOL_UNAVAILABLE","details":{}}}),
            );
        };
        match self.permitted_tool(access, tool).await {
            Ok(true) => (),
            Ok(false) => {
                return tool_result(true, json!({"error":{"code":"FORBIDDEN","details":{}}}));
            }
            Err(error) => return tool_failure(error.into()),
        }
        let fields: BTreeMap<String, &RawValue> = match serde_json::from_str(raw) {
            Ok(fields) => fields,
            Err(_) => return tool_failure(Error::InvalidInput.into()),
        };
        let raw = fields.get("arguments").map_or("{}", |value| value.get());
        let args = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if name != "review_context"
            && let Err(details) = check_tool_arguments(tool, &args)
        { return tool_failure(ReadError::Rule("INVALID_INPUT", details)); }
        if name == "attachment_read" && metadata_representation(&args) {
            return self.attachment_metadata_tool(access, args).await;
        }
        if tool.read_only {
            return self.read_tool(access, tool, &args, call, output).await;
        }
        self.mutate_tool(access, tool, params, raw, output).await
    }
    async fn read_tool(
        &self,
        access: &str,
        tool: &Tool,
        args: &Value,
        call: ToolCall<'_>,
        output: &mut ToolOutput,
    ) -> Value {
        if matches!(tool.name, "history_list" | "session_inbox") {
            return match self
                .raw_read(access, tool.name, args, call.inbox_budget)
                .await
            {
                Ok(data) => {
                    output.raw = Some(raw_tool_result(&data));
                    Value::Null
                }
                Err(error) => tool_failure(error),
            };
        }
        let result = match tool.name {
            "service_info" => self.service_info().await.map_err(ReadError::from),
            "command_status" | "operation_get" | "operation_wait" => {
                return self
                    .receipt_tool(access, tool.name, args, call.transport, output)
                    .await;
            }
            "attachment_missing_list" | "storage_missing_list" => {
                return self.missing_storage_tool(access, tool.name, args).await;
            }
            _ => self.read_named(access, tool.name, args).await,
        };
        match result {
            Ok(data) => tool_result(false, data),
            Err(error) => tool_failure(error),
        }
    }
    async fn receipt_tool(
        &self,
        access: &str,
        name: &str,
        args: &Value,
        transport: Option<&ReceiptWaitDeadline>,
        output: &mut ToolOutput,
    ) -> Value {
        let wait = match receipt_wait(name, args) {
            Ok(wait) => wait,
            Err(error) => return tool_failure(error.into()),
        };
        let _slot = if wait.is_some() {
            match self.0.wait_slots.try_acquire() {
                Ok(slot) => Some(slot),
                Err(_) => {
                    return tool_failure(ReadError::Rule("OPERATION_WAIT_BUSY", json!({})));
                }
            }
        } else {
            None
        };
        let locator = match receipt_locator(name, args) {
            Ok(locator) => locator,
            Err(error) => return tool_failure(error.into()),
        };
        let (receipt, authority) = self
            .await_receipt(
                access,
                locator,
                args["project_id"].as_str(),
                wait,
                transport,
            )
            .await;
        output.authority = authority;
        match receipt {
            Ok((receipt, raw, finished, waiting_reason)) => {
                output.receipt_id = Some(receipt.command_id.clone());
                if let Some(raw) = raw {
                    output.raw = Some(raw_tool_result(&raw));
                    return Value::Null;
                }
                let (status, value) =
                    commands::wire_receipt(receipt, false, finished, waiting_reason);
                if commands::is_bulk_receipt(&value) {
                    let raw = commands::bulk_wire(value, super::super::BOUNDED_RAW_BYTES / 4);
                    output.raw = Some(raw_tool_result(&raw));
                    return Value::Null;
                }
                tool_result(!status.is_success(), value)
            }
            Err(error) => tool_failure(error.into()),
        }
    }
    async fn attachment_tool(
        &self,
        access: &str,
        name: &str,
        input: (&Option<String>, Value, (bool, bool)),
        mutation: Mutation<'_>,
        output: &mut ToolOutput,
    ) -> Value {
        let Some(project) = input.0.as_deref() else {
            return tool_failure(Error::InvalidInput.into());
        };
        let objects = match self.object_commands() {
            Ok(objects) => objects,
            Err(error) => return tool_failure(error),
        };
        let args = input.1;
        let (bounded, stream_whole) = input.2;
        let command = match name {
            "attachment_read" => AttachmentCommand::read(args)
                .map(|command| command.apply_read_mode(bounded, stream_whole)),
            "attachment_read_release" => AttachmentCommand::release(args),
            "attachment_add" => {
                let Ok(id) = Uuid::parse_str(mutation.command_id) else {
                    return tool_failure(Error::InvalidInput.into());
                };
                AttachmentCommand::add(args, id)
            }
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
            Err(error) => attachment_failure(error, output),
        }
    }

    fn object_commands(&self) -> Result<ObjectCommands, ReadError> {
        let Some(services) = &self.0.config.objects else {
            return Err(ReadError::Rule("TOOL_UNAVAILABLE", json!({})));
        };
        Ok(ObjectCommands::new(
            self.0.config.identity.clone(),
            self.0.config.pool.clone(),
            services.objects.clone(),
        ))
    }

    async fn missing_storage_tool(&self, access: &str, name: &str, args: &Value) -> Value {
        let mut input = args.clone();
        let project = input
            .as_object_mut()
            .expect("validated tool arguments")
            .remove("project_id");
        let Some(project) = project.as_ref().and_then(Value::as_str) else {
            return tool_failure(Error::InvalidInput.into());
        };
        let objects = match self.object_commands() {
            Ok(objects) => objects,
            Err(error) => return tool_failure(error),
        };
        let result = if name == "attachment_missing_list" {
            objects.missing_originals(access, project, input).await
        } else {
            objects
                .missing_storage(access, project, input, &self.0.config.cursor_key)
                .await
        };
        match result {
            Ok(data) => tool_result(false, data),
            Err(error) => attachment_failure(error, &mut ToolOutput::default()),
        }
    }

    async fn attachment_metadata_tool(&self, access: &str, mut args: Value) -> Value {
        let fields = args.as_object_mut().expect("validated tool arguments");
        let project = fields.remove("project_id");
        let Some(project) = project.as_ref().and_then(Value::as_str) else {
            return tool_failure(Error::InvalidInput.into());
        };
        let objects = match self.object_commands() {
            Ok(objects) => objects,
            Err(error) => return tool_failure(error),
        };
        fields.remove("command_id");
        fields.remove("expected_revision");
        match objects.attachment_metadata(access, project, args).await {
            Ok(data) => tool_result(false, data),
            Err(error) => attachment_failure(error, &mut ToolOutput::default()),
        }
    }
    async fn mutate_tool(
        &self,
        access: &str,
        tool: &Tool,
        params: &Value,
        raw: &str,
        output: &mut ToolOutput,
    ) -> Value {
        let input = match command_input(tool.name, params, raw) {
            Ok(input) => input,
            Err(error) => return tool_failure(error.into()),
        };
        let admission = params["_meta"]["checklist/command-admission"].as_str();
        let mutation = Mutation {
            command_id: &input.id,
            admission,
            signature: None,
        };
        if object_mutation(tool.name) {
            let modes = (
                params["_meta"]["checklist/bounded-attachment-read"] == true,
                params["_meta"]["checklist/stream-attachment-read"] == true,
            );
            return self.attachment_tool(access, tool.name, (&input.project, input.args, modes), mutation, output).await;
        }
        let receipt = match self
            .dispatch_command(access, tool.name, &input, mutation)
            .await
        {
            Ok(receipt) => receipt,
            Err(error) => match commands::command_refusal_wire(&input.id, &error) {
                Some(wire) => return tool_result(true, wire),
                None => return tool_failure(error),
            },
        };
        output.receipt_id = Some(receipt.command_id.clone());
        if tool.name == "message_send" {
            match self
                .message_wire(access, input.project.as_deref(), &receipt)
                .await
            {
                Ok(Some(raw)) => {
                    output.raw = Some(raw_tool_result(&raw));
                    return Value::Null;
                }
                Ok(None) => (),
                Err(error) => return tool_failure(error.into()),
            }
        }
        let (status, value) = commands::wire_receipt(receipt, true, None, None);
        if commands::is_bulk_receipt(&value) {
            let raw = commands::bulk_wire(value, super::super::BOUNDED_RAW_BYTES / 4);
            output.raw = Some(raw_tool_result(&raw));
            return Value::Null;
        }
        tool_result(!status.is_success(), value)
    }
}

fn check_tool_arguments(tool: &Tool, args: &Value) -> Result<(), Value> {
    let Some(map) = args.as_object() else { return Err(json!({"field":"arguments","expected":"JSON object"})); };
    if let Some(unknown) = map.keys().find(|k| tool.schema["properties"].get(k).is_none()) {
        return Err(json!({"field":unknown,"expected":"declared parameter of this tool"}));
    }
    if map.get("project_id").is_some_and(|v| !v.as_str().is_some_and(identifier_valid)) {
        return Err(json!({"field":"project_id","expected":"valid project identifier"}));
    }
    Ok(())
}

fn receipt_locator(name: &str, args: &Value) -> Result<ReceiptLocator, Error> {
    if name == "command_status" {
        args["command_id"]
            .as_str()
            .ok_or(Error::InvalidInput)
            .and_then(str::parse)
            .map(ReceiptLocator::Command)
    } else {
        args["operation_id"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            .map(ReceiptLocator::Operation)
            .ok_or(Error::InvalidInput)
    }
}

fn object_mutation(name: &str) -> bool {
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

fn metadata_representation(args: &Value) -> bool {
    args.get("representation")
        .is_none_or(|value| value == "metadata")
}

fn attachment_failure(
    error: checklist_api::object_routes::AttachmentCommandFailure,
    output: &mut ToolOutput,
) -> Value {
    let mut data = json!({"error":{
        "code":error.code,"details":error.details,"http_status":error.status.as_u16()
    }});
    if let Some((id, outcome)) = error.command {
        if outcome != "unknown" {
            output.receipt_id = Some(id.clone());
        }
        data["command_id"] = json!(id);
        data["command_outcome"] = json!(outcome);
    }
    tool_result(true, data)
}

#[cfg(test)]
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

#[cfg(test)]
#[test]
fn every_scoped_tool_rejects_present_invalid_projects() {
    for tool in tools()
        .iter()
        .filter(|tool| tool.schema["properties"].get("project_id").is_some())
    {
        assert!(check_tool_arguments(
            tool,
            &json!({"project_id":"old-project-id"})
        ).is_ok());
        assert!(check_tool_arguments(tool, &json!({})).is_ok());
        for project in [
            Value::Null,
            json!(7),
            json!(true),
            json!({}),
            json!([]),
            json!(""),
            json!("a\n"),
            json!("p".repeat(513)),
        ] {
            let err = check_tool_arguments(tool, &json!({"project_id":project})).unwrap_err();
            assert_eq!(err["field"], "project_id", "{}", tool.name);
        }
    }
}

fn receipt_wait(name: &str, args: &Value) -> Result<Option<Duration>, Error> {
    let wait = if name == "operation_wait" {
        let seconds = args
            .get("timeout_seconds")
            .map_or(Some(45.0), Value::as_f64);
        let Some(duration) = seconds.and_then(|seconds| commands::wait_duration(seconds).ok())
        else {
            return Err(Error::InvalidInput);
        };
        Some(duration)
    } else {
        None
    };
    Ok(wait)
}

fn command_input(name: &str, params: &Value, raw: &str) -> Result<commands::Input, Error> {
    let transport_id = params["_meta"]
        .get("checklist/command-id")
        .map(|value| {
            value
                .as_str()
                .ok_or(Error::InvalidInput)?
                .parse::<CommandId>()
        })
        .transpose();
    transport_id.and_then(|id| commands::Input::decode_with_id(name, raw.as_bytes(), id, None))
}
