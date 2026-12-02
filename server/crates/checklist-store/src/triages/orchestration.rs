use super::{TriageWrite, WorkAttribution, group_id, projection, row_revision, touch};
use crate::{
    Error,
    events::EventDraft,
    projects::{Actor, Fault, effective_policy, new_id, revision, string},
};
use serde_json::{Value, json};
use sqlx::PgConnection;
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
    pub fn held_by(&self, actor: &Actor) -> bool {
        self.canonical_binding(actor) && self.bound_generation() == actor.generation
    }

    fn canonical_binding(&self, actor: &Actor) -> bool {
        actor.proof.is_none() && self.session == actor.issuer && self.generation == actor.generation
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
         AND o.authorization_generation=$3 AND s.authorization_generation=$3 AND s.state='active'
         AND COALESCE(o.details->'binding_generation',to_jsonb(o.authorization_generation))=to_jsonb(o.authorization_generation)",
    )
    .bind(p)
    .bind(&actor.issuer)
    .bind(actor.generation)
    .fetch_optional(db)
    .await?)
}

impl TriageWrite<'_> {
    pub(crate) async fn orchestrate(
        &mut self,
        db: &mut PgConnection,
        args: &Value,
        project: &Value,
    ) -> Result<String, Fault> {
        let action = args["action"]
            .as_str()
            .filter(|action| {
                matches!(
                    *action,
                    "start" | "checkpoint" | "finish" | "takeover" | "resume"
                )
            })
            .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
        let owner = self.actor.proof.is_some();
        if owner && action != "finish" {
            return Err(Fault::code("ACTUAL_SESSION_REQUIRED"));
        }
        let acquiring = matches!(action, "start" | "takeover" | "resume");
        let provider = if acquiring {
            let provider: String = sqlx::query_scalar(
                "SELECT s.provider FROM checklist.sessions s
                 JOIN checklist.native_conversations n ON n.session_id=s.id
                 JOIN checklist.session_projects p ON p.session_id=s.id
                 WHERE s.id=$1 AND s.state='active' AND p.project_id=$2 AND p.status='active'
                 AND s.authorization_generation=$3",
            )
            .bind(&self.actor.issuer)
            .bind(self.project)
            .bind(self.actor.generation)
            .fetch_optional(&mut *db)
            .await?
            .ok_or_else(|| Fault::code("ACTUAL_SESSION_REQUIRED"))?;
            let policy = effective_policy(&project["policy"], "");
            if !matches!(provider.as_str(), "codex" | "claude")
                || !policy["roles"]["coordinator"]["providers"]
                    .as_array()
                    .is_some_and(|providers| {
                        providers.iter().any(|value| value == provider.as_str())
                    })
            {
                return Err(Fault::code("POLICY_DENIED"));
            }
            Some(provider)
        } else {
            None
        };
        let progress = args
            .get("progress")
            .map(|v| string(v, 4000, false))
            .transpose()?;
        let selected = if args.get("triage_id").is_some() || args.get("group_id").is_some() {
            Some(group_id(args)?)
        } else if action == "start" {
            None
        } else {
            return Err(Fault::code("INVALID_INPUT"));
        };
        let reason = if matches!(action, "takeover" | "resume") || owner {
            Some(string(&args["reason"], 4000, false)?)
        } else {
            args.get("reason")
                .map(|value| string(value, 4000, true))
                .transpose()?
        };
        if let Some(triage) = selected {
            let group = projection::group(db, self.project, triage).await?;
            revision(args, row_revision(&group)?)?;
            if group["archived"] == true {
                return Err(Fault::code("INVALID_TRANSITION"));
            }
        }
        if acquiring {
            // This includes recorded recoverable bindings. A new generation may
            // never cause a second current row for the same canonical session.
            let existing: Option<String> = sqlx::query_scalar(
                "SELECT triage_id::text FROM checklist.triage_orchestrations
                 WHERE project_id=$1 AND session_id=$2 AND ended_at IS NULL",
            )
            .bind(self.project)
            .bind(&self.actor.issuer)
            .fetch_optional(&mut *db)
            .await?;
            if let Some(other) = existing.filter(|found| Some(found.as_str()) != selected) {
                return Err(Fault::Rule(
                    "TRIAGE_ORCHESTRATOR_CONFLICT",
                    json!({"triage_id":other}),
                ));
            }
        }
        let mut display = None;
        if acquiring {
            display = Some(self.actor.display(db, self.project).await?);
        }
        let triage = if let Some(triage) = selected {
            triage.to_owned()
        } else {
            let prefix = match provider.as_deref() {
                Some("codex") => "Codex",
                _ => "Claude",
            };
            let name = format!(
                "{prefix} · {}",
                self.actor.issuer.chars().take(8).collect::<String>()
            );
            let name = args
                .get("name")
                .map(|v| string(v, 200, false))
                .transpose()?
                .unwrap_or(&name);
            self.create(db, name, json!({"purpose":""})).await?
        };
        let previous = current(db, self.project, &triage).await?;
        let prior_id: Option<String> =
            if action == "start" && selected.is_some() && previous.is_none() {
                sqlx::query_scalar(
                    "SELECT id::text FROM checklist.triage_orchestrations
                 WHERE project_id=$1 AND triage_id=$2 AND ended_at IS NOT NULL
                 ORDER BY started_at DESC NULLS LAST,id DESC LIMIT 1",
                )
                .bind(self.project)
                .bind(&triage)
                .fetch_optional(&mut *db)
                .await?
            } else {
                previous.as_ref().map(|row| row.id.clone())
            };
        let orchestration =
            match action {
                "start" | "takeover" | "resume" => {
                    let next = new_id();
                    let mut details = json!({
                        "provider":provider,"principal":self.actor.principal,
                        "actor_display":display,"binding_generation":self.actor.generation,
                    });
                    match (action, previous.as_ref()) {
                        ("start", None) => {}
                        ("start", Some(_)) => return Err(Fault::code("CLAIM_CONFLICT")),
                        ("takeover", Some(previous)) if previous.session != self.actor.issuer => {
                            self.update_orchestration(db, previous, "taken_over",
                            json!({"takeover_reason":reason,"taken_over_by_orchestration_id":next,
                                   "taken_over_by_session_id":self.actor.issuer})).await?;
                            details["takeover_from_orchestration_id"] = json!(previous.id);
                            details["takeover_reason"] = json!(reason);
                            if let Some(progress) = previous.details.get("progress") {
                                details["takeover_context"] = progress.clone();
                            }
                        }
                        ("takeover", Some(_)) => return Err(Fault::code("INVALID_INPUT")),
                        ("takeover", None) => return Err(Fault::code("INVALID_TRANSITION")),
                        ("resume", Some(previous)) if previous.verified_rebind(self.actor) => {
                            self.update_orchestration(
                                db,
                                previous,
                                "resumed",
                                json!({"resume_reason":reason,"resumed_by_orchestration_id":next,
                                   "resumed_by_authorization_generation":self.actor.generation}),
                            )
                            .await?;
                            details["resumed_from_orchestration_id"] = json!(previous.id);
                            details["resume_reason"] = json!(reason);
                            if let Some(progress) = previous.details.get("progress") {
                                details["progress"] = progress.clone();
                            }
                        }
                        _ => return Err(Fault::code("FORBIDDEN")),
                    }
                    if let Some(progress) = progress {
                        details["progress"] = json!(progress);
                    }
                    sqlx::query(
                    "INSERT INTO checklist.triage_orchestrations(project_id,id,revision,triage_id,
                       session_id,authorization_generation,state,started_at,prior_id,details)
                     VALUES ($1,$2,1,$3,$4,$5,'active',clock_timestamp(),$6,
                            $7::jsonb || jsonb_build_object('last_checkpoint',clock_timestamp()))",
                )
                .bind(self.project)
                .bind(&next)
                .bind(&triage)
                .bind(&self.actor.issuer)
                .bind(self.actor.generation)
                .bind(&prior_id)
                .bind(details)
                .execute(&mut *db)
                .await?;
                    next
                }
                _ => {
                    let previous = previous
                        .as_ref()
                        .ok_or_else(|| Fault::code("INVALID_TRANSITION"))?;
                    let mut details = json!({});
                    if !owner && !previous.held_by(self.actor) {
                        if action != "finish" || !previous.verified_rebind(self.actor) {
                            return Err(Fault::code("FORBIDDEN"));
                        }
                        details["recovery_finish_reason"] =
                            json!(string(&args["reason"], 4000, false)?);
                        details["finished_by_authorization_generation"] =
                            json!(self.actor.generation);
                    }
                    if let Some(progress) = progress {
                        details["progress"] = json!(progress);
                    }
                    if owner {
                        details["owner_finish_reason"] = json!(reason);
                    }
                    let state = if action == "finish" {
                        "finished"
                    } else {
                        "active"
                    };
                    self.update_orchestration(db, previous, state, details)
                        .await?;
                    previous.id.clone()
                }
            };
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
pub struct SessionWorkFences<'a> {
    session: &'a str,
    projects: BTreeSet<String>,
}

/// Use after publication/removal fences and before locking target issuer or domain rows.
/// Re-enrollment includes the project whose grant it will update, even if it has no Triage.
pub async fn lock_session_work<'a>(
    db: &mut PgConnection,
    session: &'a str,
    enrollment_project: Option<&str>,
) -> Result<SessionWorkFences<'a>, Error> {
    let mut projects: BTreeSet<String> = sqlx::query_scalar(
        "SELECT project_id::text FROM checklist.triage_orchestrations
         WHERE session_id=$1 AND ended_at IS NULL",
    )
    .bind(session)
    .fetch_all(&mut *db)
    .await?
    .into_iter()
    .collect();
    projects.extend(enrollment_project.map(str::to_owned));
    if !projects.is_empty() {
        super::lock_epic_references(db).await?;
        for project in &projects {
            crate::projects::lock_project_work(db, project).await?;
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
    Ok(SessionWorkFences { session, projects })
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
    fences: &SessionWorkFences<'_>,
    attribution: WorkAttribution<'_>,
    change: SessionAuthorityChange,
) -> Result<Vec<EventDraft>, Error> {
    let rows: Vec<Current> = sqlx::query_as(
        "SELECT id::text,project_id::text AS project,triage_id::text AS triage,session_id::text AS session,
                authorization_generation::bigint AS generation,revision::bigint,details
         FROM checklist.triage_orchestrations
         WHERE session_id=$1 AND ended_at IS NULL ORDER BY project_id COLLATE \"C\"",
    )
    .bind(fences.session)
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
        let mut write = TriageWrite {
            project: &previous.project,
            actor: &actor,
            events,
        };
        let (reason, generation) = match change {
            SessionAuthorityChange::IssuerRevoked => ("issuer_revoked", None),
            SessionAuthorityChange::Reenrolled {
                prior_generation,
                new_generation,
                preserve_binding,
            } => (
                "agent_reenrolled",
                (preserve_binding && previous.generation == prior_generation)
                    .then_some(new_generation),
            ),
        };
        let (kind, ended) = if let Some(generation) = generation {
            let changed = sqlx::query(
                "UPDATE checklist.triage_orchestrations SET revision=revision+1,authorization_generation=$4
                 WHERE project_id=$1 AND id=$2 AND revision=$3 AND ended_at IS NULL",
            ).bind(&previous.project).bind(&previous.id).bind(previous.revision).bind(generation)
             .execute(&mut *db).await?.rows_affected();
            if changed != 1 {
                return Err(Error::Conflict);
            }
            ("triage_orchestration_recovery_required", None)
        } else {
            write
                .update_orchestration(db, &previous, "fenced", json!({}))
                .await?;
            ("triage_orchestration_fenced", Some(reason))
        };
        write
            .record_orchestration_change(
                db,
                &previous.triage,
                kind,
                json!({
                    "orchestration_id":previous.id,"reason":reason,
                    "member_claims_unchanged":true,"memberships_unchanged":true
                }),
                ended,
            )
            .await?;
        events = write.events;
    }
    Ok(events)
}
