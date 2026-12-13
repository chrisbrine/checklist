use super::*;

impl TriageWrite<'_> {
    pub async fn membership(
        &mut self,
        db: &mut PgConnection,
        args: &Value,
    ) -> Result<String, Fault> {
        self.membership_with_mode(db, args, false).await
    }

    /// Apply a ticket bulk operation. The caller owns the ticket revision and the Undo receipt.
    pub async fn bulk_membership(
        &mut self,
        db: &mut PgConnection,
        args: &Value,
        restore_archived: bool,
    ) -> Result<(), Fault> {
        self.membership_with_mode(db, args, restore_archived)
            .await?;
        Ok(())
    }

    async fn membership_with_mode(
        &mut self,
        db: &mut PgConnection,
        args: &Value,
        restore_archived: bool,
    ) -> Result<String, Fault> {
        let triage = group_id(args)?;
        let group = projection::group(db, self.project, triage).await?;
        revision(args, row_revision(&group)?)?;

        let removed = if let Some(changes) = args.get("changes") {
            self.change_members(db, triage, args, changes).await?
        } else {
            self.change_member(db, triage, args, restore_archived)
                .await?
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
        restore_archived: bool,
    ) -> Result<bool, Fault> {
        let task_id = id(&args["task_id"])?;
        let task = tickets::raw(db, self.project, task_id).await?;
        check_task(args, &task)?;
        let action = match args.get("action") {
            None => "add",
            Some(value) => value.as_str().ok_or_else(|| Fault::code("INVALID_INPUT"))?,
        };
        let prior = current(db, self.project, task_id).await?;
        if action != "remove" {
            let task_args = (triage, task_id, action);
            self.add_or_update(db, task_args, &task, prior.as_ref(), restore_archived)
                .await?;
            return Ok(false);
        }
        let at_destination = prior.as_ref().filter(|interval| interval.triage == triage);
        self.remove_member(db, triage, task_id, &task, at_destination)
            .await
    }

    async fn add_or_update(
        &mut self,
        db: &mut PgConnection,
        (triage, task_id, action): (&str, &str, &str),
        task: &Value,
        prior: Option<&Interval>,
        restore_archived: bool,
    ) -> Result<(), Fault> {
        if !matches!(action, "add" | "update" | "set_exit") {
            return Err(Fault::code("INVALID_INPUT"));
        }
        let coordinator = self
            .member_destination(db, triage, task, restore_archived)
            .await?;
        if let Some(prior) = prior.filter(|interval| interval.triage == triage) {
            return self.update_member(db, triage, task_id, prior).await;
        }
        if action != "add" {
            return Err(Fault::code("NOT_FOUND"));
        }
        if let Some(prior) = prior {
            self.move_prior(db, triage, task, prior, coordinator.is_some())
                .await?;
        }
        self.join(
            db,
            task_id,
            triage,
            "explicit_add",
            prior.and_then(|interval| interval.return_triage.as_deref()),
        )
        .await?;
        Ok(())
    }

    async fn change_members(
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
            removed |= self.change_member(db, triage, change, false).await?;
        }
        Ok(removed)
    }
}

fn check_task(args: &Value, task: &Value) -> Result<(), Fault> {
    if task["purged"] == true {
        return Err(Fault::code("NOT_FOUND"));
    }
    if let Some(expected) = args.get("expected_task_revision") {
        revision(&json!({"expected_revision":expected}), row_revision(task)?)?;
    }
    Ok(())
}

fn validate_change<'a>(
    change: &'a Value,
    tasks: &mut std::collections::BTreeSet<&'a str>,
) -> Result<(), Fault> {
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
