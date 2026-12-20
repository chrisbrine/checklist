mod authority;
mod commands;
mod native_binding;
mod refusal;
mod status;
use super::{TriageWrite, WorkAttribution, group_id, projection, row_revision, touch};
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use checklist_store_projects::{Actor, Fault, effective_policy, new_id, revision, string};
use serde_json::{Value, json};
use sqlx::PgConnection;
pub use status::caller_orchestration;
use std::collections::BTreeSet;

#[derive(sqlx::FromRow)]
pub(super) struct Current {
    id: String,
    project: String,
    triage: String,
    pub session: String,
    generation: i64,
    revision: i64,
    details: Value,
}

impl Current {
    pub(super) fn held_by(&self, actor: &Actor) -> bool {
        self.canonical_binding(actor) && self.bound_generation() == actor.generation
    }

    fn canonical_binding(&self, actor: &Actor) -> bool {
        actor.proof.is_none()
            && self.session == actor.issuer
            && self.generation == actor.generation
            && self
                .details
                .get("principal")
                .is_none_or(|principal| principal == &actor.principal)
    }

    fn bound_generation(&self) -> i64 {
        self.details["binding_generation"]
            .as_i64()
            .unwrap_or(self.generation)
    }

    fn verified_rebind(&self, actor: &Actor) -> bool {
        self.canonical_binding(actor) && self.bound_generation() < actor.generation
    }
}

pub(super) async fn current(
    db: &mut PgConnection,
    p: &str,
    triage: &str,
) -> Result<Option<Current>, Error> {
    Ok(sqlx::query_as(
        "SELECT id::text,project_id::text AS project,triage_id::text AS triage,session_id::text AS session,
                authorization_generation::bigint AS generation,revision::bigint,details
         FROM checklist.triage_orchestrations WHERE project_id=$1 AND triage_id=$2 AND ended_at IS NULL",
    ).bind(p).bind(triage).fetch_optional(db).await?)
}

pub(super) async fn for_actor(
    db: &mut PgConnection,
    p: &str,
    actor: &Actor,
) -> Result<Option<String>, Error> {
    if actor.proof.is_some() || actor.generation <= 0 {
        return Ok(None);
    }
    Ok(sqlx::query_scalar(
        "SELECT o.triage_id::text FROM checklist.triage_orchestrations o
         JOIN checklist.sessions s ON s.id=o.session_id
         JOIN checklist.triages t ON t.project_id=o.project_id AND t.id=o.triage_id
         WHERE o.project_id=$1 AND o.session_id=$2 AND o.ended_at IS NULL AND NOT t.archived
         AND o.authorization_generation=$3 AND s.authorization_generation=$3
         AND s.state IN ('active','connected') AND s.ended_at IS NULL
         AND COALESCE(o.details->'binding_generation',to_jsonb(o.authorization_generation))=to_jsonb(o.authorization_generation)",
    )
    .bind(p)
    .bind(&actor.issuer)
    .bind(actor.generation)
    .fetch_optional(db)
    .await?)
}

impl TriageWrite<'_> {
    pub async fn orchestrate(
        &mut self,
        db: &mut PgConnection,
        args: &Value,
        project: &Value,
    ) -> Result<String, Fault> {
        let input = self.orchestration_input(db, args, project).await?;
        let selected = input.selected;
        self.check_orchestration_target(db, args, selected).await?;
        self.check_orchestration_conflict(db, &input).await?;
        let mut display = None;
        if input.acquiring {
            display = Some(self.actor.display(db, self.project).await?);
        }
        let triage = self.select_orchestration_triage(db, args, &input).await?;
        let previous = current(db, self.project, &triage).await?;
        let prior_id = self
            .prior_orchestration(db, &triage, input.action, selected, previous.as_ref())
            .await?;
        let orchestration = if input.acquiring {
            self.acquire_orchestration(
                db,
                &input,
                commands::Activation {
                    triage: &triage,
                    previous: previous.as_ref(),
                    prior_id: &prior_id,
                    display,
                },
            )
            .await?
        } else {
            self.progress_orchestration(db, args, &input, previous.as_ref())
                .await?
        };
        let action = input.action;
        let reason = input.reason;
        let kind = if action == "resume" {
            "triage_orchestration_rebound".into()
        } else {
            format!("triage_orchestration_{action}")
        };
        self.record_orchestration_change(
            db,
            &triage,
            &kind,
            json!({
                "orchestration_id":orchestration,"prior_orchestration_id":prior_id,
                "reason":reason,"member_claims_unchanged":true,"memberships_unchanged":true
            }),
            matches!(action, "finish" | "takeover" | "resume").then_some(action),
        )
        .await?;
        Ok(triage)
    }
    async fn record_orchestration_change(
        &mut self,
        db: &mut PgConnection,
        triage: &str,
        kind: &str,
        data: Value,
        ended: Option<&str>,
    ) -> Result<(), Error> {
        let rev = touch(db, self.project, triage).await?;
        self.event(triage, kind, rev, data);
        if let Some(reason) = ended {
            self.archive_empty(db, triage, rev, reason).await?;
        }
        Ok(())
    }

    async fn update_orchestration(
        &self,
        db: &mut PgConnection,
        previous: &Current,
        state: &str,
        details: Value,
    ) -> Result<(), Error> {
        let changed = sqlx::query(
            "UPDATE checklist.triage_orchestrations SET revision=revision+1,state=$4,
               authorization_generation=CASE WHEN $4 IN ('active','fenced') THEN authorization_generation ELSE $6 END,
               ended_at=CASE WHEN $4='active' THEN NULL ELSE clock_timestamp() END,
               details=details || $5::jsonb || CASE WHEN $4='fenced' THEN '{}'::jsonb
                       ELSE jsonb_build_object('last_checkpoint',clock_timestamp()) END
             WHERE project_id=$1 AND id=$2 AND revision=$3 AND ended_at IS NULL",
        ).bind(self.project).bind(&previous.id).bind(previous.revision).bind(state).bind(details).bind(previous.bound_generation())
         .execute(db).await?.rows_affected();
        if changed != 1 {
            return Err(Error::Conflict);
        }
        Ok(())
    }
}

/// Locks for an identity writer, valid only on the transaction that acquired them.
pub struct SessionWorkFences {
    session: String,
    projects: BTreeSet<String>,
}

/// Use after publication/removal fences and before locking target issuer or domain rows.
/// Re-enrollment includes active project grants so queued notes can be carried safely.
pub async fn lock_session_work(
    db: &mut PgConnection,
    session: &str,
    enrollment_project: Option<&str>,
) -> Result<SessionWorkFences, Error> {
    let mut projects: BTreeSet<String> = sqlx::query_scalar(
        "SELECT project_id::text FROM checklist.triage_orchestrations
         WHERE session_id=$1 AND ended_at IS NULL
         UNION SELECT project_id::text FROM checklist.session_projects
         WHERE $2 AND session_id=$1 AND status='active'",
    )
    .bind(session)
    .bind(enrollment_project.is_some())
    .fetch_all(&mut *db)
    .await?
    .into_iter()
    .collect();
    projects.extend(enrollment_project.map(str::to_owned));
    if !projects.is_empty() {
        super::lock_epic_references(db).await?;
        for project in &projects {
            checklist_store_core::lock_project_work(db, project).await?;
        }
    }
    // Serialize with the authorization of new orchestrations in other projects.
    sqlx::query_scalar::<_, String>(
        "SELECT id::text FROM checklist.issuer_bindings WHERE id=$1 FOR UPDATE",
    )
    .bind(session)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unauthorized)?;
    Ok(SessionWorkFences {
        session: session.into(),
        projects,
    })
}

pub enum SessionAuthorityChange {
    IssuerRevoked,
    Reenrolled {
        prior_generation: i64,
        new_generation: i64,
        preserve_binding: bool,
    },
}

/// Call after the authorized identity mutation. Append the returned events in the
/// same transaction. An expanded project set aborts the whole transaction for retry.
pub async fn reconcile_session_authority(
    db: &mut PgConnection,
    fences: &SessionWorkFences,
    attribution: WorkAttribution<'_>,
    change: SessionAuthorityChange,
) -> Result<Vec<EventDraft>, Error> {
    let rows: Vec<Current> = sqlx::query_as(
        "SELECT id::text,project_id::text AS project,triage_id::text AS triage,session_id::text AS session,
                authorization_generation::bigint AS generation,revision::bigint,details
         FROM checklist.triage_orchestrations
         WHERE session_id=$1 AND ended_at IS NULL ORDER BY project_id COLLATE \"C\"",
    )
    .bind(&fences.session)
    .fetch_all(&mut *db)
    .await?;
    if rows
        .iter()
        .any(|row| !fences.projects.contains(&row.project))
    {
        return Err(super::retry_discovery(db).await);
    }
    let actor = attribution.actor();
    let mut events = Vec::new();
    for previous in rows {
        events = authority::reconcile(db, &actor, previous, events, &change).await?;
    }
    Ok(events)
}
