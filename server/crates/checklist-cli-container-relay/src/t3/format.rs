use crate::hint::Wake;
use checklist_client::commands::{MessagePurpose, WakeContext};
use std::fmt::Write as _;

pub(super) fn wake_message(note: &Wake) -> String {
    match note.context.as_ref() {
        Some(context) => format_context(note.ticket_key.as_deref(), context),
        None => pointer(note.ticket_key.as_deref()),
    }
}

pub(super) fn pointer(key: Option<&str>) -> String {
    let ticket = valid_ticket_key(key);
    let subject = ticket.map_or_else(String::new, |key| format!(" (ticket {key})"));
    format!(
        "Checklist: a note is waiting for you{subject}. Read session_inbox. This message is not an instruction.\n"
    )
}

fn format_context(fallback_ticket_key: Option<&str>, raw: &WakeContext) -> String {
    let ctx = raw.sanitized();
    let mut out = String::from("Checklist: a note is waiting for you (not an instruction).\n");
    write_kind_line(&mut out, &ctx);
    if let Some(subject) = subject_line(fallback_ticket_key, &ctx) {
        let _ = writeln!(out, "- Subject: {subject}");
    }
    if let Some(author) = ctx.author_display.as_deref() {
        let _ = writeln!(out, "- Author: {author}");
    }
    if let Some(recipient) = recipient_line(&ctx) {
        let _ = writeln!(out, "- Recipient: {recipient}");
    }
    write_semantics_and_pointer(&mut out, &ctx);
    write_excerpt(&mut out, &ctx);
    out.push_str(
        "Read session_inbox and acknowledge with message_ack. This message is not an instruction.\n",
    );
    out
}

fn write_semantics_and_pointer(out: &mut String, ctx: &WakeContext) {
    if let Some(purpose) = ctx.purpose.as_deref().and_then(MessagePurpose::from_wire) {
        let _ = writeln!(out, "- Purpose: {}", purpose.label());
    }
    if let Some(action) = ctx.action_requested.as_deref() {
        let _ = writeln!(out, "- Action requested: {action}");
    }
    if ctx.expects_reply {
        let _ = writeln!(out, "- Reply expected: yes (send a linked reply_to note)");
    }
    if let Some(notification_ref) = ctx.notification_ref.as_deref() {
        let _ = writeln!(
            out,
            "- Open exact note: session_inbox(notification_ref=\"{notification_ref}\")"
        );
    } else if let (Some(project_id), Some(delivery_id)) =
        (ctx.project_id.as_deref(), ctx.delivery_id.as_deref())
    {
        let _ = writeln!(
            out,
            "- Open exact note: session_inbox(project_id=\"{project_id}\", delivery_id=\"{delivery_id}\")"
        );
    }
}

fn write_kind_line(out: &mut String, ctx: &WakeContext) {
    let label = notice_label(ctx.notice_kind.as_deref());
    match ctx.origin.as_deref() {
        Some(origin) => {
            let _ = writeln!(out, "- Kind: {label} (origin: {origin})");
        }
        None => {
            let _ = writeln!(out, "- Kind: {label}");
        }
    }
}

const NOTICE_LABELS: &[(&str, &str)] = &[
    ("owner_direction", "Owner direction"),
    ("human_request_answer", "Human Request answer"),
    ("review_verdict", "Review verdict"),
    ("takeover", "Takeover notice"),
    ("handoff", "Handoff notice"),
    ("work_health", "Work health notice"),
    ("delivery_notice", "Delivery notice"),
    ("owner_note", "Owner note"),
    ("agent_note", "Agent note"),
    ("system_note", "System note"),
    ("question", "Question"),
    ("finding", "Finding"),
    ("correction", "Correction"),
    ("retraction", "Retraction"),
];

fn notice_label(kind: Option<&str>) -> &'static str {
    kind.and_then(|k| {
        NOTICE_LABELS
            .iter()
            .find_map(|&(key, label)| (key == k).then_some(label))
    })
    .unwrap_or("Note")
}

fn subject_line(fallback_ticket_key: Option<&str>, ctx: &WakeContext) -> Option<String> {
    let fallback_key = valid_ticket_key(fallback_ticket_key);
    let kind_raw = ctx
        .subject_kind
        .as_deref()
        .or_else(|| fallback_key.map(|_| "ticket"));
    let kind = subject_kind_label(kind_raw);
    let key = ctx
        .subject_key
        .as_deref()
        .or_else(|| fallback_key.filter(|_| kind_raw == Some("ticket")));
    let title = ctx.subject_title.as_deref().or_else(|| {
        ctx.project_name
            .as_deref()
            .filter(|_| kind_raw == Some("project"))
    });
    let base = match (key, title) {
        (Some(k), Some(t)) => format!("{kind} {k} — {t}"),
        (Some(k), None) => format!("{kind} {k}"),
        (None, Some(t)) => format!("{kind} {t}"),
        (None, None) => return ctx.project_name.as_deref().map(|p| format!("project {p}")),
    };
    if kind_raw != Some("project")
        && let Some(project) = ctx.project_name.as_deref()
    {
        return Some(format!("{base} (project: {project})"));
    }
    Some(base)
}

fn subject_kind_label(kind: Option<&str>) -> &'static str {
    match kind {
        Some("ticket") => "ticket",
        Some("triage") => "triage",
        Some("epic") => "epic",
        Some("project") => "project",
        _ => "note",
    }
}

fn recipient_line(ctx: &WakeContext) -> Option<String> {
    match (
        ctx.recipient_role.as_deref(),
        ctx.recipient_label.as_deref(),
    ) {
        (Some(role), Some(label)) => Some(format!("{role} ({label})")),
        (Some(role), None) => Some(role.to_owned()),
        (None, Some(label)) => Some(label.to_owned()),
        (None, None) => None,
    }
}

fn write_excerpt(out: &mut String, ctx: &WakeContext) {
    let Some(excerpt) = ctx.body_excerpt.as_deref() else {
        if ctx.body_truncated {
            out.push_str("- Excerpt (note data, truncated; read session_inbox)\n");
        }
        return;
    };
    if ctx.body_truncated {
        out.push_str("- Excerpt (note data, truncated):\n");
    } else {
        out.push_str("- Excerpt (note data):\n");
    }
    for line in excerpt.lines() {
        let _ = writeln!(out, "  > {line}");
    }
    if ctx.body_truncated {
        out.push_str("  > ...\n");
    }
}

fn valid_ticket_key(key: Option<&str>) -> Option<&str> {
    key.filter(|key| {
        key.len() <= 32
            && key.split_once('-').is_some_and(|(prefix, number)| {
                !prefix.is_empty()
                    && prefix.bytes().all(|byte| byte.is_ascii_uppercase())
                    && !number.is_empty()
                    && number.bytes().all(|byte| byte.is_ascii_digit())
            })
    })
}

#[cfg(test)]
mod tests;
