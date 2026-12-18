mod attachments;
#[cfg(test)]
mod file_scopes_tests;
use super::output::{command_input, receipt_locator};
use super::*;
use attachments::{metadata_representation, object_mutation};
use checklist_api::base::mcp::{
    reconciliation::{is_lock_contention, lock_contention_details},
    recovery::apply_applied_raw,
};
use checklist_domain::catalog_rules::normalize_read;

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
        let args = call.params.get("arguments").cloned().unwrap_or(json!({}));
        let read_only = is_read_only_call(call.name, &args);
        let name = call.name;
        let reply = self.dispatch_tool(access, call, args.clone(), output).await;
        let reply = decorate_reply(name, read_only, &args, reply, output.applied_receipt);
        output.call = Some((name.to_owned(), args));
        reply
    }
    async fn dispatch_tool(
        &self,
        access: &str,
        call: ToolCall<'_>,
        mut args: Value,
        output: &mut ToolOutput,
    ) -> Value {
        let name = call.name;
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
        if name != "review_context"
            && let Err(details) = check_tool_arguments(tool, &args)
        {
            return tool_failure(ReadError::Rule("INVALID_INPUT", details));
        }
        if name == "attachment_read" && metadata_representation(&args) {
            return self.read_attachment_uncached(access, name, args).await;
        }
        if tool.read_only {
            normalize_read(name, &mut args);
            return self.read_tool(access, tool, args, call, output).await;
        }
        self.mutate_tool(access, tool, args, call, output).await
    }
    async fn read_tool(
        &self,
        access: &str,
        tool: &Tool,
        args: Value,
        call: ToolCall<'_>,
        output: &mut ToolOutput,
    ) -> Value {
        if matches!(tool.name, "history_list" | "session_inbox") {
            return match self
                .raw_read(access, tool.name, &args, call.inbox_budget)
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
            "service_info" => {
                self.service_info(Some(access), args["project_id"].as_str())
                    .await
            }
            "command_status" | "operation_get" | "operation_wait" => {
                return self
                    .receipt_tool(access, tool.name, &args, call.transport, output)
                    .await;
            }
            "attachment_missing_list" | "storage_missing_list" => {
                return self.read_attachment_uncached(access, tool.name, args).await;
            }
            _ => self.read_named(access, tool.name, &args).await,
        };
        match result {
            Ok(data) => tool_result(false, data),
            Err(error) => tool_failure(error),
        }
    }
    async fn read_attachment_uncached(&self, access: &str, name: &str, args: Value) -> Value {
        let id = &self.0.config.identity;
        id.without_mcp_scope(self.read_attachment_tool(access, name, args))
            .await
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
        let awaited = self
            .await_addressed(access, locator, args["project_id"].as_str(), wait, transport)
            .await;
        output.authority = awaited.authority;
        match awaited.result {
            Ok((receipt, raw, finished, waiting_reason)) => {
                output.receipt_id = Some(receipt.command_id.clone());
                if let Some(raw) = raw {
                    let raw = commands::inject_raw_reconciliation(raw, awaited.address.as_ref(), Some("agent"));
                    return raw_applied(output, raw);
                }
                let (status, mut value) = commands::wire_receipt(receipt, false, finished, waiting_reason);
                commands::decorate_addressed_receipt(&mut value, awaited.address.as_ref(), Some("agent"), awaited.attachment_recovery);
                settled_reply(status, value, output)
            }
            Err(error) => tool_result(true, commands::addressed_error_body(&error, awaited.address.as_ref(), Some("agent"))),
        }
    }
    async fn mutate_tool(
        &self,
        access: &str,
        tool: &Tool,
        args: Value,
        call: ToolCall<'_>,
        output: &mut ToolOutput,
    ) -> Value {
        let input = match command_input(tool, args, &call) {
            Ok(input) => input,
            Err(error) => return tool_failure(error.into()),
        };
        let admission = call.params["_meta"]["checklist/command-admission"].as_str();
        let mutation = Mutation {
            command_id: &input.id,
            admission,
            signature: None,
        };
        if object_mutation(tool.name) {
            let modes = (
                call.params["_meta"]["checklist/bounded-attachment-read"] == true,
                call.params["_meta"]["checklist/stream-attachment-read"] == true,
            );
            let run = self.attachment_tool(
                access,
                tool.name,
                (&input.project, input.args, modes),
                mutation,
                output,
            );
            return self.0.config.identity.without_mcp_scope(run).await;
        }
        let receipt = match self.dispatch_command(access, tool.name, &input, mutation).await {
            Ok(receipt) => receipt,
            Err(error) => return mutate_error(&input.id, error),
        };
        output.receipt_id = Some(receipt.command_id.clone());
        if tool.name == "message_send" {
            match self
                .message_wire(access, input.project.as_deref(), &receipt)
                .await
            {
                Ok(Some(raw)) => return raw_applied(output, raw),
                Ok(None) => (),
                Err(error) => return tool_failure(error.into()),
            }
        }
        let (status, value) = commands::wire_receipt(receipt, true, None, None);
        settled_reply(status, value, output)
    }
}

fn raw_applied(output: &mut ToolOutput, raw: String) -> Value {
    output.applied_receipt = true;
    output.raw = Some(raw_tool_result(&apply_applied_raw(raw)));
    Value::Null
}

fn mutate_error(id: &str, error: ReadError) -> Value {
    if let Some(wire) = commands::command_refusal_wire(id, &error) {
        return tool_result(true, wire);
    }
    if let ReadError::Auth(AuthError::Store(e)) = &error && e.code() == "STORE_UNAVAILABLE" {
        let details = if is_lock_contention(e.sqlstate()) { lock_contention_details() } else { json!({}) };
        return tool_result(true, json!({"command_id":id,"command_outcome":"unknown","error":{"code":"STORE_UNAVAILABLE","details":details}}));
    }
    tool_failure(error)
}

fn is_read_only_call(name: &str, args: &Value) -> bool {
    find_tool(name).is_some_and(|tool| tool.read_only)
        || (name == "attachment_read" && metadata_representation(args))
}

fn check_tool_arguments(tool: &Tool, args: &Value) -> Result<(), Value> {
    checklist_domain::catalog_rules::validate_arguments(&tool.schema, args)
}

#[cfg(test)]
#[test]
fn metadata_attachment_read_is_read_only_and_never_stamped_applied() {
    let dec = |a: &Value, r| {
        let ro = is_read_only_call("attachment_read", a);
        decorate_reply("attachment_read", ro, a, r, false)["structuredContent"].take()
    };
    let meta = json!({"project_id": "p", "representation": "metadata"});
    for a in [json!({"project_id": "p"}), meta] {
        assert!(is_read_only_call("attachment_read", &a));
        let ok = dec(&a, tool_result(false, json!({})));
        assert!(ok.get("write_outcome").is_none());
        let nf = tool_failure(ReadError::Rule("NOT_FOUND", json!({"field": "id"})));
        assert_eq!(dec(&a, nf)["write_outcome"], "rejected_before_execution");
    }
    let orig = json!({"project_id": "p", "representation": "original"});
    let ok = tool_result(false, json!({"command_outcome": "succeeded"}));
    assert!(!is_read_only_call("attachment_read", &orig));
    assert_eq!(dec(&orig, ok)["write_outcome"], "applied");
}

#[cfg(test)]
#[test]
fn every_scoped_tool_rejects_present_invalid_projects() {
    for tool in tools()
        .iter()
        .filter(|tool| tool.schema["properties"].get("project_id").is_some())
    {
        assert!(check_tool_arguments(tool, &json!({"project_id":"old-project-id"})).is_ok());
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
