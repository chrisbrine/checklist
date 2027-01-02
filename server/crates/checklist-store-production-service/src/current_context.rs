//! Read-only working references computed inside the authorized workflow snapshot.
//! Never cache these in project context versions or persist them in a handoff.
use checklist_store_projects::{ReadError, context::applicable_decisions};
use serde_json::{Value, json};
use sqlx::PgConnection;

pub fn ticket<'a>(method: &str, reply: &'a Value) -> Option<&'a str> {
    match method {
        "task_context" | "review_context" | "review_prepare" => &reply["task"]["id"],
        "work_resume" if reply["mode"] == "ticket" => &reply["target"]["id"],
        "work_handoff_prepare" => &reply["ticket"]["id"],
        "work_submit_prepare" | "review_prepare_assessment" => &reply["target"]["task_id"],
        _ => return None,
    }
    .as_str()
}

fn reference(pin: &Value) -> Value {
    let mut item = json!({"id":pin["id"],"revision":pin["revision"]});
    for key in ["origin", "approved_at", "supersedes_clause"] {
        if let Some(value) = pin.get(key) {
            item[key] = value.clone();
        }
    }
    item
}

// Only a final marker is actionable. Never let an earlier marker become
// apparent guidance when the reason excerpt ends before a correction.
fn project_failure(mut failure: Value) -> Value {
    const MARKER: &str = "Retry when: ";
    let description = failure["reason"].take();
    let text = description.as_str().unwrap_or_default();
    let retry = text
        .lines()
        .next_back()
        .and_then(|line| line.strip_prefix(MARKER))
        .map(str::trim)
        .filter(|condition| !condition.is_empty() && !condition.contains('\r'))
        .map(|condition| condition.chars().take(240).collect::<String>());
    let reason = text
        .lines()
        .filter(|line| !line.starts_with("Retry when:"))
        .collect::<Vec<_>>()
        .join("\n");
    failure["reason"] = json!(reason.chars().take(400).collect::<String>());
    failure["retry_when"] = json!(retry);
    failure
}

type Scope = (
    String,
    Option<Value>,
    Value,
    Option<Value>,
    Vec<Value>,
    Vec<Value>,
);

pub async fn attach(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    method: &str,
    reply: &mut Value,
) -> Result<(), ReadError> {
    let Some((kind, pins, tags, epic, mut links, failures)) =
        sqlx::query_as::<_, Scope>(include_str!("current_context/projection.sql"))
            .bind(project)
            .bind(task)
            .fetch_optional(db)
            .await?
    else {
        return Ok(());
    };
    let selected = applicable_decisions(
        pins.as_ref()
            .and_then(Value::as_array)
            .map_or(&[], Vec::as_slice),
        &kind,
        tags.as_array().map_or(&[], Vec::as_slice),
    )?;
    let more = links.len() > 10;
    links.truncate(10);
    let mut view = json!({"epic":epic,"links":links,"more_links":more,
        "pins":selected.iter().map(reference).collect::<Vec<_>>()});
    if !failures.is_empty() {
        view["failed_attempts"] = Value::Array(failures.into_iter().map(project_failure).collect());
        view["reconsider_when"] = json!(
            "Compare the cited finding with changed inputs or a corrected build. Recheck the affected case before reusing the approach."
        );
        view["history"] = json!({"tool":"task_context","project_id":project,"task_id":task,"detail_level":"full"});
    }
    if method == "work_handoff_prepare" {
        let pins = &mut reply["facts"]["decisions"]["pinned_decisions"];
        *pins = Value::Array(selected);
        checklist_store_projects::checkpoint::strip_credentials(pins);
    }
    reply["current_context"] = view;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_nonblank_final_marker_supplies_a_retry_condition() {
        for text in [
            "Failed.\nRetry when: superseded.\nWithdrawn.",
            "Failed.\nRetry when: superseded.\nRetry when:   \t",
            "Failed.\nRetry when: superseded.\n\n",
            "Failed. Retry when: inline prose.",
            "Failed.\nRetry when:missing space",
        ] {
            let projected = project_failure(json!({"reason":text}));
            assert_eq!(projected["retry_when"], Value::Null);
            assert!(!projected["reason"].as_str().unwrap().contains("superseded"));
        }
    }

    #[test]
    fn read_the_final_marker_before_applying_character_limits() {
        let text = format!(
            "Failure.\r\nRetry when: obsolete\r\n{}\r\nRetry when: {}\r\n",
            "界".repeat(450),
            "é".repeat(250)
        );
        let projected = project_failure(json!({"reason":text}));
        assert_eq!(projected["retry_when"], "é".repeat(240));
        assert_eq!(
            projected["reason"],
            format!("Failure.\n{}", "界".repeat(391))
        );
    }
}
