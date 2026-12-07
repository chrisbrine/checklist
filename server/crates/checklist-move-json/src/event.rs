use crate::{
    Result,
    frame::{Line, text_key},
};

pub fn known_event(line: &Line) -> Result<bool> {
    use std::{collections::BTreeSet, sync::OnceLock};
    const KINDS: &str =
        include_str!("../../checklist-cli-move/src/move_tool/export/event-kinds.txt");
    const ACTIONS: &str = "
        epic_member_add epic_member_move epic_member_remove finding_rejected finding_resolved
        human_approval_pass human_approval_reject media_bulk_apply media_bulk_prepare message_acknowledged
        message_addressed message_reaction review_blocked review_evidence_missing review_not_run review_pass
        review_reject task_archive task_restore task_trash task_unarchive triage_orchestration_checkpoint
        triage_orchestration_finish triage_orchestration_rebound triage_orchestration_resume
        triage_orchestration_start triage_orchestration_taken_over triage_orchestration_takeover";
    let kind = text_key(&line.body["kind"])?;
    let data = line.body["data"]
        .as_object()
        .ok_or("event payload object")?;
    if line.disposition == "redacted"
        && data.len() == 2
        && data.get("reason").and_then(|value| value.as_str()) == Some("unrecognized_event_variant")
        && data
            .get("result_redacted")
            .and_then(|value| value.as_bool())
            == Some(true)
    {
        return Ok(false);
    }
    static KNOWN: OnceLock<BTreeSet<&str>> = OnceLock::new();
    if KNOWN
        .get_or_init(|| {
            KINDS
                .split_ascii_whitespace()
                .chain(ACTIONS.split_ascii_whitespace())
                .collect()
        })
        .contains(kind)
    {
        return Ok(true);
    }
    Err("unknown event redaction")
}
