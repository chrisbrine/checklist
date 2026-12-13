//! Published inputs that a handler does not implement yet, each owned by an
//! open ticket or a documented fixture limit. A refused input whose call is
//! accepted fails the probe, so the owning ticket removes its entry when it
//! lands. An ignored input is accepted without effect; the probe reports it.

type Entry = (&'static [&'static str], &'static [&'static str], &'static str);

const KNOWN_REFUSALS: &[Entry] = &[
    (
        &["attachment_read"],
        &["expected_revision"],
        "CL-596: lease parser rejects legacy revision",
    ),
    (
        &["codex_thread_start"],
        &["expected_revision"],
        "CL-599: strict native handoff parser",
    ),
    (
        &["review_record"],
        &["reason"],
        "CL-594: reason on verdicts other than pass or fail",
    ),
    (
        &["policy_acknowledge"],
        &["<minimum>", "expected_revision", "task_id"],
        "CL-600: required project and policy inputs",
    ),
    (
        &[
            "project_archive",
            "project_edit",
            "project_settings_save",
            "policy_apply",
        ],
        &["<minimum>"],
        "CL-600: required project and policy inputs",
    ),
    (
        &["task_edit"],
        &["<minimum>"],
        "CL-603: task create and edit input shapes",
    ),
    (
        &["task_bulk_edit"],
        &["changes.triage"],
        "CL-593: bulk Triage membership change",
    ),
    (
        &["human_request_create"],
        &["supersedes_answer_id", "supersede_reason"],
        "Requires a matching earlier owner answer and the paired field",
    ),
    (
        &["attachment_add"],
        &["path", "source"],
        "Broker stages local paths before server dispatch",
    ),
    (
        &["project_icon_import"],
        &["path"],
        "Broker stages local paths before server dispatch",
    ),
];

const IGNORED: &[Entry] = &[
    (
        &["service_info"],
        &["project_id"],
        "CL-599: direct service diagnostics do not select a project",
    ),
    (
        &["session_inbox"],
        &["attempt_id", "cursor", "limit"],
        "CL-598: session inbox attempt selection and paging",
    ),
];

pub(super) fn known_refusal(name: &str, field: &str) -> Option<&'static str> {
    find(KNOWN_REFUSALS, name, field)
}

pub(super) fn ignored(name: &str, field: &str) -> Option<&'static str> {
    find(IGNORED, name, field)
}

fn find(entries: &[Entry], name: &str, field: &str) -> Option<&'static str> {
    entries.iter().find_map(|(tools, fields, reason)| {
        (tools.contains(&name) && fields.contains(&field)).then_some(*reason)
    })
}
