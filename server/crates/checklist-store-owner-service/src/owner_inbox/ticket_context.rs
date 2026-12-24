//! Bounded context for a ticket already resolved under the caller's grant.
#[path = "ticket_context/eligibility.rs"]
mod eligibility;

use super::{
    AdmissionKey, Digest, Error, Identity, PgConnection, ReadError, TicketHistory, Value, json,
};
use checklist_domain::identity::identifier_valid;
use checklist_store_projects::context::{applicable_decisions, array, pins};
use checklist_store_projects::context_versions::{self, TicketScope, VersionScope};
use std::sync::OnceLock;

/// A worker's `task_context` read: its session, the scope of its context versions, and the
/// project row that its direction cursor mint already read (CL-739).
pub struct WorkerRead<'a> {
    session: &'a str,
    binding: &'a Value,
    key: [u8; 32],
    now: i64,
    settings: Value,
}

impl<'a> WorkerRead<'a> {
    /// A read now, under the caller's binding and this store's context version key.
    pub fn new(
        session: &'a str,
        binding: &'a Value,
        admission: &AdmissionKey,
        identity: Identity,
        settings: Value,
    ) -> Self {
        let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let now = since.map_or(0, |elapsed| elapsed.as_secs() as i64);
        let key = Self::context_key(admission, identity);
        Self {
            session,
            binding,
            key,
            now,
            settings,
        }
    }

    /// The store's shared key for project context versions (CL-640, CL-719).
    pub fn context_key(admission: &AdmissionKey, identity: Identity) -> [u8; 32] {
        let seed = admission.mint_observation(identity, "checklist:project-context-version-key:v1");
        let digest = Digest::hash(seed.proof().as_bytes());
        digest.as_bytes().try_into().expect("SHA-256 key length")
    }

    fn versions(&self) -> VersionScope<'_> {
        VersionScope {
            binding: self.binding,
            key: &self.key,
            now: self.now,
        }
    }
}

pub(super) const VISIBLE_MESSAGES: &str = include_str!("ticket_context/messages.sql");
static SUMMARY_SQL: OnceLock<String> = OnceLock::new();

fn summary_sql() -> &'static str {
    SUMMARY_SQL.get_or_init(|| {
        include_str!("ticket_context/summary.sql").replace("{visible_messages}", VISIBLE_MESSAGES)
    })
}

const MANIFEST_REFS: &str = include_str!("ticket_context/manifest_refs.sql");
static ELIGIBILITY_SQL: OnceLock<String> = OnceLock::new();
static RELEASE_SET_SQL: OnceLock<String> = OnceLock::new();

/// The worker eligibility query with the manifest reference check expanded once.
fn eligibility_sql() -> &'static str {
    ELIGIBILITY_SQL.get_or_init(|| {
        include_str!("ticket_context/eligibility.sql")
            .replace("{manifest_refs_valid}", MANIFEST_REFS)
    })
}

/// The release set query with the manifest reference check expanded once.
fn release_set_sql() -> &'static str {
    RELEASE_SET_SQL.get_or_init(|| {
        include_str!("ticket_context/release_set.sql")
            .replace("{manifest_refs_valid}", MANIFEST_REFS)
    })
}

impl TicketHistory<'_> {
    pub async fn extend_context(
        db: &mut PgConnection,
        project: &str,
        worker: Option<WorkerRead<'_>>,
        args: &Value,
        result: &mut Value,
    ) -> Result<(), ReadError> {
        if let Some(ref worker) = worker {
            extend_worker_context(db, project, worker, args, result).await?;
        }
        if let Some(selector) = args.get("context_revision_id") {
            result["historical_project_context"] =
                historical_project_context(db, project, selector).await?;
        }
        if result["task"]["trashed"] != true
            && result["task"]["purged"] != true
            && let Some(task) = result["task"]["id"].as_str().map(str::to_owned)
            && let Some(cat) = result["task"]["status_category"]
                .as_str()
                .filter(|c| checklist_domain::tickets::closing(c))
                .map(str::to_owned)
        {
            let viewer = worker.as_ref().map(|w| w.session);
            result["closeout"] =
                checklist_store_projects::closeout::load(db, project, &task, &cat, viewer).await?;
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
    worker: &WorkerRead<'_>,
    args: &Value,
    result: &mut Value,
) -> Result<(), ReadError> {
    let session = worker.session;
    let ticket = &result["task"];
    let task = ticket["id"].as_str().ok_or(Error::Conflict)?;
    let settings = &worker.settings;
    let mut context = project_context(settings, ticket)?;
    let mut summary: Value = sqlx::query_scalar(summary_sql())
        .bind(project)
        .bind(task)
        .bind(session)
        .bind(ticket["active_attempt_id"].as_str())
        .bind(ticket["current_manifest_id"].as_str())
        .fetch_one(&mut *db)
        .await?;
    attach_summary_extras(db, project, task, &mut summary).await?;
    let open = result["open_review_requests"].as_array().ok_or(Error::Conflict)?;
    let has_applicable_pins = context["pinned_decisions"].as_array().is_some_and(|pins| !pins.is_empty());
    let evaluated = eligibility::evaluate_worker(
        db,
        &eligibility::ContextSnapshot {
            project,
            task,
            session,
            settings,
            ticket,
            open_requests: open,
            direction_cursor: result["direction_cursor"].as_str(),
            has_applicable_pins,
        },
    )
    .await?;
    summary["review_requests"] = json!(&open[..open.len().min(25)]);
    summary["next_action"] = json!(evaluated.next_action);
    summary["next_responsible_role"] = json!(evaluated.next_responsible_role);
    summary["allowed_actions"] = json!(evaluated.allowed_actions);
    version_context(&worker.versions(), project, ticket, &mut context, args)?;
    summary["project"] = context;
    summary["source_revisions"] = revisions(settings, ticket);
    summary["history_ref"] = json!({"method":"history_list","project_id":project,"task_id":task});
    summary["records_ref"] = json!({"method":"task_context","project_id":project,"task_id":task,"detail_level":"full"});
    summary["context_version"] = json!(1);
    result.as_object_mut().ok_or(Error::Conflict)?.append(summary.as_object_mut().ok_or(Error::Conflict)?);
    Ok(())
}

async fn attach_summary_extras(db: &mut PgConnection, project: &str, task: &str, summary: &mut Value) -> Result<(), ReadError> {
    checklist_store_projects::checkpoint::attach_checkpoint_summary(db, project, summary).await?;
    checklist_store_projects::checkpoint::hydrate_recent_messages(db, project, summary).await?;
    summary["coordination_waits"] = checklist_store_projects::waits::load_task_waits(db, project, task).await?;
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
        "policy":checklist_store_projects::effective_policy(&project["policy"], kind),
        "previous_context_revision_id":project["previous_context_revision_id"],
    }))
}

/// Version the brief, pins and policy, and omit those whose current version the caller
/// passed in `context_versions` (CL-640).
fn version_context(
    scope: &VersionScope<'_>,
    project: &str,
    ticket: &Value,
    context: &mut Value,
    args: &Value,
) -> Result<(), ReadError> {
    let ticket = TicketScope {
        project,
        kind: ticket["kind"].as_str().unwrap_or("work"),
        tags: array(ticket, "tag_ids")?,
    };
    Ok(context_versions::apply(
        scope,
        &ticket,
        context,
        args.get("context_versions"),
    )?)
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

    #[test]
    fn summary_sql_is_built_once_and_expands_visible_messages() {
        let first = summary_sql();
        let second = summary_sql();
        assert!(std::ptr::eq(first, second));
        assert!(!first.contains("{visible_messages}"));
        assert!(first.contains(VISIBLE_MESSAGES));
    }

    #[test]
    fn manifest_reference_queries_are_built_once_and_fully_expanded() {
        for build in [eligibility_sql, release_set_sql] {
            let sql = build();
            assert!(std::ptr::eq(sql, build()));
            assert!(sql.contains(MANIFEST_REFS) && !sql.contains("{manifest_refs_valid}"));
        }
    }
}
