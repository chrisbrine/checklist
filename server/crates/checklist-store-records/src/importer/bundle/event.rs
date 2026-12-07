use super::{Error, Line, Result};

pub(in crate::importer) fn known_event(line: &Line) -> Result<bool> {
    checklist_move_json::event::known_event(line).map_err(|reason| match reason {
        "unknown event redaction" => Error::Unproved(reason),
        _ => Error::Invalid(reason),
    })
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
            assert!(known_event(&line).is_err());
        }
        line.body["data"] = marker;
        assert_eq!(known_event(&line), Ok(false));
        line.disposition = "retained".into();
        assert!(known_event(&line).is_err());
        for kind in ["task_created", "review_evidence_missing"] {
            line.body = json!({"kind":kind,"data":{}});
            assert_eq!(known_event(&line), Ok(true));
        }
    }
}
