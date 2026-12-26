use serde_json::{Map, Value, json};

pub struct LeaseSelector<'a> {
    pub project_id: &'a str,
    pub attachment_id: &'a str,
    pub representation: &'a str,
    pub object_version: i64,
}

fn affected_selector(
    attachment_id: &str,
    representation: &str,
    object_version: i64,
    offset: u64,
    length: u64,
) -> Value {
    json!({
        "attachment_id": attachment_id, "representation": representation,
        "object_version": object_version, "offset": offset, "length": length,
    })
}

pub fn check_lease_bounds(
    (size, offset, length): (u64, u64, u64),
    whole_stream: bool,
    object_limit: u64,
    range_bytes: u64,
) -> Result<(), (&'static str, Value, Value)> {
    let range_limit = if whole_stream { size } else { range_bytes };
    let limits = [
        ("size", object_limit, size),
        ("offset", size, offset),
        ("length", range_limit, length),
        ("length", size.saturating_sub(offset), length),
    ];
    if let Some((field, max, got)) = limits.iter().find(|(_, max, got)| got > max) {
        return Err((field, json!({"max": max}), json!(got)));
    }
    if length == 0 && size != 0 {
        return Err(("length", json!({"min": 1}), json!(0)));
    }
    Ok(())
}

pub fn transfer_header_mismatch(
    fields: &Map<String, Value>,
    ranged: bool,
    range: &str,
    (offset, length, size): (u64, u64, u64),
) -> (Value, Value) {
    let names: Vec<&String> = fields.keys().collect();
    let expected = if ranged {
        json!({"names":["range","x-checklist-grant"],"range":range})
    } else {
        json!({"names":["x-checklist-grant"],"offset":0,"length":size})
    };
    let got = json!({"names":names,"range":fields.get("range"),"offset":offset,"length":length});
    (expected, got)
}

pub fn enrich_transfer_unavailable(
    details: &mut Value,
    lease: &LeaseSelector<'_>,
    (offset, length): (u64, u64),
    data: &Value,
) {
    let unavailable = &data["transfer_unavailable"];
    let reason = unavailable["reason"].as_str().unwrap_or_default();
    let selector = if unavailable["affected_selector"].is_object() {
        unavailable["affected_selector"].clone()
    } else {
        affected_selector(
            lease.attachment_id,
            lease.representation,
            lease.object_version,
            offset,
            length,
        )
    };
    let next = if unavailable["next_step"].is_object() {
        unavailable["next_step"].clone()
    } else {
        transfer_unavailable_next_step(
            lease.project_id,
            lease.attachment_id,
            lease.representation,
            reason,
        )
    };
    if let Some(fields) = details.as_object_mut() {
        fields.insert("reason".into(), json!(reason));
        fields.insert("affected_selector".into(), selector);
        fields.insert("next_step".into(), next);
    }
}

pub fn lease_refusal_details(
    reply: &Value,
    lease: &LeaseSelector<'_>,
    offset: u64,
    length: u64,
) -> Value {
    let code = reply["error"]["code"].as_str().unwrap_or_default();
    let server_details = &reply["error"]["details"];
    let selector = if server_details["affected_selector"].is_object() {
        server_details["affected_selector"].clone()
    } else {
        affected_selector(
            lease.attachment_id,
            lease.representation,
            lease.object_version,
            offset,
            length,
        )
    };
    let next = if server_details["next_step"].is_object() {
        server_details["next_step"].clone()
    } else {
        lease_refusal_next_step(lease.project_id, lease.attachment_id, code)
    };
    let mut details = json!({
        "server_error": reply["error"]["code"],
        "command_id": reply["command_id"],
        "affected_selector": selector,
        "next_step": next,
    });
    if server_details.is_object() {
        details["server_details"] = server_details.clone();
    }
    details
}

fn next_step(tool: &str, arguments: Value, reason: &str) -> Value {
    json!({"tool": tool, "arguments": arguments, "reason": reason})
}

fn transfer_unavailable_next_step(
    project: &str,
    attachment_id: &str,
    representation: &str,
    reason: &str,
) -> Value {
    match reason {
        "read_hold_closed" | "read_hold_expiring" => next_step(
            "attachment_read",
            json!({"project_id": project, "attachment_id": attachment_id, "representation": representation}),
            "Start a fresh attachment_read without reusing the stale hold.",
        ),
        "ticket_unavailable" => next_step(
            "task_list",
            json!({"project_id": project}),
            "Inspect accessible tickets because the attachment ticket is unavailable.",
        ),
        _ => next_step(
            "attachment_read",
            json!({"project_id": project, "attachment_id": attachment_id, "representation": "metadata"}),
            "Read current attachment metadata and availability without substituting preview bytes.",
        ),
    }
}

fn lease_refusal_next_step(project: &str, attachment_id: &str, code: &str) -> Value {
    match code {
        "NOT_FOUND" => next_step(
            "attachment_list",
            json!({"project_id": project}),
            "List ticket attachments to locate the current attachment.",
        ),
        "FORBIDDEN" | "CAPABILITY_FORBIDDEN" => next_step(
            "project_list",
            json!({}),
            "Verify active project grants and attachment read permissions.",
        ),
        "UNAUTHENTICATED" | "NOT_AUTHORIZED" => next_step(
            "service_info",
            json!({}),
            "Re-authenticate and verify active session access.",
        ),
        _ => next_step(
            "attachment_read",
            json!({"project_id": project, "attachment_id": attachment_id, "representation": "metadata"}),
            "Read current attachment metadata and availability without substituting preview bytes.",
        ),
    }
}
