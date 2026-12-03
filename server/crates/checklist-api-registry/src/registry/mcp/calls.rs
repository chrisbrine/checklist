use super::*;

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
        let Some(tool) = tools().iter().find(|entry| entry.name == name) else {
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
        if !args.as_object().is_some_and(|args| {
            args.keys()
                .all(|key| tool.schema["properties"].get(key).is_some())
        }) {
            return tool_failure(Error::InvalidInput.into());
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
        let locator = if name == "command_status" {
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
        };
        let locator = match locator {
            Ok(locator) => locator,
            Err(error) => return tool_failure(error.into()),
        };
        match self
            .await_receipt(
                access,
                locator,
                args["project_id"].as_str(),
                wait,
                transport,
            )
            .await
        {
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
        input: (&Option<String>, Value),
        mutation: Mutation<'_>,
        output: &mut ToolOutput,
    ) -> Value {
        let Some(project) = input.0.as_deref() else {
            return tool_failure(Error::InvalidInput.into());
        };
        let Some(services) = &self.0.config.objects else {
            return tool_failure(ReadError::Rule("TOOL_UNAVAILABLE", json!({})));
        };
        let objects = ObjectCommands::new(
            self.0.config.identity.clone(),
            self.0.config.pool.clone(),
            services.objects.clone(),
        );
        let command = if name == "attachment_read" {
            AttachmentCommand::read(input.1)
        } else {
            AttachmentCommand::release(input.1)
        };
        let result = match command {
            Ok(command) => objects.attachment(access, project, command, mutation).await,
            Err(error) => Err(error),
        };
        let error = match result {
            Ok(data) => {
                output.receipt_id = data["command_id"].as_str().map(str::to_owned);
                return tool_result(false, data);
            }
            Err(error) => error,
        };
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
        if matches!(tool.name, "attachment_read" | "attachment_read_release") {
            return self
                .attachment_tool(
                    access,
                    tool.name,
                    (&input.project, input.args),
                    mutation,
                    output,
                )
                .await;
        }
        let receipt = match self
            .dispatch_command(access, tool.name, &input, mutation)
            .await
        {
            Ok(receipt) => receipt,
            Err(error) if commands::admission_refusal(&error) => {
                return tool_result(true, commands::admission_refusal_wire(&input.id));
            }
            Err(error) => return tool_failure(error),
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
