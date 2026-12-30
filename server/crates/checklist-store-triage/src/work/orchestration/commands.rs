use super::{native_binding::NativeBinding, *};

pub(super) struct Input<'a> {
    pub(super) action: &'a str,
    pub(super) owner: bool,
    pub(super) acquiring: bool,
    pub(super) native: Option<NativeBinding>,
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
fn invalid_field(field: &str, expected: &str) -> Fault {
    Fault::Rule("INVALID_INPUT", json!({"field": field, "expected": expected}))
}

fn required_orchestration_reason(args: &Value) -> Result<&str, Fault> {
    string(&args["reason"], 4000, false)
        .map_err(|_| invalid_field("reason", "non-empty string (required for takeover, resume, or owner finish)"))
}

fn parse_action(args: &Value) -> Result<&str, Fault> {
    args["action"].as_str()
        .filter(|a| matches!(*a, "start" | "checkpoint" | "finish" | "takeover" | "resume"))
        .ok_or_else(|| invalid_field("action", "one of start, checkpoint, finish, takeover, resume"))
}

impl TriageWrite<'_> {
    pub(super) async fn orchestration_input<'a>(
        &self, db: &mut PgConnection, args: &'a Value, project: &Value,
    ) -> Result<Input<'a>, Fault> {
        let action = parse_action(args)?;
        let owner = self.actor.proof.is_some();
        if owner && action != "finish" { return Err(Fault::code("ACTUAL_SESSION_REQUIRED")); }
        let acquiring = matches!(action, "start" | "takeover" | "resume");
        let native = if action == "finish" { None } else {
            Some(NativeBinding::read(db, self.project, self.actor, project, true).await?)
        };
        let progress = args.get("progress").map(|v| string(v, 4000, false)).transpose()?;
        let selected = if args.get("triage_id").is_some() || args.get("group_id").is_some() {
            Some(group_id(args)?)
        } else if action == "start" {
            None
        } else {
            return Err(invalid_field("triage_id", "Triage ID or key (required for checkpoint, finish, takeover, and resume)"));
        };
        let reason = if matches!(action, "takeover" | "resume") || owner {
            Some(required_orchestration_reason(args)?)
        } else {
            args.get("reason").map(|value| string(value, 4000, true)).transpose()?
        };
        Ok(Input { action, owner, acquiring, native, progress, selected, reason })
    }
    pub(super) async fn check_orchestration_target(&self, db: &mut PgConnection, args: &Value, selected: Option<&str>) -> Result<(), Fault> {
        let Some(triage) = selected else { return Ok(()) };
        let group = projection::group(db, self.project, triage).await?;
        revision(args, row_revision(&group)?)?;
        if group["archived"] == true { return Err(Fault::code("INVALID_TRANSITION")); }
        Ok(())
    }
    pub(super) async fn check_orchestration_conflict(
        &self,
        db: &mut PgConnection,
        input: &Input<'_>,
    ) -> Result<(), Fault> {
        if !input.acquiring {
            return Ok(());
        }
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
        if let Some(other) = existing.filter(|found| Some(found.as_str()) != input.selected) {
            return Err(Fault::Rule(
                "TRIAGE_ORCHESTRATOR_CONFLICT",
                json!({"triage_id":other}),
            ));
        }
        Ok(())
    }
    pub(super) async fn select_orchestration_triage(
        &mut self,
        db: &mut PgConnection,
        args: &Value,
        input: &Input<'_>,
    ) -> Result<String, Fault> {
        if let Some(triage) = input.selected {
            return Ok(triage.to_owned());
        }
        let native = input.native.as_ref().ok_or(Error::Conflict)?;
        let prefix = match native.provider.as_str() {
            "codex" => "Codex",
            "gemini" => "Gemini",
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
        self.create(db, name, json!({"purpose":""})).await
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
        let native = input.native.as_ref().ok_or(Error::Conflict)?;
        let progress = input.progress;
        let next = new_id();
        let mut details = json!({
            "provider":native.provider,"principal":self.actor.principal,
            "execution_domain_digest":native.domain_digest,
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
        let (previous, progress_field) = match (input.action, previous) {
            ("start", None) => return Ok(()),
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
                (previous, "takeover_context")
            }
            ("takeover", Some(_)) => {
                return Err(invalid_field(
                    "action",
                    "takeover targets another session's active orchestration; use checkpoint, resume, or finish for your own",
                ));
            }
            ("takeover", None) => return Err(Fault::code("INVALID_TRANSITION")),
            ("resume", Some(previous))
                if previous.verified_rebind(self.actor)
                    && input
                        .native
                        .as_ref()
                        .is_some_and(|native| native.matches(previous)) =>
            {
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
                (previous, "progress")
            }
            (_, previous) => return Err(Current::resume_refusal(previous, self.actor)),
        };
        if let Some(progress) = previous.details.get("progress") {
            details[progress_field] = progress.clone();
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
        let mut details = if action == "checkpoint" {
            self.checkpoint_attribution(args, input, previous)?
        } else {
            self.finish_attribution(args, owner, previous)?
        };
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
    fn checkpoint_attribution(
        &self,
        args: &Value,
        input: &Input<'_>,
        previous: &Current,
    ) -> Result<Value, Fault> {
        let native = input.native.as_ref().ok_or(Error::Conflict)?;
        if !native.matches(previous) {
            return Err(Fault::code("FORBIDDEN"));
        }
        if previous.held_by(self.actor) {
            return Ok(json!({"execution_domain_digest":native.domain_digest}));
        }
        if !previous.verified_rebind(self.actor) {
            return Err(Fault::code("FORBIDDEN"));
        }
        Err(Fault::Rule(
            "FORBIDDEN",
            json!({
                "reason":"The native conversation has a different authorization generation. Resume its Triage before checkpointing.",
                "resume_command":{"method":"triage_orchestrate","arguments":{
                    "project_id":self.project,"triage_id":previous.triage,
                    "expected_revision":args["expected_revision"],"action":"resume",
                    "reason":"Resume the same verified native conversation"
                }}
            }),
        ))
    }
    fn finish_attribution(
        &self,
        args: &Value,
        owner: bool,
        previous: &Current,
    ) -> Result<Value, Fault> {
        if owner || previous.held_by(self.actor) {
            return Ok(json!({}));
        }
        if !previous.verified_rebind(self.actor) {
            return Err(Fault::code("FORBIDDEN"));
        }
        let reason = string(&args["reason"], 4000, false).map_err(|_| {
            invalid_field(
                "reason",
                "non-empty string required to finish an orchestration from a changed authorization generation",
            )
        })?;
        Ok(json!({
            "recovery_finish_reason": reason,
            "finished_by_authorization_generation": self.actor.generation
        }))
    }
}
