//! A selected missed transition uses the same planner, marker and delivery worker as Done.
use super::*;
use crate::hooks::{extract_commit_sha, load_store_incarnation};
use checklist_integration_edge::catalog::shared_provider_registry;
use checklist_store_projects::{
    Fault,
    keys::{KeyKind, resolve_id},
};
use checklist_store_review::completion::accepted_verdicts;
use serde_json::{Value, json};

#[derive(Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MissedDone {
    task_id: String,
    expected_revision: i64,
    current_manifest_id: String,
    pub link_id: String,
    external_item_id: String,
}

impl MissedDone {
    pub async fn enqueue(&self, db: &mut PgConnection, project: &str) -> Result<Value, Fault> {
        let task = resolve_id(db, project, KeyKind::Task, "task_id", &self.task_id).await?;
        let manifest = &self.current_manifest_id;
        let (revision, acceptance, details): (i64, i64, Value) = sqlx::query_as(
            "SELECT t.revision::bigint,m.acceptance_revision::bigint,m.details FROM checklist.tickets t
         JOIN checklist.statuses st ON st.project_id=t.project_id AND st.id=t.status_id
         JOIN checklist.manifests m ON m.project_id=t.project_id AND m.task_id=t.id AND m.id=t.current_manifest_id
         WHERE t.project_id=$1 AND t.id=$2 AND m.id=$3 AND st.category='done'
           AND NOT (t.trashed OR t.archived OR t.purged) AND t.closed_at IS NOT NULL
         FOR UPDATE OF t",
        )
        .bind(project)
        .bind(&task)
        .bind(manifest)
        .fetch_optional(&mut *db)
        .await?
        .ok_or_else(|| Fault::code("REVIEW_TARGET_MISMATCH"))?;
        if revision != self.expected_revision {
            return Err(Fault::Rule(
                "REVISION_CONFLICT",
                json!({"current_revision":revision}),
            ));
        }
        let passes = accepted_verdicts(db, project, &task, manifest, acceptance).await?;
        if passes.is_empty()
            || details["required_gates"].as_array().map(Vec::len) != Some(passes.len())
        {
            return Err(Fault::code("DEPENDENCY_UNSATISFIED"));
        }
        let action = enqueue_missed_done(
            db,
            project,
            &task,
            revision,
            &details,
            (&self.link_id, &self.external_item_id),
        )
        .await
        .map_err(|e| Fault::code(e.code()))?;
        Ok(
            json!({"task_id":task,"current_manifest_id":manifest,"link_id":self.link_id,
        "external_item_id":self.external_item_id,"action_id":action.id,"state":action.state}),
        )
    }
}

/// The caller holds the ticket lock and has verified the current manifest's passing gates.
/// Never retry an existing Done row here, even if its delivery outcome was uncertain.
async fn enqueue_missed_done(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    revision: i64,
    details: &Value,
    (link, item_id): (&str, &str),
) -> Result<IntegrationActionRecord, WritebackError> {
    let account_host = lock_target(db, project, task, link, item_id).await?;
    let item = list_ticket_external_items(db, project, task)
        .await?
        .into_iter()
        .find(|i| i.id == item_id)
        .ok_or(INELIGIBLE)?;
    let registry = shared_provider_registry();
    let provider = registry.require_enabled(&item.identity.provider_id)?;
    // A relink keeps its original Sentry host. The edge resolves the current
    // organization region from the credential before delivering the action.
    if provider.id == "sentry"
        && (!provider.host_allowed(&account_host, None)
            || !provider.host_allowed(&item.identity.host, None))
    {
        return Err(INELIGIBLE);
    }
    let sha = extract_commit_sha(details);
    let note = validate_optional_external_note(details["external_note"].as_str())?;
    let input = WritebackTransitionInput {
        store_incarnation: load_store_incarnation(db).await?,
        project_id: project,
        task_id: task,
        transition_revision: revision,
        target: TicketTransitionTarget::Done {
            review_passed: true,
        },
        external_note: note.as_deref(),
        commit_sha: sha.as_deref(),
    };
    let mut outcome = WritebackEnqueueOutcome::default();
    process_item(
        db,
        &registry,
        &input,
        (ActionTriggerEvent::Done, note.as_deref()),
        &item,
        &mut outcome,
    )
    .await?;
    outcome.enqueued.pop().ok_or(INELIGIBLE)
}

const INELIGIBLE: WritebackError = WritebackError::InvalidTransition("No missed Done action");

async fn lock_target(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    link: &str,
    item: &str,
) -> Result<String, WritebackError> {
    let target: Option<String> = sqlx::query_scalar(
        "SELECT c.host FROM checklist.external_items i
         JOIN checklist.integration_links l ON l.id=i.link_id AND l.project_id=i.project_id
          AND (l.provider_id,l.host,l.external_scope)=(i.provider_id,i.host,i.external_scope)
         JOIN checklist.integration_connections c ON c.id=l.connection_id
          AND c.provider_id=l.provider_id AND (c.host=l.host OR l.provider_id='sentry')
         WHERE i.project_id=$1 AND i.task_id=$2 AND l.id=$3 AND i.id=$4
           AND i.disposition IN ('imported','linked') AND i.normalized_state='open'
           AND i.checklist_closed_by_action_id IS NULL AND i.checklist_resolved_at IS NULL
           AND l.removed_at IS NULL AND l.state='active' AND l.health_state='healthy'
           AND c.state='active' AND c.missing_permissions='[]'::jsonb
           AND (c.expires_at IS NULL OR c.expires_at > now())
         FOR UPDATE OF i FOR SHARE OF l,c",
    )
    .bind(project)
    .bind(task)
    .bind(link)
    .bind(item)
    .fetch_optional(&mut *db)
    .await?;
    let account_host = target.ok_or(INELIGIBLE)?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.integration_actions
         WHERE project_id=$1 AND task_id=$2 AND external_item_id=$3
           AND (trigger_event='done' OR state IN ('pending','leased')))",
    )
    .bind(project)
    .bind(task)
    .bind(item)
    .fetch_one(db)
    .await?;
    if exists {
        return Err(INELIGIBLE);
    }
    Ok(account_host)
}
