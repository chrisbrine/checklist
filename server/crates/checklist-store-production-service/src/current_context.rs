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
        view["failed_attempts"] = json!(failures);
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
