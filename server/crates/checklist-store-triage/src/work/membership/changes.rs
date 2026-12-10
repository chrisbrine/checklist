use super::*;

impl TriageWrite<'_> {
    pub(super) async fn change_members(
        &mut self,
        db: &mut PgConnection,
        triage: &str,
        args: &Value,
        changes: &Value,
    ) -> Result<bool, Fault> {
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
            validate_change(change, &mut tasks)?;
            removed |= self.change_member(db, triage, change).await?;
        }
        Ok(removed)
    }
    pub(super) async fn remove_member(
        &mut self,
        db: &mut PgConnection,
        triage: &str,
        task_id: &str,
        task: &Value,
        prior: Option<&Interval>,
    ) -> Result<bool, Fault> {
        let rev = if let Some(prior) = prior {
            self.leave(db, task, prior, "removed", None).await?
        } else {
            touch(db, self.project, triage).await?
        };
        self.event(
            triage,
            "triage_member_removed",
            rev,
            json!({"task_id":task_id}),
        );
        Ok(prior.is_some())
    }
    pub(super) async fn update_member(
        &mut self,
        db: &mut PgConnection,
        triage: &str,
        task_id: &str,
        prior: &Interval,
    ) -> Result<(), Fault> {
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
        Ok(())
    }
    pub(super) async fn member_destination(
        &self,
        db: &mut PgConnection,
        triage: &str,
        task: &Value,
    ) -> Result<Option<orchestration::Current>, Fault> {
        let group = projection::group(db, self.project, triage).await?;
        if group["archived"] == true || task["trashed"] == true || terminal_reason(task).is_some() {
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
        Ok(coordinator)
    }
    pub(super) async fn move_prior(
        &mut self,
        db: &mut PgConnection,
        triage: &str,
        task: &Value,
        prior: &Interval,
        coordinated: bool,
    ) -> Result<(), Fault> {
        let old = orchestration::current(db, self.project, &prior.triage).await?;
        if let Some(old) = &old
            && !coordinated
            && self.actor.proof.is_none()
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
        let rev = self.leave(db, task, prior, reason, Some(triage)).await?;
        self.archive_empty(db, &prior.triage, rev, reason).await?;
        Ok(())
    }
    pub(super) async fn apply_membership_change(
        &mut self,
        db: &mut PgConnection,
        task: &Value,
        task_id: &str,
        interval: Option<&Interval>,
        change: MembershipChange<'_>,
    ) -> Result<Option<String>, Error> {
        match change {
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
                if let Some(interval) = interval {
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

fn validate_change<'a>(change: &'a Value, tasks: &mut std::collections::BTreeSet<&'a str>) -> Result<(), Fault> {
    if change.get("expected_task_revision").is_none() {
        return Err(Fault::Rule(
            "REVISION_REQUIRED",
            json!({
                "field": "expected_task_revision",
                "next_step": "Read each task's current revision and pass expected_task_revision."
            }),
        ));
    }
    if !tasks.insert(id(&change["task_id"])?) {
        return Err(Fault::code("INVALID_INPUT"));
    }
    Ok(())
}

/// Add a newly created ticket to a Triage under the `group_membership` add guards.
pub async fn add_new_task(
    db: &mut PgConnection,
    project: &str,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
    triage_arg: &Value,
    task_id: &str,
) -> Result<Value, Fault> {
    let triage = id(triage_arg)?;
    let task = tickets::raw(db, project, task_id).await?;
    let mut write = TriageWrite {
        project,
        actor,
        events: Vec::new(),
    };
    write.member_destination(db, triage, &task).await?;
    write.join(db, task_id, triage, "explicit_add", None).await?;
    events.extend(write.events);
    let group = projection::group(db, project, triage).await?;
    let task_key = task["key"].as_str().ok_or(Error::Conflict)?;
    let triage_key = group["key"].as_str().ok_or(Error::Conflict)?;
    let triage_name = group["name"].as_str().ok_or(Error::Conflict)?;
    Ok(json!({
        "state": "member",
        "triage_id": triage,
        "triage_key": triage_key,
        "triage_name": triage_name,
        "text": format!("{task_key} is in {triage_key} \"{triage_name}\".")
    }))
}
