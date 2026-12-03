//! Scoped read and transactional save for the owner rule-change switch.

use crate::{
    Error,
    admission::{CommandOutcome, Receipt, ReceiptBody, RemovalScope, Terminal, TransactionWork},
    events::EventDraft,
    identity::{AuthError, IdentityService, Mutation, OwnerCommand, VerifiedOwner},
};
use checklist_domain::{
    identity::Digest,
    owner_settings_slice::{
        AgentRuleChanges, FUTURE_ATTEMPTS, GET, Policy, REVISION_CONFLICT, SAVE, Settings,
    },
    retention_records::ClosedPolicy,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub struct View {
    pub data: Settings,
    pub etag: String,
    pub extended: Value,
}

impl View {
    pub fn projection(&self) -> Value {
        let mut data = json!(self.data);
        if let (Some(data), Some(extended)) = (data.as_object_mut(), self.extended.as_object()) {
            data.extend(extended.clone());
        }
        data
    }
}

#[derive(Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsPatch {
    pub ticket_cleanup: Option<ClosedPolicy>,
    pub work_health_settings: Option<Value>,
}

impl SettingsPatch {
    pub fn from_arguments(args: &Value) -> Result<Self, Error> {
        let mut patch = serde_json::Map::new();
        for field in ["ticket_cleanup", "work_health_settings"] {
            if let Some(value) = args.get(field) {
                if value.is_null() {
                    return Err(Error::InvalidInput);
                }
                patch.insert(field.into(), value.clone());
            }
        }
        serde_json::from_value(Value::Object(patch)).map_err(|_| Error::InvalidInput)
    }

    fn changes_work(&self) -> bool {
        self.ticket_cleanup.is_some() || self.work_health_settings.is_some()
    }
}

pub async fn read(
    identity: &IdentityService,
    access: &str,
    project: &str,
) -> Result<View, AuthError> {
    identity.read_project_settings(access, project).await
}

pub struct Save<'a> {
    pub project: &'a str,
    pub mutation: Mutation<'a>,
    pub expected_revision: i64,
    /// The normalized scope-bound validator signed as the logical `if_match` argument.
    pub if_match: Option<&'a str>,
    pub policy: Policy,
    pub reason: Option<&'a str>,
    pub explicit_mode: bool,
}

pub async fn save(
    identity: &IdentityService,
    access: &str,
    save: Save<'_>,
) -> Result<Receipt, AuthError> {
    save_with_settings(identity, access, save, SettingsPatch::default()).await
}

pub async fn save_with_settings(
    identity: &IdentityService,
    access: &str,
    save: Save<'_>,
    patch: SettingsPatch,
) -> Result<Receipt, AuthError> {
    let mut args = json!({"expected_revision": save.expected_revision, "policy": save.policy});
    if let Some(policy) = patch.ticket_cleanup {
        if !policy.is_valid() {
            return Err(Error::InvalidInput.into());
        }
        args["ticket_cleanup"] = json!(policy);
    }
    if let Some(settings) = &patch.work_health_settings {
        crate::activity::validate_settings(settings)?;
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
    let command = OwnerCommand {
        method: SAVE,
        project: Some(save.project),
        command_id: save.mutation.command_id,
        admission: save.mutation.admission,
        signature: save.mutation.signature,
        args: &args,
        legacy_digest: None,
        removal_scope: RemovalScope::Project,
        removes_content: false,
    };
    // Only submit_owner can invoke this callback with a verified proof. Own
    // the inputs so the callback can safely run again after a retried transaction.
    let prepare_work = patch.changes_work();
    let change = Change {
        project: save.project.to_owned(),
        device: save
            .mutation
            .signature
            .map(|headers| headers.device_id.clone()),
        expected_revision: save.expected_revision,
        if_match: save.if_match.map(str::to_owned),
        policy: save.policy,
        reason: save.reason.map(str::to_owned),
        patch,
    };
    identity
        .submit_owner_with_work_fence(access, command, prepare_work, move |db, owner| {
            Box::pin(apply(db, change.clone(), owner))
        })
        .await
}

pub(super) async fn view(
    db: &mut PgConnection,
    project: &str,
    issuer: &str,
) -> Result<View, Error> {
    let row = sqlx::query!(
        r#"SELECT p.revision::bigint AS "revision!", p.settings_revision::bigint AS "settings_revision!",
                  p.policy_revision::bigint AS "policy_revision!", p.agent_rule_changes,
                  jsonb_build_array(i.server_id, i.incarnation, i.authority_epoch,
                                    g.issuer_id, b.generation, g.generation) AS "binding!"
           FROM checklist.projects p
           JOIN checklist.project_grants g ON g.project_id = p.id AND g.issuer_id = $2
           JOIN checklist.issuer_bindings b ON b.id = g.issuer_id
           CROSS JOIN checklist.installation i
           WHERE p.id = $1 AND g.revoked_at IS NULL"#,
        project,
        issuer,
    )
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::NotFound)?;
    let data = Settings {
        id: project.to_owned(),
        revision: row.revision,
        settings_revision: row.settings_revision,
        policy_revision: row.policy_revision,
        policy: Policy {
            agent_rule_changes: AgentRuleChanges::parse(&row.agent_rule_changes)
                .ok_or(Error::Conflict)?,
        },
    };
    let cleanup = crate::retention_records::closed_policy(db, project).await?;
    let health: Option<Value> = sqlx::query_scalar(
        "SELECT details->'work_health_settings' FROM checklist.projects WHERE id=$1",
    )
    .bind(project)
    .fetch_one(db)
    .await?;
    let extended = json!({"ticket_cleanup":cleanup,"work_health_settings":health.unwrap_or_else(|| json!({
        "enabled":true,"inactivity_minutes":20,"response_grace_minutes":20,
    }))});
    let digest = Digest::canonical(&(GET, row.binding, &data))?;
    Ok(View {
        etag: format!("\"{}-{digest}\"", data.revision),
        data,
        extended,
    })
}

#[derive(Clone)]
struct Change {
    project: String,
    device: Option<String>,
    expected_revision: i64,
    if_match: Option<String>,
    policy: Policy,
    reason: Option<String>,
    patch: SettingsPatch,
}

async fn apply(
    db: &mut PgConnection,
    change: Change,
    owner: VerifiedOwner,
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
    } = view(db, project, device).await?;
    if !current.matches_revision(change.expected_revision)
        || change.if_match.is_some_and(|tag| tag != etag)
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
    policy["agent_rule_changes"] = json!(change.policy.agent_rule_changes);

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
    .bind(change.policy.agent_rule_changes.as_str())
    .bind(&policy)
    .fetch_one(&mut *db)
    .await?;
    if !retain_policy(db, project, policy_revision, &policy).await? {
        return Err(Error::Conflict);
    }
    current.revision = revision;
    current.settings_revision = settings_revision;
    current.policy_revision = policy_revision;
    current.policy = change.policy;
    apply_settings_patch(db, project, &change.patch).await?;

    let data = if change.patch.changes_work() {
        view(db, project, device).await?.projection()
    } else {
        serde_json::to_value(&current).map_err(|_| Error::Conflict)?
    };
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
    work.events.push(event(
        "policy_updated",
        json!({
            "mode": FUTURE_ATTEMPTS, "policy_revision": current.policy_revision,
            "external_processes_stopped": false, "origin": "human_ui", "reason": change.reason,
        }),
    ));
    work.events.push(event(
        "project_settings_saved",
        json!({"atomic":true,"origin":"human_ui"}),
    ));
    Ok(work)
}

pub(crate) async fn apply_settings_patch(
    db: &mut PgConnection,
    project: &str,
    patch: &SettingsPatch,
) -> Result<(), Error> {
    if let Some(policy) = patch.ticket_cleanup {
        crate::retention_records::save_closed_policy(db, project, policy).await?;
    }
    if let Some(settings) = &patch.work_health_settings {
        crate::activity::validate_settings(settings)?;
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
