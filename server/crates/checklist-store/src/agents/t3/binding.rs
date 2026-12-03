use super::{T3, option_value, path_segment};
use crate::{
    Error,
    base::{Lane, mark_semantic},
    identity::OperatorAuthority,
    projects::lock_project_work,
};
use checklist_domain::identity::{Digest, Origin, identifier_valid};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;

const APPROVED: &str = "t3_approved_binding";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub machine_id: String,
    pub t3_project_id: String,
    pub environment_id: String,
    pub workspace_identity: Digest,
    pub provider: String,
    pub provider_instance_id: String,
    pub model: String,
}

impl Binding {
    pub fn digest(&self) -> Result<Digest, Error> {
        Ok(Digest::canonical(self)?)
    }

    fn valid(&self) -> bool {
        identifier_valid(&self.machine_id)
            && option_value(&self.t3_project_id)
            && path_segment(&self.environment_id)
            && option_value(&self.provider_instance_id)
            && matches!(self.provider.as_str(), "codex" | "claude")
            && option_value(&self.model)
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovedBinding {
    pub workspace_id: String,
    pub binding: Binding,
    pub t3_project_label: String,
}

#[derive(Deserialize, Serialize)]
struct StoredApproval {
    binding: Binding,
    t3_project_label: String,
    machine_generation: i64,
    workspace_revision: i64,
    machine_grant_generation: i64,
}

impl T3 {
    /// The restricted server operator installs an explicitly approved, trusted
    /// deployment binding. Agent and machine requests cannot approve targets.
    pub async fn approve_binding(
        &self,
        authority: &OperatorAuthority,
        project: &str,
        input: &ApprovedBinding,
    ) -> Result<(), Error> {
        self.identity.require_operator(authority)?;
        if !identifier_valid(project)
            || !identifier_valid(&input.workspace_id)
            || !input.binding.valid()
            || !label_valid(&input.t3_project_label)
        {
            return Err(Error::InvalidInput);
        }
        let store = &self.identity.store;
        let (mut db, _) = store.begin(Lane::Write).await?;
        lock_scope(&mut db, project).await?;
        let (machine_generation, workspace_revision, machine_grant_generation, fingerprint) =
            sqlx::query_as::<_, (i64, i64, i64, Vec<u8>)>(
                "SELECT m.generation::bigint,w.revision::bigint,g.generation::bigint,w.root_fingerprint::bytea
                 FROM checklist.issuer_bindings m JOIN checklist.identity_machines native ON native.issuer_id=m.id
                 JOIN checklist.project_grants g ON g.issuer_id=m.id
                 JOIN checklist.workspace_grants w ON w.machine_id=m.id AND w.project_id=g.project_id
                 WHERE m.id=$1 AND m.kind='machine' AND m.revoked_at IS NULL AND g.project_id=$2
                   AND g.revoked_at IS NULL AND (g.workspace_id IS NULL OR g.workspace_id=w.id) AND w.id=$3 AND w.revoked_at IS NULL AND w.permission='write'
                   AND native.providers::jsonb ? $4 FOR SHARE OF m,native,g,w",
            )
            .bind(&input.binding.machine_id)
            .bind(project)
            .bind(&input.workspace_id)
            .bind(&input.binding.provider)
            .fetch_optional(&mut *db)
            .await?
            .ok_or(Error::Unauthorized)?;
        if input.binding.workspace_identity.as_bytes() != fingerprint.as_slice() {
            return Err(Error::Unauthorized);
        }
        let approval = StoredApproval {
            binding: input.binding.clone(),
            t3_project_label: input.t3_project_label.clone(),
            machine_generation,
            workspace_revision,
            machine_grant_generation,
        };
        let stored = sqlx::query(
            "INSERT INTO checklist.internal_receipts AS r
                (id,project_id,family,revision,subject_id,state,created_at,details)
             VALUES ($1,$2,$3,1,$4,'approved',clock_timestamp(),$5)
             ON CONFLICT (id) DO UPDATE SET revision=r.revision+1,state='approved',details=excluded.details
             WHERE r.family=excluded.family AND r.project_id=excluded.project_id
                AND r.subject_id=excluded.subject_id",
        )
        .bind(approval_key(project, &input.workspace_id)?)
        .bind(project)
        .bind(APPROVED)
        .bind(&input.workspace_id)
        .bind(serde_json::to_value(approval).map_err(|_| Error::Conflict)?)
        .execute(&mut *db)
        .await?;
        if stored.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
        mark_semantic(&mut db).await?;
        db.commit().await?;
        Ok(())
    }

    pub async fn revoke_binding(
        &self,
        authority: &OperatorAuthority,
        project: &str,
        workspace: &str,
    ) -> Result<(), Error> {
        self.identity.require_operator(authority)?;
        if !identifier_valid(project) || !identifier_valid(workspace) {
            return Err(Error::InvalidInput);
        }
        let (mut db, _) = self.identity.store.begin(Lane::Write).await?;
        lock_scope(&mut db, project).await?;
        sqlx::query(
            "UPDATE checklist.internal_receipts SET state='revoked',revision=revision+1
             WHERE id=$1 AND project_id=$2 AND family=$3 AND subject_id=$4 AND state='approved'",
        )
        .bind(approval_key(project, workspace)?)
        .bind(project)
        .bind(APPROVED)
        .bind(workspace)
        .execute(&mut *db)
        .await?;
        mark_semantic(&mut db).await?;
        db.commit().await?;
        Ok(())
    }
}

pub(super) async fn lock_scope(db: &mut PgConnection, project: &str) -> Result<(), Error> {
    sqlx::query("SELECT epoch FROM checklist.store_removal_fence FOR SHARE")
        .fetch_one(&mut *db)
        .await?;
    sqlx::query("SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$1 FOR SHARE")
        .bind(project)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::NotFound)?;
    lock_project_work(db, project).await
}

fn approval_key(project: &str, workspace: &str) -> Result<String, Error> {
    let digest = Digest::canonical(&(project, workspace))?;
    Ok(format!("t3-binding:{digest}"))
}

fn label_valid(text: &str) -> bool {
    (1..=256).contains(&text.len()) && !text.chars().any(char::is_control)
}

/// Add the approved origin to an already authorized exact owner ticket read.
pub async fn ticket_hint(
    _db: &mut PgConnection,
    origin: Option<&Origin>,
    _project: &str,
    _task: &str,
) -> Result<Value, Error> {
    let Some(origin) = origin else {
        return Ok(json!({"unavailable_reason":"The approved T3 site is unavailable."}));
    };
    Ok(json!({
        "approved_origin":origin.as_str(),
        "unavailable_reason":"Start in T3 and Open in T3 are unavailable in this release.",
        "start_preview":null,
        "verified_thread":null
    }))
}
