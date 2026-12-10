use super::*;

/// An explicit replay ID can still be reported if the channel breaks before
/// the broker responds. IDs used by receipt reads do not identify new writes.
pub fn requested_write_id(request: &Value) -> Option<Uuid> {
    if request["method"] != "tools/call" {
        return None;
    }
    let params = &request["params"];
    let name = params["name"].as_str()?;
    if receipt_read(name) {
        return None;
    }
    let argument = crate::commands::mcp::existing_id(params["arguments"].get("command_id")).ok()?;
    let meta =
        crate::commands::mcp::existing_id(params["_meta"].get(crate::commands::mcp::COMMAND_ID))
            .ok()?;
    match (argument, meta) {
        (Some(arg), Some(meta)) if arg != meta => None,
        (arg, meta) => arg.or(meta),
    }
}

pub(in crate::commands::mcp) fn receipt_read(name: &str) -> bool {
    matches!(name, "command_status" | "operation_get" | "operation_wait")
}

pub fn dispatch_acknowledgment(id: &Value, command: Option<Uuid>) -> Value {
    json!({"id":id,"acknowledged_command_id":command})
}

/// A notice for a read carries a null command ID. It still fences cancellation.
pub fn dispatched_command(frame: &Value, id: &Value) -> io::Result<Option<Option<Uuid>>> {
    let Some(command) = frame.get("dispatch_command_id") else {
        return Ok(None);
    };
    if frame["id"] != *id {
        return Err(io::Error::other("wrong Checklist broker dispatch ID"));
    }
    if command.is_null() {
        return Ok(Some(None));
    }
    command
        .as_str()
        .and_then(|value| Uuid::parse_str(value).ok())
        .map(|command| Some(Some(command)))
        .ok_or_else(|| io::Error::other("invalid Checklist broker command ID"))
}
