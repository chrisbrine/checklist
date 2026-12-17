use super::*;
use serde_json::json;

const PROTECTED_CASES: &[(&str, &str, &str)] = &[
    (
        r#"{"origin":"owner_verified","kind":"note","protected_notice":"human_request_answer"}"#,
        "human_request_answer",
        "human_ui",
    ),
    (
        r#"{"origin":"agent","kind":"note","protected_notice":"verdict"}"#,
        "review_verdict",
        "agent",
    ),
    (
        r#"{"origin":"owner_verified","kind":"note","protected_notice":"verdict"}"#,
        "review_verdict",
        "human_ui",
    ),
    (
        r#"{"origin":"agent","kind":"note","protected_notice":"takeover"}"#,
        "takeover",
        "agent",
    ),
    (
        r#"{"origin":"agent","kind":"note","protected_notice":"handoff"}"#,
        "handoff",
        "agent",
    ),
    (
        r#"{"origin":"system","kind":"note","protected_notice":"work_health"}"#,
        "work_health",
        "system",
    ),
    (
        r#"{"origin":"system","kind":"note","has_delivery_notice":true}"#,
        "delivery_notice",
        "system",
    ),
    (
        r#"{"origin":"agent","kind":"note","has_triage_takeover":true,"recipient_role":"prior_orchestrator"}"#,
        "takeover",
        "agent",
    ),
    (
        r#"{"origin":"owner_verified","kind":"note","requires_action":true}"#,
        "owner_direction",
        "human_ui",
    ),
];

const ORDINARY_CASES: &[(&str, &str, &str)] = &[
    (
        r#"{"origin":"owner_verified","kind":"note"}"#,
        "owner_note",
        "human_ui",
    ),
    (r#"{"origin":"agent","kind":"note"}"#, "agent_note", "agent"),
    (
        r#"{"origin":"system","kind":"note"}"#,
        "system_note",
        "system",
    ),
    (
        r#"{"origin":"agent","kind":"question"}"#,
        "question",
        "agent",
    ),
    (r#"{"origin":"agent","kind":"finding"}"#, "finding", "agent"),
    (
        r#"{"origin":"owner_verified","kind":"correction"}"#,
        "correction",
        "human_ui",
    ),
    (
        r#"{"origin":"owner_verified","kind":"retraction"}"#,
        "retraction",
        "human_ui",
    ),
];

#[test]
fn strips_ansi_escapes_control_chars_and_bidi_controls() {
    let raw = WakeContextRaw {
        project_name: Some("\x1b[31mCheck\x1b[0mlist\x07\nInjected".into()),
        subject_kind: Some("ticket".into()),
        subject_key: Some("CL-711\r\n".into()),
        subject_title: Some("\x1b]8;;https://evil\x07Title\x1b\\\u{202e}Spoof\x00".into()),
        origin: Some("owner_verified".into()),
        kind: Some("note".into()),
        requires_action: true,
        protected_notice: None,
        has_delivery_notice: false,
        has_triage_takeover: false,
        author_display: Some("Owner\t\u{200f}Name".into()),
        recipient_role: Some("handler\n".into()),
        recipient_label: Some("Also   sent\t\tto\r\nOrchestrator".into()),
        body_prefix: Some(
            "\x1b[1;32mLine 1\x1b[0m\r\n\x00\x01\n\n\u{009b}31mLine 2\u{2028}Line 3\u{2029}Line 4\nLine 5"
                .into(),
        ),
        body_longer: false,
    };
    let ctx = raw.into_context();
    assert_eq!(ctx.project_name.as_deref(), Some("Checklist Injected"));
    assert_eq!(ctx.subject_key.as_deref(), Some("CL-711"));
    assert_eq!(ctx.subject_title.as_deref(), Some("TitleSpoof"));
    assert_eq!(ctx.notice_kind.as_deref(), Some("owner_direction"));
    assert_eq!(ctx.origin.as_deref(), Some("human_ui"));
    assert_eq!(ctx.author_display.as_deref(), Some("Owner Name"));
    assert_eq!(ctx.recipient_role.as_deref(), Some("handler"));
    assert_eq!(
        ctx.recipient_label.as_deref(),
        Some("Also sent to Orchestrator")
    );
    assert_eq!(
        ctx.body_excerpt.as_deref(),
        Some("Line 1\nLine 2\nLine 3\nLine 4")
    );
    assert!(ctx.body_truncated);
}

#[test]
fn bounds_long_utf8_fields_without_splitting_scalar_values() {
    let ctx = WakeContext {
        project_name: Some("P".repeat(120)),
        subject_title: Some("🚀".repeat(60)),
        body_excerpt: Some("é".repeat(300)),
        ..WakeContext::default()
    }
    .sanitized();
    let project = ctx.project_name.unwrap();
    assert!(project.len() <= MAX_PROJECT_NAME_BYTES && project.ends_with("..."));
    let title = ctx.subject_title.unwrap();
    assert!(title.len() <= MAX_SUBJECT_TITLE_BYTES && title.ends_with("..."));
    assert!(ctx.body_excerpt.unwrap().len() <= MAX_BODY_EXCERPT_BYTES);
    assert!(ctx.body_truncated);
}

#[test]
fn classifies_every_notice_kind_truthfully() {
    for &(raw, expected_kind, expected_origin) in
        PROTECTED_CASES.iter().chain(ORDINARY_CASES.iter())
    {
        let ctx = serde_json::from_str::<WakeContextRaw>(raw)
            .unwrap()
            .into_context();
        assert_eq!(ctx.notice_kind.as_deref(), Some(expected_kind));
        assert_eq!(ctx.origin.as_deref(), Some(expected_origin));
    }
}

#[test]
fn deserialization_tolerates_missing_and_future_fields() {
    let ctx: WakeContext = serde_json::from_value(json!({
        "notice_kind": "owner_note",
        "future_v2_field": {"nested": true}
    }))
    .unwrap();
    assert_eq!(ctx.notice_kind.as_deref(), Some("owner_note"));
    assert!(ctx.body_excerpt.is_none());
    assert!(!ctx.body_truncated);
}

#[test]
fn sanitizes_pointer_and_semantics_fields_and_drops_malformed_notification_refs() {
    let ctx = WakeContext {
        project_id: Some("proj-1\n".into()),
        delivery_id: Some("del-1\x1b[31m".into()),
        message_id: Some("msg-1".into()),
        purpose: Some("blocker".into()),
        action_requested: Some("Unblock\t\nnow".into()),
        expects_reply: true,
        notification_ref: Some("valid_Token-123".into()),
        ..WakeContext::default()
    }
    .sanitized();
    assert_eq!(ctx.project_id.as_deref(), Some("proj-1"));
    assert_eq!(ctx.delivery_id.as_deref(), Some("del-1"));
    assert_eq!(ctx.message_id.as_deref(), Some("msg-1"));
    assert_eq!(ctx.purpose.as_deref(), Some("blocker"));
    assert_eq!(ctx.action_requested.as_deref(), Some("Unblock now"));
    assert!(ctx.expects_reply);
    assert_eq!(ctx.notification_ref.as_deref(), Some("valid_Token-123"));

    let bad = WakeContext {
        notification_ref: Some("bad token with spaces\n".into()),
        ..WakeContext::default()
    }
    .sanitized();
    assert!(bad.notification_ref.is_none());
}
