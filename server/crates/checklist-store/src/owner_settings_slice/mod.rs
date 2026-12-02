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
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub struct View {
    pub data: Settings,
    pub etag: String,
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
    let mut args = json!({"expected_revision": save.expected_revision, "policy": save.policy});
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
    };
    identity
        .submit_owner(access, command, move |db, owner| {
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
    .fetch_optional(db)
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
    let digest = Digest::canonical(&(GET, row.binding, &data))?;
    Ok(View {
        etag: format!("\"{}-{digest}\"", data.revision),
        data,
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

    let old_policy = sqlx::query_scalar!(
        r#"SELECT COALESCE(r.details->'policy', p.details->'policy', '{}'::jsonb) AS "policy!"
           FROM checklist.projects p
           LEFT JOIN checklist.project_revisions r
             ON r.project_id = p.id AND r.family = 'policy_revision' AND r.version = p.policy_revision
           WHERE p.id = $1"#,
        project,
    )
    .fetch_one(&mut *db)
    .await?;
    let old_policy = if old_policy.is_object() {
        old_policy
    } else {
        json!({})
    };
    retain_policy(db, project, current.policy_revision, &old_policy).await?;
    let policy = normalized_policy(change.policy);

    let updated = sqlx::query!(
        r#"UPDATE checklist.projects
           SET agent_rule_changes = $2, revision = revision + 1,
               settings_revision = settings_revision + 1, policy_revision = policy_revision + 1,
               updated_at = clock_timestamp()
           WHERE id = $1
           RETURNING revision::bigint AS "revision!", settings_revision::bigint AS "settings_revision!",
                     policy_revision::bigint AS "policy_revision!""#,
        project,
        change.policy.agent_rule_changes.as_str(),
    )
    .fetch_one(&mut *db)
    .await?;
    if !retain_policy(db, project, updated.policy_revision, &policy).await? {
        return Err(Error::Conflict);
    }
    current.revision = updated.revision;
    current.settings_revision = updated.settings_revision;
    current.policy_revision = updated.policy_revision;
    current.policy = change.policy;

    let data = serde_json::to_value(&current).map_err(|_| Error::Conflict)?;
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

// Swift's normalizedPolicy for a switch-only submission with the bundled providers.
fn normalized_policy(policy: Policy) -> Value {
    let providers = ["codex", "claude"];
    let shared_role = json!({
        "providers": providers,
        "preferred_provider": providers[0],
        "preferred_models": [],
    });
    json!({
        "routing_preset": "shared",
        "allowed_providers": providers,
        "roles": {
            "coordinator": shared_role,
            "implementer": shared_role,
            "reviewer": shared_role,
        },
        "required_gates": ["review"],
        "review_batch_policy": "complete_passing_independently",
        "task_kind_overrides": [],
        "allow_human_decision_evidence": false,
        "agent_rule_changes": policy.agent_rule_changes,
        "release_set_holds": false,
        "review_requirements": {},
    })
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
