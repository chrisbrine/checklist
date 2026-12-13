//! Dropping a required field from a published schema must fail the probe.
//!
//! The catalog probe omits each published required field from the
//! schema-minimal call and requires the handler to refuse it as input. A
//! schema without that field would send exactly that call as its minimum, so
//! the probe refuses the changed schema. This check runs the probe on such
//! changed schemas: the round-2 review's mutations and one per handler family
//! that now checks its arguments before its first lookup.

use super::*;

const DROPPED: &[(&str, &str)] = &[
    ("work_release", "claim_token"),
    ("work_submit", "claim_token"),
    ("review_record", "verdict"),
    ("human_request_cancel", "expected_revision"),
    ("cleanup_job_cancel", "expected_revision"),
    ("status_edit", "expected_revision"),
    ("batch_release", "reason"),
    ("finding_waive", "reason"),
    ("work_handoff_offer", "summary"),
    ("import_rollback", "receipt_id"),
    ("work_claim", "task_id"),
    ("direction_waive", "reason"),
    ("archive_storage_settings", "settings_revision"),
    ("media_round_cancel", "reason"),
    ("media_round_finish", "manifest_digest"),
    ("triage_transition", "expected_member_revisions"),
    ("work_recover", "expected_revision"),
    ("work_handoff", "reason"),
    ("policy_acknowledge", "reason"),
    ("project_settings_save", "expected_revision"),
    ("task_edit", "patch"),
    ("release_set_complete", "release_set"),
];

pub(super) async fn check(mcp: &Mcp<'_>) {
    for &(name, field) in DROPPED {
        let mut tool = mcp.catalog[name].clone();
        let schema = &mut tool["inputSchema"];
        assert!(
            schema["properties"].as_object_mut().unwrap().remove(field).is_some(),
            "{name}.{field} is not published"
        );
        schema["required"]
            .as_array_mut()
            .unwrap()
            .retain(|required| required != field);
        let mut refusals = Vec::new();
        super::catalog_probe::check_tool(mcp, name, &tool, &mut refusals).await;
        let minimum = format!("{name}.<minimum>:");
        assert!(
            refusals.iter().any(|refusal| refusal.starts_with(&minimum)),
            "dropping {name}.{field} from the schema went unnoticed: {refusals:?}"
        );
    }
}
