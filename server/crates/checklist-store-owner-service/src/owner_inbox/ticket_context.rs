//! Bounded context for a ticket already resolved under the caller's grant.
use super::{Error, PgConnection, ReadError, TicketHistory, Value, json};
use checklist_domain::identity::identifier_valid;
use checklist_store_projects::context::{applicable_decisions, array, pins};

pub(super) const VISIBLE_MESSAGES: &str = include_str!("ticket_context/messages.sql");

impl TicketHistory<'_> {
    pub async fn extend_context(
        db: &mut PgConnection,
        project: &str,
        worker: Option<&str>,
        args: &Value,
        result: &mut Value,
    ) -> Result<(), ReadError> {
        if let Some(session) = worker {
            extend_worker_context(db, project, session, result).await?;
        }
        if let Some(selector) = args.get("context_revision_id") {
            result["historical_project_context"] =
                historical_project_context(db, project, selector).await?;
        }
        Ok(())
    }

    /// Whether the read adds a records page. Worker and assistant channels
    /// accept only the advertised `summary` and `full` levels; the owner app's
    /// requests keep their existing meaning.
    pub fn includes_history(args: &Value, owner: bool) -> Result<bool, ReadError> {
        let full = match args.get("detail_level") {
            None => false,
            Some(level) if level == "full" => true,
            Some(level) if owner || level == "summary" => false,
            Some(_) => {
                return Err(ReadError::Rule(
                    "INVALID_INPUT",
                    json!({"field":"detail_level","expected":["summary","full"]}),
                ));
            }
        };
        Ok(full
            || (!owner
                && (args["history_cursor"].is_string()
                    || args.get("inspection_manifest_id").is_some())))
    }
}

async fn extend_worker_context(
    db: &mut PgConnection,
    project: &str,
    session: &str,
    result: &mut Value,
) -> Result<(), ReadError> {
    let ticket = &result["task"];
    let task = ticket["id"].as_str().ok_or(Error::Conflict)?;
    let settings = checklist_store_projects::project(db, project).await?;
    let context = project_context(&settings, ticket)?;
    let sql =
        include_str!("ticket_context/summary.sql").replace("{visible_messages}", VISIBLE_MESSAGES);
    let mut summary: Value = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(project)
        .bind(task)
        .bind(session)
        .bind(ticket["active_attempt_id"].as_str())
        .bind(ticket["current_manifest_id"].as_str())
        .fetch_one(db)
        .await?;
    let open = result["open_review_requests"]
        .as_array()
        .ok_or(Error::Conflict)?;
    summary["review_requests"] = json!(open.iter().take(25).collect::<Vec<_>>());
    summary["next_action"] = json!(next_action(ticket, &summary));
    summary["project"] = context;
    summary["source_revisions"] = revisions(&settings, ticket);
    summary["history_ref"] = json!({"method":"history_list",
                                    "project_id":project,"task_id":task});
    summary["records_ref"] =
        json!({"method":"task_context","project_id":project,"task_id":task,"detail_level":"full"});
    summary["context_version"] = json!(1);
    result
        .as_object_mut()
        .ok_or(Error::Conflict)?
        .append(summary.as_object_mut().ok_or(Error::Conflict)?);
    Ok(())
}

fn project_context(project: &Value, ticket: &Value) -> Result<Value, ReadError> {
    let kind = ticket["kind"].as_str().unwrap_or("work");
    let pins = applicable_decisions(pins(project)?, kind, array(ticket, "tag_ids")?)?;
    Ok(json!({
        "id":project["id"],"name":project["name"],
        "brief":project["brief"].as_str().unwrap_or_default(),
        "brief_revision":revision(project,"brief_revision",0),
        "decisions_revision":revision(project,"decisions_revision",0),
        "pinned_decisions":pins,
        "previous_context_revision_id":project["previous_context_revision_id"],
    }))
}

fn revisions(project: &Value, ticket: &Value) -> Value {
    json!({
        "project_revision":project["revision"],"context_revision":project["context_revision"],
        "brief_revision":revision(project,"brief_revision",0),
        "decisions_revision":revision(project,"decisions_revision",0),
        "policy_revision":project["policy_revision"],"task_revision":ticket["revision"],
        "acceptance_revision":revision(ticket,"acceptance_revision",1),
        "manifest_id":ticket["current_manifest_id"],"attempt_id":ticket["active_attempt_id"],
    })
}

fn revision(data: &Value, key: &str, default: i64) -> i64 {
    data[key].as_i64().unwrap_or(default)
}

fn next_action(ticket: &Value, summary: &Value) -> &'static str {
    let counts = &summary["counts"];
    if revision(counts, "unresolved_directions", 0) > 0 {
        "address_owner_directions"
    } else if revision(counts, "blocking_requests", 0) > 0 {
        "await_human_answer"
    } else if !summary["handler"].is_null() {
        if summary["handler"]["phase"] == "review" {
            "review_exact_target"
        } else {
            "continue_implementation"
        }
    } else if revision(counts, "blocking_findings", 0) > 0 {
        "fix_unresolved_findings"
    } else if revision(counts, "pending_reviews", 0) > 0 {
        "claim_pending_review"
    } else if !ticket["current_manifest_id"].is_null() {
        "check_completion_gates"
    } else if ticket["readiness"] != "ready" {
        "refine_draft"
    } else if ticket["prerequisites_satisfied"] == false {
        "wait_for_prerequisites"
    } else {
        "claim_work"
    }
}

async fn historical_project_context(
    db: &mut PgConnection,
    project: &str,
    selector: &Value,
) -> Result<Value, ReadError> {
    let id = selector
        .as_str()
        .filter(|id| identifier_valid(id))
        .ok_or(Error::InvalidInput)?;
    sqlx::query_scalar(
        "SELECT jsonb_build_object('id',id,'project_id',project_id,'revision',revision,
            'project_revision',COALESCE(details->'project_revision',to_jsonb(version)),
            'brief',COALESCE(details->'brief','\"\"'::jsonb),
            'pinned_decisions',COALESCE(details->'pinned_decisions','[]'::jsonb),
            'brief_revision',details->'brief_revision','decisions_revision',details->'decisions_revision',
            'previous_context_revision_id',details->'previous_context_revision_id','created_at',created_at,
            'origin',details->'origin')
         FROM checklist.project_revisions
         WHERE project_id=$1 AND id=$2 AND family='project_context_revision'",
    )
    .bind(project)
    .bind(id)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| Error::NotFound.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_context_action_precedence_uses_exact_counts() {
        let ready = json!({"readiness":"ready","prerequisites_satisfied":false});
        let direction = json!({"counts":{"unresolved_directions":1,"blocking_requests":2},"handler":{"phase":"review"}});
        assert_eq!(next_action(&ready, &direction), "address_owner_directions");
        let blocking = json!({"counts":{"blocking_requests":1},"handler":{"phase":"review"}});
        assert_eq!(next_action(&ready, &blocking), "await_human_answer");
        assert_eq!(
            next_action(&ready, &json!({"handler":{"phase":"review"}})),
            "review_exact_target"
        );
        assert_eq!(next_action(&ready, &json!({})), "wait_for_prerequisites");
    }

    #[test]
    fn worker_detail_level_accepts_only_advertised_levels() {
        let level = |value: Value, owner| {
            TicketHistory::includes_history(&json!({"detail_level":value}), owner)
        };
        assert!(!level(json!("summary"), false).unwrap());
        assert!(level(json!("full"), false).unwrap());
        assert!(!TicketHistory::includes_history(&json!({}), false).unwrap());
        for refused in [json!("ui"), json!("ui_records"), json!("FULL"), json!(1)] {
            assert!(matches!(
                level(refused, false),
                Err(ReadError::Rule("INVALID_INPUT", _))
            ));
        }
        assert!(!level(json!("ui"), true).unwrap());
        assert!(level(json!("full"), true).unwrap());
    }
}
