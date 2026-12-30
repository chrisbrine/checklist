//! Scoped read and transactional save for the owner rule-change switch.

mod context;
mod projection;
pub use context::{ContextPatch, Decision};

use checklist_domain::{
    identity::Digest,
    owner_settings_slice::{
        AgentRuleChanges, FUTURE_ATTEMPTS, GET, Policy, REVISION_CONFLICT, Settings,
    },
    retention_records::{ArchivePolicy, ClosedPolicy},
};
use checklist_store_admission::{CommandOutcome, ReceiptBody, Terminal, TransactionWork};
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use checklist_store_identity::owner::{CommandFuture, VerifiedOwner};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub struct View {
    pub data: Settings,
    pub etag: String,
    pub extended: Value,
}

#[derive(Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsPatch {
    pub ticket_cleanup: Option<ClosedPolicy>,
    pub work_health_settings: Option<Value>,
    #[serde(skip)]
    pub context: ContextPatch,
}

impl SettingsPatch {
    pub fn from_arguments(args: &Value) -> Result<Self, Error> {
        parse_settings_patch(args)
    }

    fn changes_work(&self) -> bool {
        self.ticket_cleanup.is_some() || self.work_health_settings.is_some()
    }
}

fn parse_settings_patch(args: &Value) -> Result<SettingsPatch, Error> {
    let mut patch = serde_json::Map::new();
    for field in ["ticket_cleanup", "work_health_settings"] {
        let Some(value) = args.get(field) else { continue };
        if value.is_null() { return Err(Error::InvalidInput); }
        patch.insert(field.into(), value.clone());
    }
    serde_json::from_value(Value::Object(patch)).map_err(|_| Error::InvalidInput)
}

pub async fn view(db: &mut PgConnection, project: &str, issuer: &str) -> Result<View, Error> {
    scoped_view(db, project, issuer, false).await
}

pub async fn owner_view(db: &mut PgConnection, project: &str, issuer: &str) -> Result<View, Error> {
    scoped_view(db, project, issuer, true).await
}

type ViewRow = (i64, i64, i64, String, Value);

async fn scoped_view(db: &mut PgConnection, project: &str, issuer: &str, owner: bool) -> Result<View, Error> {
    let browser_owner = owner && checklist_store_core::current_browser_owner().is_some();
    let (revision, settings_revision, policy_revision, agent_rule_changes, binding): ViewRow =
        sqlx::query_as(
            "SELECT p.revision::bigint, p.settings_revision::bigint, p.policy_revision::bigint,
                    p.agent_rule_changes,
                    jsonb_build_array(i.server_id, i.incarnation, i.authority_epoch,
                                      b.id, b.generation, COALESCE(g.generation, 1::bigint))
             FROM checklist.projects p
             JOIN checklist.issuer_bindings b ON b.id = $2 AND b.revoked_at IS NULL
             LEFT JOIN checklist.project_grants g
               ON g.project_id = p.id AND g.issuer_id = b.id AND g.revoked_at IS NULL
             CROSS JOIN checklist.installation i
             WHERE p.id = $1 AND (g.issuer_id IS NOT NULL OR ($3 AND b.kind = 'browser_reader'))",
        )
        .bind(project)
        .bind(issuer)
        .bind(browser_owner)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::NotFound)?;
    let data = Settings {
        id: project.to_owned(),
        revision,
        settings_revision,
        policy_revision,
        policy: Policy {
            agent_rule_changes: AgentRuleChanges::parse(&agent_rule_changes)
                .ok_or(Error::Conflict)?,
        },
    };
    let extended = extended_view(db, project, owner).await?;
    // Archive policy writes increment both revisions in the signed ETag basis.
    let digest = match extended.get("workspace_binding") {
        Some(workspace) => Digest::canonical(&(GET, binding, &data, workspace))?,
        None => Digest::canonical(&(GET, binding, &data))?,
    };
    Ok(View {
        etag: format!("\"{}-{digest}\"", data.revision),
        data,
        extended,
    })
}

async fn extended_view(db: &mut PgConnection, project: &str, owner: bool) -> Result<Value, Error> {
    let cleanup = checklist_store_retention::retention_records::closed_policy(db, project).await?;
    let (details, context_revision) = context::details(db, project).await?;
    let archive = archive_policy(details.get("archive_storage").cloned())?;
    let health = details
        .get("work_health_settings")
        .cloned()
        .unwrap_or_else(|| {
            json!({
                "enabled":true,"inactivity_minutes":20,"response_grace_minutes":20,
            })
        });
    let mut extended = context::projection(&details, context_revision);
    extended["archive_storage"] = json!(archive);
    extended["ticket_cleanup"] = json!(cleanup);
    extended["work_health_settings"] = health;
    projection::extend_project(db, project, &mut extended).await?;
    if owner
        && let Some(binding) =
            checklist_store_projects::workspace::current(db, project, false).await?
    {
        extended["workspace_binding"] = json!({
            "revision":binding.revision,"label":binding.label,"machine_id":binding.machine_id,
            "root_ref":binding.root_ref,"root_fingerprint":Digest::from_slice(&binding.root_fingerprint)?,
            "machine_generation":binding.machine_generation,"machine_grant_generation":binding.machine_grant_generation,
        });
    }
    Ok(extended)
}

fn archive_policy(stored: Option<Value>) -> Result<ArchivePolicy, Error> {
    let policy: ArchivePolicy = stored
        .map(serde_json::from_value)
        .transpose()
        .map_err(|_| Error::Conflict)?
        .unwrap_or_default();
    if !policy.is_valid() {
        return Err(Error::Conflict);
    }
    Ok(policy)
}

#[derive(Clone)]
pub struct Change {
    project: String,
    device: Option<String>,
    expected_revision: i64,
    if_match: Option<String>,
    policy: Option<Policy>,
    reason: Option<String>,
    patch: SettingsPatch,
}

type NoticeWriter =
    for<'a> fn(&'a mut PgConnection, &'a str, &'a Value, &'a VerifiedOwner) -> CommandFuture<'a>;

pub async fn apply(
    db: &mut PgConnection,
    change: Change,
    owner: VerifiedOwner,
    send: NoticeWriter,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    let project = &change.project;
    let device = change.device.as_deref().ok_or(Error::Unauthorized)?;
    sqlx::query_scalar!(
        "SELECT id::text FROM checklist.projects WHERE id = $1 FOR NO KEY UPDATE",
        project
    )
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::NotFound)?;
    let View {
        data: mut current,
        etag,
        ..
    } = owner_view(db, project, device).await?;
    if !current.matches_revision(change.expected_revision)
        || change.if_match.as_ref().is_some_and(|tag| *tag != etag)
    {
        return Ok(TransactionWork::new(CommandOutcome::Complete(
            Terminal::Failure {
                code: REVISION_CONFLICT.to_owned(),
                body: Some(ReceiptBody::Inline(
                    json!({"current_revision": current.revision}),
                )),
            },
        )));
    }

    let (mut work, tickets) = persist(db, &change, &owner, &mut current).await?;
    for task in tickets {
        let args = json!({"task_id":task,
            "body":"The owner changed the project brief or pinned decisions. Read the current project context before continuing."});
        let note = send(db, project, &args, &owner).await?;
        if !matches!(note.outcome, CommandOutcome::Complete(Terminal::Success(_))) {
            return Err(Error::Conflict);
        }
        work.events.extend(note.events);
    }
    Ok(work)
}

async fn persist(
    db: &mut PgConnection,
    change: &Change,
    owner: &VerifiedOwner,
    current: &mut Settings,
) -> Result<(TransactionWork<CommandOutcome>, Vec<String>), Error> {
    let context = context::apply(
        db,
        &change.project,
        current.revision,
        &change.patch.context,
        owner,
    )
    .await?;
    if let Some(policy) = change.policy {
        update_policy(db, change, current, policy).await?;
    } else if context.changed {
        current.revision += 1;
        current.settings_revision += 1;
        sqlx::query("UPDATE checklist.projects SET revision=$2,settings_revision=$3 WHERE id=$1")
            .bind(&change.project)
            .bind(current.revision)
            .bind(current.settings_revision)
            .execute(&mut *db)
            .await?;
    }
    let mut data = serde_json::to_value(&*current).map_err(|_| Error::Conflict)?;
    if change.patch.changes_work() {
        data = owner_view(
            db,
            &change.project,
            change.device.as_deref().ok_or(Error::Unauthorized)?,
        )
        .await?
        .projection();
    }
    if !change.patch.context.is_empty() {
        context::extend_view(db, &change.project, &mut data).await?;
    }
    Ok((
        complete_work(change, owner, current, data, context.changed),
        context.tickets,
    ))
}

pub async fn apply_settings_patch(
    db: &mut PgConnection,
    project: &str,
    patch: &SettingsPatch,
) -> Result<(), Error> {
    if let Some(policy) = patch.ticket_cleanup {
        checklist_store_retention::retention_records::save_closed_policy(db, project, policy)
            .await?;
    }
    if let Some(settings) = &patch.work_health_settings {
        checklist_store_activity::health::validate_settings(settings)?;
        let new = sqlx::query(
            "UPDATE checklist.projects SET details=details || jsonb_build_object(
               'work_health_settings',$2::jsonb,'work_health_generation',settings_revision::text,
               'work_health_changed_at',statement_timestamp())
             WHERE id=$1 AND details->'work_health_settings' IS DISTINCT FROM $2::jsonb",
        )
        .bind(project)
        .bind(settings)
        .execute(&mut *db)
        .await?;
        if new.rows_affected() != 0 {
            // Existing due observations rebase on the new policy. Active
            // tickets with no prior observation join the normal bounded scan.
            sqlx::query(
                "UPDATE checklist.tickets t SET health_due_at=statement_timestamp()
                 FROM checklist.statuses s WHERE t.project_id=$1
                   AND s.project_id=t.project_id AND s.id=t.status_id
                   AND s.category IN ('active','review') AND NOT t.archived AND NOT t.purged AND NOT t.trashed",
            ).bind(project).execute(db).await?;
        }
    }
    Ok(())
}

async fn retain_policy(
    db: &mut PgConnection,
    project: &str,
    version: i64,
    policy: &Value,
) -> Result<bool, Error> {
    let inserted = sqlx::query!(
        "INSERT INTO checklist.project_revisions (project_id, id, family, revision, version, created_at, details)
         VALUES ($1, $2, 'policy_revision', 1, $3, clock_timestamp(), $4)
         ON CONFLICT (project_id, family, version) DO NOTHING",
        project,
        Uuid::new_v4().to_string(),
        version,
        json!({ "policy": policy }),
    )
    .execute(db)
    .await?;
    Ok(inserted.rows_affected() == 1)
}

pub struct SettingsInput<'a> {
    pub project: &'a str,
    pub device: Option<&'a str>,
    pub expected_revision: i64,
    pub if_match: Option<&'a str>,
    pub policy: Option<Policy>,
    pub reason: Option<&'a str>,
    pub explicit_mode: bool,
}
pub struct Prepared {
    pub args: Value,
    pub change: Change,
}
pub fn prepare(save: SettingsInput<'_>, patch: SettingsPatch) -> Result<Prepared, Error> {
    if save.policy.is_none()
        && (patch.context.is_empty()
            || patch.changes_work()
            || save.explicit_mode
            || save.reason.is_some())
    {
        return Err(Error::InvalidInput);
    }
    let mut args = json!({"expected_revision": save.expected_revision});
    if let Some(policy) = save.policy {
        args["policy"] = json!(policy);
    }
    patch.context.bind_arguments(&mut args)?;
    if let Some(policy) = patch.ticket_cleanup {
        if !policy.is_valid() {
            return Err(Error::InvalidInput);
        }
        args["ticket_cleanup"] = json!(policy);
    }
    if let Some(settings) = &patch.work_health_settings {
        checklist_store_activity::health::validate_settings(settings)?;
        args["work_health_settings"] = settings.clone();
    }
    if let Some(tag) = save.if_match {
        args["if_match"] = json!(tag);
    }
    if save.explicit_mode {
        args["mode"] = json!(FUTURE_ATTEMPTS);
    }
    if let Some(reason) = save.reason {
        args["reason"] = json!(reason);
    }
    let change = Change {
        project: save.project.to_owned(),
        device: save.device.map(str::to_owned),
        expected_revision: save.expected_revision,
        if_match: save.if_match.map(str::to_owned),
        policy: save.policy,
        reason: save.reason.map(str::to_owned),
        patch,
    };
    Ok(Prepared { args, change })
}

async fn update_policy(
    db: &mut PgConnection,
    change: &Change,
    current: &mut Settings,
    next_policy: Policy,
) -> Result<(), Error> {
    let project = &change.project;
    let old_policy: Value = sqlx::query_scalar(
        "SELECT (CASE WHEN jsonb_typeof(details->'policy')='object'
                     THEN details->'policy' ELSE '{}'::jsonb END)
                || jsonb_build_object('agent_rule_changes',agent_rule_changes)
         FROM checklist.projects WHERE id=$1",
    )
    .bind(project)
    .fetch_one(&mut *db)
    .await?;
    retain_policy(db, project, current.policy_revision, &old_policy).await?;
    let mut policy = old_policy;
    policy["agent_rule_changes"] = json!(next_policy.agent_rule_changes);

    let (revision, settings_revision, policy_revision): (i64, i64, i64) = sqlx::query_as(
        "UPDATE checklist.projects
           SET agent_rule_changes = $2, revision = revision + 1,
               settings_revision = settings_revision + 1, policy_revision = policy_revision + 1,
               details = jsonb_set(details, '{policy}', $3::jsonb),
               updated_at = clock_timestamp()
           WHERE id = $1
           RETURNING revision::bigint, settings_revision::bigint, policy_revision::bigint",
    )
    .bind(project)
    .bind(next_policy.agent_rule_changes.as_str())
    .bind(&policy)
    .fetch_one(&mut *db)
    .await?;
    if !retain_policy(db, project, policy_revision, &policy).await? {
        return Err(Error::Conflict);
    }
    current.revision = revision;
    current.settings_revision = settings_revision;
    current.policy_revision = policy_revision;
    current.policy = next_policy;
    apply_settings_patch(db, project, &change.patch).await?;

    Ok(())
}
fn complete_work(
    change: &Change,
    owner: &VerifiedOwner,
    current: &Settings,
    data: Value,
    context_changed: bool,
) -> TransactionWork<CommandOutcome> {
    let project = &change.project;
    let mut work = TransactionWork::new(CommandOutcome::Complete(Terminal::Success(
        ReceiptBody::Inline(data),
    )));
    let event = |kind: &str, payload| EventDraft {
        id: Uuid::new_v4(),
        project_id: Some(project.clone()),
        entity_id: Some(project.clone()),
        actor: owner.principal().to_owned(),
        kind: kind.to_owned(),
        entity_kind: Some("project".to_owned()),
        entity_revision: Some(current.revision),
        visibility: "project".to_owned(),
        visibility_key: None,
        owner_proof_id: Some(owner.proof_id()),
        payload,
    };
    if change.policy.is_some() {
        work.events.push(event(
            "policy_updated",
            json!({
                "mode": FUTURE_ATTEMPTS, "policy_revision": current.policy_revision,
                "external_processes_stopped": false, "origin": "human_ui", "reason": change.reason,
            }),
        ));
    }
    if change.policy.is_some() || context_changed {
        work.events.push(event(
            "project_settings_saved",
            json!({"atomic":true,"origin":"human_ui"}),
        ));
    }
    work
}
