//! Published inputs that the registry fixture cannot exercise, each with its
//! reason. A ticket whose fix is not on main yet may also add an entry. An
//! entry whose call the handler accepts fails the probe, so it is removed when
//! it is no longer needed. There is no "accepted but ignored" entry: every
//! published field must work.

type Entry = (&'static [&'static str], &'static [&'static str], &'static str);

const KNOWN_REFUSALS: &[Entry] = &[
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

pub(super) fn known_refusal(name: &str, field: &str) -> Option<&'static str> {
    KNOWN_REFUSALS.iter().find_map(|(tools, fields, reason)| {
        (tools.contains(&name) && fields.contains(&field)).then_some(*reason)
    })
}
