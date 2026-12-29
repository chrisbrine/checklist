mod attachments;
#[cfg(test)]
mod file_scopes_tests;
mod integration_meta;
#[cfg(test)]
mod tests;
use super::output::{command_input, receipt_locator};
use super::*;
use attachments::{metadata_representation, object_mutation};
use checklist_api::base::mcp::{
    reconciliation::{is_lock_contention, lock_contention_details},
    recovery::apply_applied_raw,
    wire_format::maybe_compact_tool_result as tool_res,
};
use checklist_api_registry_core::{
    addressed_error_body, command_refusal_wire, decorate_addressed_receipt,
    inject_raw_reconciliation, wait_duration, wire_receipt,
};
use checklist_domain::catalog_rules::normalize_read;
#[cfg(test)]
use integration_meta::apply_check_start_meta;

pub(super) struct ToolCall<'a> {
    pub(super) access: &'a str,
    pub(super) name: &'a str,
    pub(super) params: &'a Value,
    pub(super) raw: &'a str,
    pub(super) inbox_budget: InboxBudget,
    pub(super) ext: &'a Extensions,
    pub(super) transport: Option<&'a ReceiptWaitDeadline>,
    pub(super) result_format: McpResultFormat,
}

impl McpService {
    pub(super) async fn call_tool(&self, call: ToolCall<'_>, output: &mut ToolOutput) -> Value {
        let args = call.params.get("arguments").cloned().unwrap_or(json!({}));
        let (name, read_only) = (call.name, is_read_only_call(call.name, &args));
        let reply = self.dispatch_tool(call, args.clone(), output).await;
        let reply = decorate_reply(name, read_only, &args, reply, output.applied_receipt);
        output.call = Some((name.to_owned(), args));
        reply
    }
    async fn dispatch_tool(
        &self,
        call: ToolCall<'_>,
        mut args: Value,
        output: &mut ToolOutput,
    ) -> Value {
        let (access, name, fmt) = (call.access, call.name, call.result_format);
        if let Some(refusal) = reject_integration_credentials(name, &args, fmt) {
            return refusal;
        }
        let Some(tool) = find_tool(name) else {
            return err_code("TOOL_UNAVAILABLE", fmt);
        };
        match self.permitted_tool(access, tool).await {
            Ok(true) => (),
            Ok(false) => return err_code("FORBIDDEN", fmt),
            Err(error) => return tool_failure_for(error.into(), fmt),
        }
        if name != "review_context"
            && let Err(details) = check_tool_arguments(tool, &args)
        {
            return tool_failure_for(ReadError::Rule("INVALID_INPUT", details), fmt);
        }
        if name == "attachment_read" && metadata_representation(&args) {
            return self.read_attachment_uncached(access, name, args).await;
        }
        if tool.read_only {
            normalize_read(name, &mut args);
            return self.read_tool(tool, args, call, output).await;
        }
        self.mutate_tool(tool, args, call, output).await
    }
    async fn read_tool(
        &self,
        tool: &Tool,
        args: Value,
        call: ToolCall<'_>,
        output: &mut ToolOutput,
    ) -> Value {
        let (access, fmt) = (call.access, call.result_format);
        if matches!(tool.name, "history_list" | "session_inbox") {
            return match self
                .raw_read(call.ext, access, tool.name, &args, call.inbox_budget)
                .await
            {
                Ok((data, permit)) => set_raw_held(output, data, permit),
                Err(error) => tool_failure_for(error, fmt),
            };
        }
        let result = match tool.name {
            "service_info" => {
                self.core
                    .service_info(Some(access), args["project_id"].as_str())
                    .await
            }
            "command_status" | "operation_get" | "operation_wait" => {
                return self.receipt_tool(&call, &args, output).await;
            }
            "attachment_missing_list" | "storage_missing_list" => {
                return self.read_attachment_uncached(access, tool.name, args).await;
            }
            _ => self.dispatch.read_named(access, tool.name, &args).await,
        };
        match result {
            Ok(data) => tool_res(false, data, fmt),
            Err(error) => tool_failure_for(error, fmt),
        }
    }
    async fn read_attachment_uncached(&self, access: &str, name: &str, args: Value) -> Value {
        let id = &self.core.config().identity;
        let run: futures_util::future::BoxFuture<'_, Value> =
            Box::pin(self.read_attachment_tool(access, name, args));
        id.without_mcp_scope(run).await
    }
    async fn receipt_tool(&self, call: &ToolCall<'_>, args: &Value, out: &mut ToolOutput) -> Value {
        let fmt = call.result_format;
        let wait = match receipt_wait(call.name, args) {
            Ok(w) => w,
            Err(e) => return tool_failure_for(e.into(), fmt),
        };
        let _slot = match wait.as_ref().map(|_| self.core.wait_slots().try_acquire()) {
            Some(Ok(s)) => Some(s),
            Some(Err(_)) => return err_code("OPERATION_WAIT_BUSY", fmt),
            None => None,
        };
        let locator = match receipt_locator(call.name, args) {
            Ok(l) => l,
            Err(e) => return tool_failure_for(e.into(), fmt),
        };
        let proj = args["project_id"].as_str();
        let awaited = self
            .dispatch
            .await_addressed(call.access, locator, proj, wait, call.transport)
            .await;
        out.authority = awaited.authority;
        let addr = awaited.address.as_ref();
        match awaited.result {
            Ok((receipt, Some(raw), _, _)) => {
                out.receipt_id = Some(receipt.command_id);
                let text = apply_applied_raw(inject_raw_reconciliation(raw, addr, Some("agent")));
                set_raw(out, text, true)
            }
            Ok((receipt, None, finished, waiting)) => {
                out.receipt_id = Some(receipt.command_id.clone());
                let (status, mut value) = wire_receipt(receipt, false, finished, waiting);
                decorate_addressed_receipt(
                    &mut value,
                    addr,
                    Some("agent"),
                    awaited.attachment_recovery,
                );
                settled_reply(status, value, fmt, out)
            }
            Err(error) => tool_res(true, addressed_error_body(&error, addr, Some("agent")), fmt),
        }
    }
    async fn mutate_tool(
        &self,
        tool: &Tool,
        args: Value,
        call: ToolCall<'_>,
        output: &mut ToolOutput,
    ) -> Value {
        let (access, fmt) = (call.access, call.result_format);
        let input = match command_input(tool, args, &call) {
            Ok(input) => input,
            Err(error) => return tool_failure_for(error.into(), fmt),
        };
        let admission = call.params["_meta"]["checklist/command-admission"].as_str();
        let mutation = Mutation {
            command_id: &input.id,
            admission,
            signature: None,
        };
        if object_mutation(tool.name) {
            let m = &call.params["_meta"];
            let modes = (
                m["checklist/bounded-attachment-read"] == true,
                m["checklist/stream-attachment-read"] == true,
            );
            let run: futures_util::future::BoxFuture<'_, Value> = Box::pin(self.attachment_tool(
                access,
                tool.name,
                (&input.project, input.args, modes),
                mutation,
                output,
            ));
            return self.core.config().identity.without_mcp_scope(run).await;
        }
        let (receipt, ephemeral_webhook) =
            match integration_meta::dispatch_mutation(self, access, tool.name, &input, mutation)
                .await
            {
                Ok(pair) => pair,
                Err(error) => return mutate_error(&input.id, error, fmt),
            };
        output.receipt_id = Some(receipt.command_id.clone());
        if tool.name == "message_send" {
            let msg = self
                .dispatch
                .message_wire(access, input.project.as_deref(), &receipt)
                .await;
            match msg {
                Ok(Some(raw)) => return set_raw(output, apply_applied_raw(raw), true),
                Ok(None) => (),
                Err(error) => return tool_failure_for(error.into(), fmt),
            }
        }
        let (status, mut value) = wire_receipt(receipt, true, None, None);
        integration_meta::attach_webhook_secret(&mut value, status, ephemeral_webhook);
        if tool.name == "integration_check_start" && status == StatusCode::ACCEPTED {
            integration_meta::attach_check_start_meta(self, &mut value, &input).await;
        }
        settled_reply(status, value, fmt, output)
    }
}

fn err_code(code: &str, fmt: McpResultFormat) -> Value {
    tool_res(true, json!({"error":{"code":code,"details":{}}}), fmt)
}

pub(super) fn reject_integration_credentials(
    name: &str,
    args: &Value,
    fmt: McpResultFormat,
) -> Option<Value> {
    if !(name.starts_with("integration_") || name.starts_with("external_item_")) {
        return None;
    }
    checklist_api_integrations::sanitize::reject_raw_credentials_in_json(args)
        .err()
        .map(|err| tool_failure_for(err.into_read_error(), fmt))
}

fn set_raw_held(
    output: &mut ToolOutput,
    raw: String,
    permit: Option<tokio::sync::OwnedSemaphorePermit>,
) -> Value {
    output.raw_permit = permit;
    set_raw(output, raw, false)
}

fn set_raw(output: &mut ToolOutput, raw: String, applied: bool) -> Value {
    output.applied_receipt |= applied;
    output.raw = Some(raw);
    Value::Null
}

fn mutate_error(id: &str, error: ReadError, fmt: McpResultFormat) -> Value {
    if let Some(wire) = command_refusal_wire(id, &error) {
        return tool_res(true, wire, fmt);
    }
    if let ReadError::Auth(AuthError::Store(e)) = &error
        && e.code() == "STORE_UNAVAILABLE"
    {
        let d = is_lock_contention(e.sqlstate())
            .then(lock_contention_details)
            .unwrap_or_else(|| json!({}));
        let b = json!({"command_id":id,"command_outcome":"unknown","error":{"code":"STORE_UNAVAILABLE","details":d}});
        return tool_res(true, b, fmt);
    }
    tool_failure_for(error, fmt)
}

fn is_read_only_call(name: &str, args: &Value) -> bool {
    find_tool(name).is_some_and(|t| t.read_only)
        || (name == "attachment_read" && metadata_representation(args))
}

fn check_tool_arguments(tool: &Tool, args: &Value) -> Result<(), Value> {
    checklist_domain::catalog_rules::validate_arguments(&tool.schema, args)
}

pub(super) fn receipt_wait(name: &str, args: &Value) -> Result<Option<Duration>, Error> {
    if name != "operation_wait" {
        return Ok(None);
    }
    let s = args
        .get("timeout_seconds")
        .map_or(Some(45.0), Value::as_f64);
    s.and_then(|v| wait_duration(v).ok())
        .map(Some)
        .ok_or(Error::InvalidInput)
}
