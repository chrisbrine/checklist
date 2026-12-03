use super::*;

pub(super) struct Input<'a> {
    pub(super) action: &'a str,
    pub(super) owner: bool,
    pub(super) acquiring: bool,
    pub(super) provider: Option<String>,
    pub(super) progress: Option<&'a str>,
    pub(super) selected: Option<&'a str>,
    pub(super) reason: Option<&'a str>,
}
pub(super) struct Activation<'a> {
    pub(super) triage: &'a str,
    pub(super) previous: Option<&'a Current>,
    pub(super) prior_id: &'a Option<String>,
    pub(super) display: Option<String>,
}
impl TriageWrite<'_> {
    pub(super) async fn orchestration_input<'a>(
        &self,
        db: &mut PgConnection,
        args: &'a Value,
        project: &Value,
    ) -> Result<Input<'a>, Fault> {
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
            Some(self.orchestration_provider(db, project).await?)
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
        Ok(Input {
            action,
            owner,
            acquiring,
            provider,
            progress,
            selected,
            reason,
        })
    }
    async fn orchestration_provider(
        &self,
        db: &mut PgConnection,
        project: &Value,
    ) -> Result<String, Fault> {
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
                .is_some_and(|providers| providers.iter().any(|value| value == provider.as_str()))
        {
            return Err(Fault::code("POLICY_DENIED"));
        }
        Ok(provider)
    }
    pub(super) async fn check_orchestration_target(
        &self,
        db: &mut PgConnection,
        args: &Value,
        selected: Option<&str>,
    ) -> Result<(), Fault> {
        if let Some(triage) = selected {
            let group = projection::group(db, self.project, triage).await?;
            revision(args, row_revision(&group)?)?;
            if group["archived"] == true {
                return Err(Fault::code("INVALID_TRANSITION"));
            }
        }
        Ok(())
    }
    pub(super) async fn check_orchestration_conflict(
        &self,
        db: &mut PgConnection,
        input: &Input<'_>,
    ) -> Result<(), Fault> {
        let acquiring = input.acquiring;
        let selected = input.selected;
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
        Ok(())
    }
    pub(super) async fn select_orchestration_triage(
        &mut self,
        db: &mut PgConnection,
        args: &Value,
        input: &Input<'_>,
    ) -> Result<String, Fault> {
        let selected = input.selected;
        let provider = &input.provider;
        Ok(if let Some(triage) = selected {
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
        })
    }
    pub(super) async fn prior_orchestration(
        &self,
        db: &mut PgConnection,
        triage: &str,
        action: &str,
        selected: Option<&str>,
        previous: Option<&Current>,
    ) -> Result<Option<String>, Fault> {
        Ok(
            if action == "start" && selected.is_some() && previous.is_none() {
                sqlx::query_scalar(
                    "SELECT id::text FROM checklist.triage_orchestrations
                 WHERE project_id=$1 AND triage_id=$2 AND ended_at IS NOT NULL
                 ORDER BY started_at DESC NULLS LAST,id DESC LIMIT 1",
                )
                .bind(self.project)
                .bind(triage)
                .fetch_optional(&mut *db)
                .await?
            } else {
                previous.map(|row| row.id.clone())
            },
        )
    }
    pub(super) async fn acquire_orchestration(
        &mut self,
        db: &mut PgConnection,
        input: &Input<'_>,
        target: Activation<'_>,
    ) -> Result<String, Fault> {
        let Activation {
            triage,
            previous,
            prior_id,
            display,
        } = target;
        let provider = &input.provider;
        let progress = input.progress;
        let next = new_id();
        let mut details = json!({
            "provider":provider,"principal":self.actor.principal,
            "actor_display":display,"binding_generation":self.actor.generation,
        });
        self.replace_orchestration(db, input, previous, &next, &mut details)
            .await?;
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
        .bind(triage)
        .bind(&self.actor.issuer)
        .bind(self.actor.generation)
        .bind(prior_id)
        .bind(details)
        .execute(&mut *db)
        .await?;
        Ok(next)
    }
    async fn replace_orchestration(
        &mut self,
        db: &mut PgConnection,
        input: &Input<'_>,
        previous: Option<&Current>,
        next: &str,
        details: &mut Value,
    ) -> Result<(), Fault> {
        match (input.action, previous) {
            ("start", None) => {}
            ("start", Some(_)) => return Err(Fault::code("CLAIM_CONFLICT")),
            ("takeover", Some(previous)) if previous.session != self.actor.issuer => {
                self.update_orchestration(
                    db,
                    previous,
                    "taken_over",
                    json!({"takeover_reason":input.reason,"taken_over_by_orchestration_id":next,
                                   "taken_over_by_session_id":self.actor.issuer}),
                )
                .await?;
                details["takeover_from_orchestration_id"] = json!(previous.id);
                details["takeover_reason"] = json!(input.reason);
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
                    json!({"resume_reason":input.reason,"resumed_by_orchestration_id":next,
                                   "resumed_by_authorization_generation":self.actor.generation}),
                )
                .await?;
                details["resumed_from_orchestration_id"] = json!(previous.id);
                details["resume_reason"] = json!(input.reason);
                if let Some(progress) = previous.details.get("progress") {
                    details["progress"] = progress.clone();
                }
            }
            _ => return Err(Fault::code("FORBIDDEN")),
        }
        Ok(())
    }
    pub(super) async fn progress_orchestration(
        &mut self,
        db: &mut PgConnection,
        args: &Value,
        input: &Input<'_>,
        previous: Option<&Current>,
    ) -> Result<String, Fault> {
        let action = input.action;
        let owner = input.owner;
        let progress = input.progress;
        let reason = input.reason;
        let previous = previous.ok_or_else(|| Fault::code("INVALID_TRANSITION"))?;
        let mut details = json!({});
        if !owner && !previous.held_by(self.actor) {
            if action != "finish" || !previous.verified_rebind(self.actor) {
                return Err(Fault::code("FORBIDDEN"));
            }
            details["recovery_finish_reason"] = json!(string(&args["reason"], 4000, false)?);
            details["finished_by_authorization_generation"] = json!(self.actor.generation);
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
        Ok(previous.id.clone())
    }
}
