use super::*;

impl TriageWrite<'_> {
    pub(super) async fn remove_member(
        &mut self,
        db: &mut PgConnection,
        triage: &str,
        task_id: &str,
        task: &Value,
        prior: Option<&Interval>,
    ) -> Result<bool, Fault> {
        let group = projection::group(db, self.project, triage).await?;
        self.require_orchestrator_or_owner(db, triage, &group)
            .await?;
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
        restore_archived: bool,
    ) -> Result<Option<orchestration::Current>, Fault> {
        let group = projection::group(db, self.project, triage).await?;
        if (group["archived"] == true && !restore_archived)
            || task["trashed"] == true
            || terminal_reason(task).is_some()
        {
            return Err(Fault::code("INVALID_TRANSITION"));
        }
        self.require_orchestrator_or_owner(db, triage, &group).await
    }
    async fn require_orchestrator_or_owner(
        &self,
        db: &mut PgConnection,
        triage: &str,
        group: &Value,
    ) -> Result<Option<orchestration::Current>, Fault> {
        let coordinator = orchestration::current(db, self.project, triage).await?;
        let owner = self.actor.proof.is_some();
        if let Some(coordinator) = &coordinator
            && !owner
            && !coordinator.held_by(self.actor)
        {
            return Err(coordinator.membership_refusal(self.actor, row_revision(group)?));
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
                self.apply_move(
                    db,
                    (task, task_id, interval),
                    (target, exit_reason, join_reason, return_triage),
                )
                .await
            }
        }
    }

    async fn apply_move(
        &mut self,
        db: &mut PgConnection,
        (task, task_id, interval): (&Value, &str, Option<&Interval>),
        (target, exit_reason, join_reason, return_triage): (Option<&str>, &str, &str, Option<&str>),
    ) -> Result<Option<String>, Error> {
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

/// Add a newly created ticket to a Triage under the `group_membership` add guards.
pub async fn add_new_task(
    db: &mut PgConnection,
    project: &str,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
    (triage_arg, expected_revision): (&Value, Option<i64>),
    task_id: &str,
) -> Result<Value, Fault> {
    let triage = id(triage_arg)?;
    check_expected_triage_revision(db, project, triage, expected_revision).await?;
    let task = tickets::raw(db, project, task_id).await?;
    let mut write = TriageWrite { project, actor, events: Vec::new() };
    write.member_destination(db, triage, &task, false).await?;
    write.join(db, task_id, triage, "explicit_add", None).await?;
    events.extend(write.events);
    let group = projection::group(db, project, triage).await?;
    format_new_membership(triage, &task, &group)
}

async fn check_expected_triage_revision(
    db: &mut PgConnection,
    project: &str,
    triage: &str,
    expected_revision: Option<i64>,
) -> Result<(), Fault> {
    let before = projection::group(db, project, triage).await?;
    let current_revision = row_revision(&before)?;
    if let Some(expected) = expected_revision
        && expected != current_revision
    {
        return Err(Fault::Rule(
            "REVISION_CONFLICT",
            json!({"field": "expected_triage_revision", "triage_id": triage, "current_revision": current_revision}),
        ));
    }
    Ok(())
}

fn format_new_membership(triage: &str, task: &Value, group: &Value) -> Result<Value, Fault> {
    let task_key = task["key"].as_str().ok_or(Error::Conflict)?;
    let triage_key = group["key"].as_str().ok_or(Error::Conflict)?;
    let triage_name = group["name"].as_str().ok_or(Error::Conflict)?;
    let triage_revision = row_revision(group)?;
    Ok(json!({
        "state": "member",
        "triage_id": triage,
        "triage_key": triage_key,
        "triage_name": triage_name,
        "triage_revision": triage_revision,
        "text": format!("{task_key} is in {triage_key} \"{triage_name}\".")
    }))
}
