use super::{Error, Line, Result, text_key};

impl Line {
    pub(in crate::importer) fn known_event(&self) -> Result<bool> {
        use std::{collections::BTreeSet, sync::OnceLock};
        const KINDS: &str =
            include_str!("../../../../checklist-cli-move/src/move_tool/export/event-kinds.txt");
        const ACTIONS: &str = "
            epic_member_add epic_member_move epic_member_remove finding_rejected finding_resolved
            human_approval_pass human_approval_reject media_bulk_apply media_bulk_prepare message_acknowledged
            message_addressed message_reaction review_blocked review_evidence_missing review_not_run review_pass
            review_reject task_archive task_restore task_trash task_unarchive triage_orchestration_checkpoint
            triage_orchestration_finish triage_orchestration_rebound triage_orchestration_resume
            triage_orchestration_start triage_orchestration_taken_over triage_orchestration_takeover";
        let kind = text_key(&self.body["kind"])?;
        let data = self.body["data"]
            .as_object()
            .ok_or(Error::Invalid("event payload object"))?;
        if self.disposition == "redacted"
            && data.len() == 2
            && data.get("reason").and_then(|value| value.as_str())
                == Some("unrecognized_event_variant")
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
        Err(Error::Unproved("unknown event redaction"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn unknown_event_has_one_inert_projection() {
        let mut line = Line {
            key: vec![],
            revision: Value::Null,
            disposition: "redacted".into(),
            source_ordinal: Value::Null,
            source_epic_payload: Value::Null,
            body: json!({"kind":"future_kind"}),
        };
        let marker = json!({"result_redacted":true,"reason":"unrecognized_event_variant"});
        for data in [
            json!({}),
            json!(false),
            json!({"result_redacted":1,"reason":"unrecognized_event_variant"}),
            json!({"result_redacted":true,"reason":"unrecognized_event_variant","extra":true}),
        ] {
            line.body["data"] = data;
            assert!(line.known_event().is_err());
        }
        line.body["data"] = marker;
        assert_eq!(line.known_event(), Ok(false));
        line.disposition = "retained".into();
        assert!(line.known_event().is_err());
        for kind in ["task_created", "review_evidence_missing"] {
            line.body = json!({"kind":kind,"data":{}});
            assert_eq!(line.known_event(), Ok(true));
        }
    }
}
