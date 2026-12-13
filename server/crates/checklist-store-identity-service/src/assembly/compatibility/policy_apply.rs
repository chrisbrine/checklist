use super::*;

impl CompatibilityWrite {
    pub(super) async fn apply_policy(
        &self,
        db: &mut PgConnection,
        current: &Value,
        events: &mut Vec<EventDraft>,
    ) -> Result<Value, Fault> {
        Self::apply_project_policy(db, &self.project, current, &self.args, &self.actor, events)
            .await?;
        Ok(projects::project(db, &self.project).await?)
    }

    /// Apply the checked policy inside an existing project work transaction.
    pub async fn apply_project_policy(
        db: &mut PgConnection,
        project: &str,
        current: &Value,
        args: &Value,
        actor: &Actor,
        events: &mut Vec<EventDraft>,
    ) -> Result<(), Fault> {
        ProjectPolicy {
            project,
            args,
            actor,
        }
        .apply(db, current, events)
        .await
    }
}

struct ProjectPolicy<'a> {
    project: &'a str,
    args: &'a Value,
    actor: &'a Actor,
}

impl ProjectPolicy<'_> {
    async fn apply(
        &self,
        db: &mut PgConnection,
        current: &Value,
        events: &mut Vec<EventDraft>,
    ) -> Result<(), Fault> {
        let revision = current["revision"].as_i64().ok_or(Error::Conflict)?;
        projects::revision(self.args, revision)?;
        if self.actor.proof.is_none() && current["policy"]["agent_rule_changes"] != "allowed" {
            return Err(Fault::code("HUMAN_CHANNEL_REQUIRED"));
        }
        let reason = if self.actor.proof.is_none() || self.args.get("reason").is_some() {
            Some(projects::string(&self.args["reason"], 2000, false)?)
        } else {
            None
        };
        let project = self.project;
        let (preview, proposal) = self.policy_proposal_preview(db, current).await?;
        let checkpoint_active = preview["mode"] == "checkpoint_active";
        let active = self.reconciliation_active(&preview)?;
        let old_version = current["policy_revision"].as_i64().ok_or(Error::Conflict)?;
        let version = old_version + 1;
        let policy = &preview["policy"];
        self.persist_policy(db, current, &preview, proposal, (old_version, version))
            .await?;
        self.checkpoint_rounds(db, active, policy, checkpoint_active, version)
            .await?;
        self.checkpoint_tasks(db, &preview, version).await?;
        events.push(self.actor.event(
            project,
            (project, "project"),
            "policy_updated",
            revision + 1,
            json!({"mode":preview["mode"],"policy_revision":version,"reason":reason,
                "origin":self.actor.origin(),"external_processes_stopped":false}),
        ));
        Ok(())
    }

    async fn policy_proposal_preview<'a>(
        &'a self,
        db: &mut PgConnection,
        current: &Value,
    ) -> Result<(Value, Option<&'a str>), Fault> {
        let project = self.project;
        let proposal = self.args.get("proposal_id").map(projects::id).transpose()?;
        let proposal_args;
        let args = if let Some(proposal) = proposal {
            if self.args.get("policy").is_some() || self.args.get("mode").is_some() {
                return Err(Fault::code("INVALID_INPUT"));
            }
            proposal_args = sqlx::query_scalar::<_, Value>(
                "SELECT details FROM checklist.workflow_records WHERE id=$1 AND project_id=$2
                    AND family='policy_proposal' AND state='proposed' FOR UPDATE",
            )
            .bind(proposal)
            .bind(project)
            .fetch_optional(&mut *db)
            .await?
            .ok_or_else(|| Fault::code("POLICY_CHANGED"))?;
            if proposal_args["digest"].as_str().is_none()
                || self.args["digest"] != proposal_args["digest"]
            {
                return Err(Fault::code("POLICY_CHANGED"));
            }
            &proposal_args
        } else {
            self.args
        };
        let preview = preview_policy(db, project, current, args).await?;
        if proposal.is_some() && preview["digest"] != args["digest"] {
            return Err(Fault::code("REVISION_CONFLICT"));
        }
        Ok((preview, proposal))
    }

    fn reconciliation_active<'a>(&self, preview: &'a Value) -> Result<&'a [Value], Fault> {
        let checkpoint_active = preview["mode"] == "checkpoint_active";
        let active = preview["active_rounds"].as_array().ok_or(Error::Conflict)?;
        if checkpoint_active
            && preview["submitted_rounds"]
                .as_array()
                .is_some_and(|rounds| !rounds.is_empty())
        {
            // The manifest is an immutable review target. Reconciliation must
            // update its completion rules through the review transaction.
            return Err(Fault::Rule(
                "POLICY_DENIED",
                json!({
                    "reason":"submitted_round_requires_reconciliation"
                }),
            ));
        }
        if checkpoint_active
            && self.actor.proof.is_none()
            && active
                .iter()
                .any(|round| round["session_id"] == self.actor.issuer)
        {
            return Err(Fault::code("POLICY_DENIED"));
        }
        Ok(active.as_slice())
    }

    async fn persist_policy(
        &self,
        db: &mut PgConnection,
        current: &Value,
        preview: &Value,
        proposal: Option<&str>,
        versions: (i64, i64),
    ) -> Result<(), Fault> {
        let project = self.project;
        let (old_version, version) = versions;
        let policy = &preview["policy"];
        for (revision, policy) in [(old_version, &current["policy"]), (version, policy)] {
            let saved = sqlx::query(
                "INSERT INTO checklist.project_revisions
                   (project_id,id,family,revision,version,created_at,details)
                 VALUES($1,$2,'policy_revision',1,$3,statement_timestamp(),$4)
                 ON CONFLICT(project_id,family,version) DO NOTHING",
            )
            .bind(project)
            .bind(projects::new_id())
            .bind(revision)
            .bind(json!({"policy":policy}))
            .execute(&mut *db)
            .await?;
            if revision == version && saved.rows_affected() != 1 {
                return Err(Error::Conflict.into());
            }
        }
        sqlx::query(
            "UPDATE checklist.projects SET revision=revision+1,settings_revision=settings_revision+1,policy_revision=$2,
               updated_at=statement_timestamp(),details=details || $3::jsonb WHERE id=$1",
        )
        .bind(project)
        .bind(version)
        .bind(json!({"policy":policy,"policy_apply_mode":preview["mode"]}))
        .execute(&mut *db)
        .await?;
        if let Some(proposal) = proposal {
            sqlx::query(
                "UPDATE checklist.workflow_records SET revision=revision+1,state='applied',
                   details=details||'{\"state\":\"applied\",\"revision\":2}'::jsonb WHERE id=$1",
            )
            .bind(proposal)
            .execute(&mut *db)
            .await?;
        }
        Ok(())
    }

    async fn checkpoint_rounds(
        &self,
        db: &mut PgConnection,
        active: &[Value],
        policy: &Value,
        checkpoint_active: bool,
        version: i64,
    ) -> Result<(), Fault> {
        let project = self.project;
        for round in active {
            let revoked = round["authority_revoked"] == true;
            if checkpoint_active || revoked {
                let patch = round_policy_patch(round, policy, checkpoint_active, version, revoked)?;
                sqlx::query(
                    "UPDATE checklist.attempts SET revision=revision+1,details=details || $3::jsonb ||
                       CASE WHEN $4 THEN jsonb_build_object('pending_policy_checkpoint',details->'last_checkpoint')
                            ELSE '{}'::jsonb END
                     WHERE project_id=$1 AND id=$2 AND state='active'",
                ).bind(project).bind(projects::id(&round["attempt_id"])?)
                 .bind(patch).bind(checkpoint_active).execute(&mut *db).await?;
            }
        }
        Ok(())
    }

    async fn checkpoint_tasks(
        &self,
        db: &mut PgConnection,
        preview: &Value,
        version: i64,
    ) -> Result<(), Fault> {
        let project = self.project;
        let policy = &preview["policy"];
        let checkpoint_active = preview["mode"] == "checkpoint_active";
        if !checkpoint_active {
            return Ok(());
        }
        for task in preview["affected_tasks"]
            .as_array()
            .ok_or(Error::Conflict)?
        {
            if task["active"] == true || task["current_manifest_id"].is_string() {
                sqlx::query(
                        "UPDATE checklist.tickets SET revision=revision+1,updated_at=statement_timestamp(),
                           details=details || $3::jsonb WHERE project_id=$1 AND id=$2",
                    ).bind(project).bind(projects::id(&task["task_id"])?)
                     .bind(pending_task_policy(task, policy, version))
                     .execute(&mut *db).await?;
            }
        }
        Ok(())
    }
}

fn round_policy_patch(
    round: &Value,
    policy: &Value,
    checkpoint_active: bool,
    version: i64,
    revoked: bool,
) -> Result<Value, Fault> {
    let mut patch = json!({});
    if revoked {
        patch["policy_authority_revoked"] = json!(true);
    }
    if checkpoint_active {
        patch["pending_policy_snapshot"] =
            projects::effective_policy(policy, round["task_kind"].as_str().unwrap_or("work"));
        patch["pending_policy_revision"] = json!(version);
        patch["pending_policy_checkpoint_revision"] =
            json!(round["revision"].as_i64().ok_or(Error::Conflict)? + 1);
    }
    Ok(patch)
}

fn pending_task_policy(task: &Value, policy: &Value, version: i64) -> Value {
    json!({"pending_policy_revision":version,
        "pending_policy_snapshot":projects::effective_policy(policy, task["kind"].as_str().unwrap_or("work"))})
}
