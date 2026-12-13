//! The arguments each media command needs. The service checks them before it
//! resolves keys or loads any record, so a call without one is refused as
//! input rather than by that lookup.

use checklist_store_media_authoring::Method as Authoring;
use checklist_store_media_decisions::{Fault, Method as Decision};
use serde_json::Value;

pub(crate) fn authoring(
    method: Authoring,
    args: &Value,
) -> Result<(), checklist_store_projects::Fault> {
    use Authoring::*;
    let fields: &[&str] = match method {
        TypeRevise | TypeRetire | TypeRestore => &["type_id", "expected_revision"],
        TypeAdopt => &[
            "type_id",
            "expected_revision",
            "type_revision_id",
            "observed_type_token",
        ],
        TypeAdoptStarter => &["starter", "expected_revision"],
        RoundCreate => &["type_id", "title"],
        RoundLinkTask => &["round_id", "expected_revision", "task_id"],
        RoundCancel => &["round_id", "expected_revision", "reason"],
        RoundArchive => &["round_id", "expected_revision"],
        ItemLinkTask => &["round_id", "item_id", "expected_revision", "task_id"],
        _ => &[],
    };
    checklist_store_projects::require_arguments(args, fields)
}

/// The decision engine's input rules, then the arguments it needs.
pub(crate) fn decision(method: Decision, args: &Value) -> Result<(), Fault> {
    use Decision::*;
    method.validate(args).map_err(Fault::rule)?;
    const OBSERVED: &[&str] = &[
        "expected_revision",
        "observed_context_token",
        "manifest_id",
        "manifest_digest",
    ];
    let (observed, fields): (&[&str], &[&str]) = match method {
        Suggest => (&OBSERVED[..2], &["items", "disposition"]),
        FollowUp => (OBSERVED, &["items"]),
        ReworkCreate => (OBSERVED, &["items", "epic_id", "preview_digest"]),
        RoundFinish => (OBSERVED, &[]),
        RoundSuccessor => (&OBSERVED[1..], &[]),
        _ => (&[], &[]),
    };
    for fields in [observed, fields] {
        if let Err(checklist_store_projects::Fault::Rule(code, details)) =
            checklist_store_projects::require_arguments(args, fields)
        {
            return Err(Fault::Rule(code, details));
        }
    }
    Ok(())
}
