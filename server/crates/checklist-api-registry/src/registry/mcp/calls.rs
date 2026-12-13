#[cfg(test)]
mod file_scopes_tests;
mod attachments;
use attachments::{metadata_representation, object_mutation};
use super::*;
use checklist_domain::authority::FILE_SCOPE_PROOF_META;
use checklist_domain::catalog_rules::{ignored_revision, normalize_read};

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
        let mut args = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if name != "review_context"
            && let Err(details) = check_tool_arguments(tool, &args)
        {
            return tool_failure(ReadError::Rule("INVALID_INPUT", details));
        }
        if name == "attachment_read" && metadata_representation(&args) {
            return self.read_attachment_tool(access, name, args).await;
        }
        if tool.read_only {
            normalize_read(name, &mut args);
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
            "service_info" => self.service_info(Some(access), args["project_id"].as_str()).await,
            "command_status" | "operation_get" | "operation_wait" => {
                return self
                    .receipt_tool(access, tool.name, args, call.transport, output)
                    .await;
            }
            "attachment_missing_list" | "storage_missing_list" => {
                return self.read_attachment_tool(access, tool.name, args.clone()).await;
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
                settled_reply(status, value, output)
            }
            Err(error) => tool_failure(error.into()),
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
        let input = match command_input(tool, params, raw) {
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
        settled_reply(status, value, output)
    }
}

fn check_tool_arguments(tool: &Tool, args: &Value) -> Result<(), Value> {
    checklist_domain::catalog_rules::validate_arguments(&tool.schema, args)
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

pub(super) fn receipt_wait(name: &str, args: &Value) -> Result<Option<Duration>, Error> {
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

fn command_input(tool: &Tool, params: &Value, raw: &str) -> Result<commands::Input, Error> {
    let transport_id = params["_meta"]
        .get("checklist/command-id")
        .map(|value| {
            value
                .as_str()
                .ok_or(Error::InvalidInput)?
                .parse::<CommandId>()
        })
        .transpose();
    let mut input = commands::Input::decode_mcp(
        tool.name,
        raw.as_bytes(),
        transport_id?,
        ignored_revision(tool.name, tool.read_only),
    )?;
    input.file_scope_proof = params["_meta"].get(FILE_SCOPE_PROOF_META).cloned();
    Ok(input)
}
