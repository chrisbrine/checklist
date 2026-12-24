//! Delivery, message, and outstanding-reply recommendation builders (CL-722).
//! Opening the original message delivery always precedes acknowledgment or reply.

use super::capabilities::CallerCapabilities;
use super::model::{
    Advice, command_template, judgment, missing, pick_read, read_call, safe_str,
    try_session_inbox_project, try_task_context, try_triage_overview,
};
use serde_json::{Map, Value, json};

fn delivery_read_route(item: &Value) -> Option<Value> {
    let route_args = &item["read_route"]["arguments"];
    let mut args = Map::new();
    if let Some(notif) = safe_str(&route_args["notification_ref"]) {
        args.insert("notification_ref".into(), json!(notif));
    }
    let project = safe_str(&route_args["project_id"]).or_else(|| safe_str(&item["project_id"]));
    let delivery = safe_str(&route_args["delivery_id"]).or_else(|| safe_str(&item["delivery_id"]));
    if let Some(p) = project {
        args.insert("project_id".into(), json!(p));
    }
    if let Some(d) = delivery {
        args.insert("delivery_id".into(), json!(d));
    }
    if args.is_empty() {
        return None;
    }
    Some(read_call(
        "session_inbox",
        Value::Object(args),
        "Open the exact original message delivery via session_inbox before acknowledging or replying.",
    ))
}

fn reply_template(
    item: &Value,
    has_unread: bool,
    caps: &CallerCapabilities,
) -> (Option<Value>, Vec<Value>) {
    let project = safe_str(&item["project_id"]);
    let message_id = safe_str(&item["message_id"]);
    let (Some(project), Some(message_id)) = (project, message_id) else {
        return (None, Vec::new());
    };
    if !caps.permits(Some(project), "message_send") {
        return (None, Vec::new());
    }
    let mut args = json!({"project_id": project, "reply_to": message_id});
    if let Some(task_id) = safe_str(&item["task_id"]) {
        args["task_id"] = json!(task_id);
    } else if let Some(triage_id) = safe_str(&item["triage_id"]) {
        args["triage_id"] = json!(triage_id);
    }
    let desc = if has_unread {
        "Open the original message via session_inbox first, then send a linked reply with your authored body."
    } else {
        "Send a linked reply with your authored body after reviewing the original message."
    };
    let template = command_template("message_send", args, false, has_unread, desc);
    let missing_inputs = vec![missing(
        "body",
        "agent",
        "agent_authored_reply_after_reading_message",
        "Compose the linked reply body after reading the original message via session_inbox.",
    )];
    (Some(template), missing_inputs)
}

fn ack_template(item: &Value, caps: &CallerCapabilities, description: &str) -> Option<Value> {
    let project = safe_str(&item["project_id"])?;
    let delivery_id = safe_str(&item["delivery_id"])?;
    if !caps.permits(Some(project), "message_ack") {
        return None;
    }
    Some(command_template(
        "message_ack",
        json!({"project_id": project, "delivery_id": delivery_id}),
        false,
        true,
        description,
    ))
}

fn prepare_delivery_read(
    item: &mut Value,
    full_task_ctx: bool,
    task_desc: &str,
    fallback_desc: &str,
    caps: &CallerCapabilities,
) -> Value {
    let route = delivery_read_route(item);
    if let Some(ref exact) = route {
        item["read_route"] = exact.clone();
    }
    let project = safe_str(&item["project_id"]);
    let task_id = safe_str(&item["task_id"]);
    pick_read(
        caps,
        project,
        &[
            route,
            try_task_context(project, task_id, full_task_ctx, task_desc),
        ],
        fallback_desc,
    )
}

/// Attach `next_read`, `action_template`, `missing_inputs`, `judgment_needed`,
/// and a callable `next_action` to a `messages.needs_attention` or `messages.ordinary` row.
pub fn format_delivery_row(
    item: &mut Value,
    has_unread: bool,
    expects_reply: bool,
    caps: &CallerCapabilities,
) {
    let next_read = prepare_delivery_read(
        item,
        false,
        "Inspect the ticket context for this message.",
        "Inspect current session scope and grants before reading messages.",
        caps,
    );
    let (action_template, missing_inputs, judgment_needed) =
        classify_delivery(item, has_unread, expects_reply, caps);
    Advice {
        next_read,
        action_template,
        missing_inputs,
        judgment_needed,
        direct_command: false,
    }
    .apply(item);
}

fn classify_delivery(
    item: &Value,
    has_unread: bool,
    expects_reply: bool,
    caps: &CallerCapabilities,
) -> (Option<Value>, Vec<Value>, Value) {
    if expects_reply {
        let (tpl, miss) = reply_template(item, has_unread, caps);
        let reason = if has_unread {
            "Open the original message via session_inbox before acknowledging or replying, then compose the linked reply body."
        } else {
            "Read the original message via session_inbox and compose the linked reply body."
        };
        return (tpl, miss, judgment(true, "agent", reason));
    }
    if has_unread {
        let tpl = ack_template(
            item,
            caps,
            "Acknowledge this delivery only after opening and reading the original message via session_inbox.",
        );
        return (
            tpl,
            Vec::new(),
            judgment(
                true,
                "agent",
                "Open the original message via session_inbox before deciding whether to acknowledge or act on it.",
            ),
        );
    }
    (
        None,
        Vec::new(),
        judgment(
            true,
            "agent",
            "Review the message via session_inbox and decide whether follow-up action is required.",
        ),
    )
}

/// Attach callable read + template metadata to an `owner_direction` or `expected_reply`
/// attention item while preserving the original `session_inbox` delivery read route.
pub fn format_attention_delivery(
    item: &mut Value,
    is_owner_direction: bool,
    has_unread: bool,
    caps: &CallerCapabilities,
) {
    if !is_owner_direction {
        format_delivery_row(item, has_unread, true, caps);
        return;
    }
    let next_read = prepare_delivery_read(
        item,
        true,
        "Read full ticket context and unresolved owner directions.",
        "Inspect active session scope and grants before reading owner directions.",
        caps,
    );
    let (action_template, reason) = if has_unread {
        let tpl = ack_template(
            item,
            caps,
            "Acknowledge the owner direction only after opening and reading it via session_inbox.",
        );
        (
            tpl,
            "Open the original owner direction via session_inbox before acknowledging it and applying it to the ticket.",
        )
    } else {
        (
            None,
            "Review the unaddressed owner direction via session_inbox and inspect task_context before addressing it.",
        )
    };
    Advice {
        next_read,
        action_template,
        missing_inputs: Vec::new(),
        judgment_needed: judgment(true, "agent", reason),
        direct_command: false,
    }
    .apply(item);
}

pub(super) fn enrich_outstanding_reply(item: &mut Value, caps: &CallerCapabilities) {
    let project = safe_str(&item["project_id"]);
    let message_id = safe_str(&item["message_id"]);
    let task_id = safe_str(&item["task_id"]);
    let triage_id = safe_str(&item["triage_id"]);
    let delivery_list = project.zip(message_id).map(|(p, m)| {
        let mut args = json!({"project_id": p, "message_id": m});
        if let Some(tid) = task_id {
            args["task_id"] = json!(tid);
        } else if let Some(tr) = triage_id {
            args["triage_id"] = json!(tr);
        }
        read_call(
            "message_delivery_list",
            args,
            "Inspect per-recipient delivery and reply state for this sent message.",
        )
    });
    let next_read = pick_read(
        caps,
        project,
        &[
            delivery_list,
            try_task_context(
                project,
                task_id,
                false,
                "Inspect ticket context for the pending reply.",
            ),
            try_triage_overview(
                project,
                triage_id,
                "Inspect Triage overview for the pending reply.",
            ),
            try_session_inbox_project(project, "Inspect scoped inbox deliveries."),
        ],
        "Inspect active session scope and grants.",
    );
    Advice::read_only(
        next_read,
        judgment(
            true,
            "agent",
            "Check delivery status and decide whether to wait for recipients, follow up, or withdraw the expected reply.",
        ),
    )
    .apply(item);
}
