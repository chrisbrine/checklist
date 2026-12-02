use super::{TriageWrite, group_id, orchestration, projection, row_revision, touch};
use crate::{
    Error,
    events::EventDraft,
    projects::{Actor, Fault, id, new_id, revision},
    tickets,
};
use checklist_domain::triages::{Membership, MembershipChange, WorkEvent, membership_change};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

/// Actor snapshot from the authenticated work command already executing on this transaction.
pub struct WorkAttribution<'a> {
    pub principal: &'a str,
    pub session: Option<(&'a str, i64)>,
    pub owner_proof: Option<Uuid>,
}

impl WorkAttribution<'_> {
    pub(super) fn actor(&self) -> Actor {
        let (issuer, generation) = self.session.unwrap_or(("", 0));
        Actor {
            principal: self.principal.to_owned(),
            issuer: issuer.to_owned(),
            generation,
            proof: self.owner_proof,
            key_version: 0,
            command_id: String::new(),
        }
    }
}

#[derive(sqlx::FromRow)]
struct Interval {
    id: String,
    triage: String,
    return_triage: Option<String>,
}

async fn current(db: &mut PgConnection, p: &str, task: &str) -> Result<Option<Interval>, Error> {
    Ok(sqlx::query_as(
        "SELECT id::text,triage_id::text AS triage,details->>'return_triage_id' AS return_triage
         FROM checklist.triage_memberships WHERE project_id=$1 AND task_id=$2 AND exited_at IS NULL",
    ).bind(p).bind(task).fetch_optional(db).await?)
}

impl TriageWrite<'_> {
    async fn leave(
        &mut self,
        db: &mut PgConnection,
        task: &Value,
        interval: &Interval,
        reason: &str,
        target: Option<&str>,
    ) -> Result<i64, Error> {
        let task_id = task["id"].as_str().ok_or(Error::Conflict)?;
        let group = projection::group(db, self.project, &interval.triage).await?;
        let group_revision = row_revision(&group)?;
        let exit = json!({
            "id":new_id(), "project_id":self.project, "membership_id":interval.id,
            "task_id":task_id,"triage_id":interval.triage,"triage_key":group["key"],
            "triage_name":group["name"],"triage_revision":group_revision+1,
            "actor":self.actor.principal,"reason":reason,"status_id":task["status_id"],
            "target_manifest_id":task["current_manifest_id"],"moved_to_triage_id":target,"revision":1
        });
        let exit_id = exit["id"].as_str().ok_or(Error::Conflict)?;
        let exit: Value = sqlx::query_scalar(
            "UPDATE checklist.triage_memberships SET exited_at=GREATEST(joined_at,clock_timestamp()),
             exit_id=$4,exit_reason=$5,revision=revision+1,
             details=details || jsonb_build_object('exit',$6::jsonb)
             WHERE project_id=$1 AND task_id=$2 AND id=$3 AND exited_at IS NULL
             RETURNING $6::jsonb || jsonb_build_object('exited_at',exited_at)",
        ).bind(self.project).bind(task_id).bind(&interval.id).bind(exit_id)
         .bind(reason).bind(&exit).fetch_one(&mut *db).await?;
        let rev = touch(db, self.project, &interval.triage).await?;
        self.event(&interval.triage, "triage_member_exited", rev, exit);
        self.events.push(self.actor.event(
            self.project,
            task_id,
            "task",
            "task_left_triage",
            row_revision(task)?,
            json!({"triage_id":interval.triage,"triage_key":group["key"],
            "triage_name":group["name"],"membership_id":interval.id,"reason":reason}),
        ));
        Ok(rev)
    }

    pub(super) async fn archive_empty(
        &mut self,
        db: &mut PgConnection,
        triage: &str,
        rev: i64,
        after: &str,
    ) -> Result<(), Error> {
        let archived = sqlx::query(
            "UPDATE checklist.triages g SET archived=true,
               details=details || jsonb_build_object('archive_reason','empty_without_orchestrator','archived_at',clock_timestamp())
             WHERE project_id=$1 AND id=$2 AND NOT archived
             AND NOT EXISTS (SELECT 1 FROM checklist.triage_memberships m
                WHERE m.project_id=g.project_id AND m.triage_id=g.id AND m.exited_at IS NULL)
             AND NOT EXISTS (SELECT 1 FROM checklist.triage_orchestrations o
                WHERE o.project_id=g.project_id AND o.triage_id=g.id AND o.ended_at IS NULL)",
        ).bind(self.project).bind(triage).execute(db).await?.rows_affected();
        if archived == 1 {
            self.event(
                triage,
                "triage_archived_automatically",
                rev,
                json!({"reason":"empty_without_orchestrator","after":after,"history_kept":true}),
            );
        }
        Ok(())
    }

    async fn join(
        &mut self,
        db: &mut PgConnection,
        task: &str,
        triage: &str,
        reason: &str,
        return_triage: Option<&str>,
    ) -> Result<(), Error> {
        let group = projection::group(db, self.project, triage).await?;
        let rev = touch(db, self.project, triage).await?;
        let details = json!({
            "triage_key":group["key"], "triage_name":group["name"],
            "join_reason":reason, "originating_triage_revision":rev, "return_triage_id":return_triage
        });
        sqlx::query(
            "INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at,actor,details)
             VALUES ($1,$2,1,$3,$4,clock_timestamp(),$5,$6)",
        ).bind(self.project).bind(new_id()).bind(triage).bind(task).bind(&self.actor.principal)
         .bind(details).execute(db).await?;
        self.event(
            triage,
            "triage_member_added",
            rev,
            json!({"task_id":task,"reason":reason}),
        );
        Ok(())
    }

    pub(crate) async fn membership(
        &mut self,
        db: &mut PgConnection,
        args: &Value,
    ) -> Result<String, Fault> {
        let triage = group_id(args)?;
        let group = projection::group(db, self.project, triage).await?;
        revision(args, row_revision(&group)?)?;

        let removed = if let Some(changes) = args.get("changes") {
            if args.get("task_id").is_some() || args.get("action").is_some() {
                return Err(Fault::code("INVALID_INPUT"));
            }
            let changes = changes
                .as_array()
                .filter(|v| !v.is_empty() && v.len() <= 1000)
                .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
            let mut tasks = std::collections::BTreeSet::new();
            let mut removed = false;
            for change in changes {
                if change.get("expected_task_revision").is_none() {
                    return Err(Fault::code("REVISION_REQUIRED"));
                }
                if !tasks.insert(id(&change["task_id"])?) {
                    return Err(Fault::code("INVALID_INPUT"));
                }
                removed |= self.change_member(db, triage, change).await?;
            }
            removed
        } else {
            self.change_member(db, triage, args).await?
        };
        if removed {
            let rev = row_revision(&projection::group(db, self.project, triage).await?)?;
            self.archive_empty(db, triage, rev, "removed").await?;
        }
        Ok(triage.to_owned())
    }

    async fn change_member(
        &mut self,
        db: &mut PgConnection,
        triage: &str,
        args: &Value,
    ) -> Result<bool, Fault> {
        let task_id = id(&args["task_id"])?;
        let task = tickets::raw(db, self.project, task_id).await?;
        if task["purged"] == true {
            return Err(Fault::code("NOT_FOUND"));
        }
        if let Some(expected) = args.get("expected_task_revision") {
            revision(&json!({"expected_revision":expected}), row_revision(&task)?)?;
        }
        let action = match args.get("action") {
            None => "add",
            Some(value) => value.as_str().ok_or_else(|| Fault::code("INVALID_INPUT"))?,
        };
        let prior = current(db, self.project, task_id).await?;
        let already_member = prior.as_ref().is_some_and(|i| i.triage == triage);
        if action == "remove" {
            let rev = if let Some(prior) = prior.as_ref().filter(|_| already_member) {
                self.leave(db, &task, prior, "removed", None).await?
            } else {
                touch(db, self.project, triage).await?
            };
            self.event(
                triage,
                "triage_member_removed",
                rev,
                json!({"task_id":task_id}),
            );
            return Ok(already_member);
        }
        if !matches!(action, "add" | "update" | "set_exit") {
            return Err(Fault::code("INVALID_INPUT"));
        }
        let group = projection::group(db, self.project, triage).await?;
        if group["archived"] == true || task["trashed"] == true || terminal_reason(&task).is_some()
        {
            return Err(Fault::code("INVALID_TRANSITION"));
        }
        let coordinator = orchestration::current(db, self.project, triage).await?;
        let owner = self.actor.proof.is_some();
        if let Some(coordinator) = &coordinator
            && !owner
            && !coordinator.held_by(self.actor)
        {
            return Err(Fault::Rule(
                "TRIAGE_ORCHESTRATED",
                json!({"orchestrator_session_id":coordinator.session}),
            ));
        }
        if let Some(prior) = prior.as_ref().filter(|_| already_member) {
            sqlx::query(
                "UPDATE checklist.triage_memberships SET revision=revision+1,
                 details=details || jsonb_build_object('updated_at',clock_timestamp())
                 WHERE project_id=$1 AND id=$2 AND exited_at IS NULL",
            )
            .bind(self.project)
            .bind(&prior.id)
            .execute(&mut *db)
            .await?;
            let rev = touch(db, self.project, triage).await?;
            self.event(
                triage,
                "triage_member_updated",
                rev,
                json!({"task_id":task_id}),
            );
            return Ok(false);
        }
        if action != "add" {
            return Err(Fault::code("NOT_FOUND"));
        }
        if let Some(prior) = &prior {
            let old = orchestration::current(db, self.project, &prior.triage).await?;
            if let Some(old) = &old
                && coordinator.is_none()
                && !owner
                && !old.held_by(self.actor)
            {
                return Err(Fault::Rule(
                    "TRIAGE_MEMBERSHIP_CONFLICT",
                    json!({"triage_id":prior.triage}),
                ));
            }
            let reason = if old.is_some() {
                "other_orchestrator"
            } else {
                "removed"
            };
            let rev = self.leave(db, &task, prior, reason, Some(triage)).await?;
            self.archive_empty(db, &prior.triage, rev, reason).await?;
        }
        self.join(
            db,
            task_id,
            triage,
            "explicit_add",
            prior.as_ref().and_then(|m| m.return_triage.as_deref()),
        )
        .await?;
        Ok(false)
    }

    pub(super) async fn reconcile(
        &mut self,
        db: &mut PgConnection,
        task: &Value,
        event: WorkEvent<'_>,
    ) -> Result<Option<String>, Error> {
        let terminal = terminal_reason(task);
        if terminal.is_none() && matches!(event, WorkEvent::Status) {
            return Ok(None);
        }
        let task_id = task["id"].as_str().ok_or(Error::Conflict)?;
        let interval = current(db, self.project, task_id).await?;
        let current_orchestrated = match &interval {
            Some(interval) => orchestration::current(db, self.project, &interval.triage)
                .await?
                .is_some(),
            None => false,
        };
        let orchestrated_by_caller =
            if matches!(event, WorkEvent::Claim { .. }) && terminal.is_none() {
                orchestration::for_actor(db, self.project, self.actor).await?
            } else {
                None
            };
        let mut live_return = None;
        if let WorkEvent::VerdictReturn { return_triage } = event
            && let Some(target) = return_triage.or_else(|| {
                interval
                    .as_ref()
                    .map(|i| i.return_triage.as_deref().unwrap_or(&i.triage))
            })
            && orchestration::current(db, self.project, target)
                .await?
                .is_some()
        {
            live_return = Some(target);
        }
        let member = interval.as_ref().map(|interval| Membership {
            triage: &interval.triage,
            return_triage: interval.return_triage.as_deref(),
            orchestrated: current_orchestrated,
        });
        match membership_change(
            member,
            orchestrated_by_caller.as_deref(),
            event,
            terminal,
            live_return,
        ) {
            MembershipChange::Keep => Ok(None),
            MembershipChange::RecordReturn(triage) => {
                sqlx::query(
                    "UPDATE checklist.triage_memberships SET revision=revision+1,
                        details=details || jsonb_build_object('return_triage_id',$3::text,'updated_at',clock_timestamp())
                     WHERE project_id=$1 AND task_id=$2 AND exited_at IS NULL",
                ).bind(self.project).bind(task_id).bind(triage).execute(&mut *db).await?;
                let rev = touch(db, self.project, triage).await?;
                self.event(
                    triage,
                    "triage_return_recorded",
                    rev,
                    json!({"task_id":task_id,"return_triage_id":triage}),
                );
                Ok(Some(triage.to_owned()))
            }
            MembershipChange::Move {
                target,
                exit_reason,
                join_reason,
                return_triage,
            } => {
                if let Some(interval) = &interval {
                    let rev = self.leave(db, task, interval, exit_reason, target).await?;
                    self.archive_empty(db, &interval.triage, rev, exit_reason)
                        .await?;
                }
                if let Some(target) = target {
                    self.join(db, task_id, target, join_reason, return_triage)
                        .await?;
                }
                Ok(None)
            }
        }
    }
}

fn terminal_reason(task: &Value) -> Option<&'static str> {
    match task["status_category"].as_str() {
        Some("done") => Some("done"),
        Some("cancelled" | "canceled") => Some("canceled"),
        _ if task["disposition"] == "superseded" => Some("canceled"),
        _ => None,
    }
}

/// Reconcile a work action on the caller's transaction, after the authoritative ticket
/// update. The caller must take the project work fence before changing the ticket
/// or its authority, and append the returned events in that same transaction.
/// Submission returns the ID to pin on the implementing attempt.
pub async fn reconcile_work(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    event: WorkEvent<'_>,
    attribution: WorkAttribution<'_>,
) -> Result<(Option<String>, Vec<EventDraft>), Error> {
    let actor = attribution.actor();
    let mut write = TriageWrite {
        project,
        actor: &actor,
        events: Vec::new(),
    };
    let task = tickets::raw(db, project, task).await?;
    let pin = write.reconcile(db, &task, event).await?;
    Ok((pin, write.events))
}
