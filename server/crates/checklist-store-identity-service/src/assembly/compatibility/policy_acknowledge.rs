use super::*;

impl CompatibilityWrite {
    pub(super) async fn acknowledge_policy(
        &self,
        db: &mut PgConnection,
        events: &mut Vec<EventDraft>,
    ) -> Result<Value, Fault> {
        let args = &self.args;
        let reason = projects::string(&args["reason"], 2000, false)?;
        let attempt = self.acknowledgment_attempt(db).await?;
        let task = match &attempt {
            Some(attempt) => attempt.pending.task.as_str(),
            None => projects::id(&args["task_id"])?,
        };
        let current = checklist_store_tickets::raw(db, &self.project, task).await?;
        let revision = current["revision"].as_i64().ok_or(Error::Conflict)?;
        if self.actor.proof.is_some() {
            self.require_owner_observation(&current, revision, attempt.as_ref())?;
        }
        let (version, policy) = pending_policy(&current, attempt.as_ref())?;
        if args
            .get("policy_revision")
            .is_some_and(|target| target.as_i64() != Some(version))
        {
            return Err(policy_changed(version));
        }
        let manifest = current["current_manifest_id"].as_str();
        self.require_manifest_policy(db, task, manifest, policy)
            .await?;
        if let Some(attempt) = &attempt {
            attempt
                .pending
                .require_checkpoint(db, &self.project, attempt.id, &self.actor.principal)
                .await?;
            attempt.save(db, &self.project, policy).await?;
        }
        let completion = json!({"completion_policy_revision":version,"completion_policy_snapshot":policy,
            "completion_policy_manifest_id":manifest});
        self.save_ticket(db, task, revision, completion).await?;
        let attempt = attempt.as_ref().map(|attempt| attempt.id);
        let mut event = json!({"policy_revision":version,"reason":reason});
        if let Some(attempt) = attempt {
            event["attempt_id"] = json!(attempt);
        }
        events.push(self.actor.event(
            &self.project,
            (task, "ticket"),
            "policy_acknowledged",
            revision + 1,
            event,
        ));
        self.acknowledgment_result(db, task, attempt).await
    }

    fn require_owner_observation(
        &self,
        current: &Value,
        revision: i64,
        attempt: Option<&FencedAttempt<'_>>,
    ) -> Result<(), Fault> {
        let args = &self.args;
        projects::revision(args, revision)?;
        let observed_attempt = attempt.map(|attempt| attempt.id);
        if current["active_attempt_id"].as_str() != observed_attempt {
            let code = observed_attempt.map_or("CLAIM_CONFLICT", |_| "STALE_CLAIM");
            return Err(Fault::code(code));
        }
        let Some(attempt) = attempt else {
            return Ok(());
        };
        if projects::id(&args["task_id"])? != attempt.pending.task {
            return Err(Fault::code("STALE_CLAIM"));
        }
        require_positive_revision(&args["policy_revision"], "policy_revision")?;
        if require_positive_revision(&args["expected_attempt_revision"], "expected_attempt_revision")?
            != attempt.pending.revision
        {
            return Err(Fault::Rule(
                "REVISION_CONFLICT",
                json!({"current_attempt_revision":attempt.pending.revision}),
            ));
        }
        Ok(())
    }

    async fn acknowledgment_attempt(
        &self,
        db: &mut PgConnection,
    ) -> Result<Option<FencedAttempt<'_>>, Fault> {
        let args = &self.args;
        let is_owner = self.actor.proof.is_some();
        let inactive_owner = is_owner && args.get("attempt_id").is_none();
        if inactive_owner
            && (args.get("claim_token").is_some()
                || args.get("expected_attempt_revision").is_some())
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
        if inactive_owner {
            return Ok(None);
        }
        let id = projects::id(&args["attempt_id"])?;
        let token = args["claim_token"]
            .as_str()
            .filter(|s| s.len() == 64)
            .ok_or_else(|| Fault::code("STALE_CLAIM"))?;
        let pending = self.load_pending_attempt(db, id, is_owner).await?;
        let version = pending.version(token, self.role, args)?;
        Ok(Some(FencedAttempt {
            id,
            version,
            pending,
        }))
    }

    async fn load_pending_attempt(
        &self,
        db: &mut PgConnection,
        id: &str,
        is_owner: bool,
    ) -> Result<PendingAttempt, Fault> {
        let sql = if is_owner {
            include_str!("policy_owner_attempt.sql")
        } else {
            include_str!("policy_worker_attempt.sql")
        };
        let query = sqlx::query_as(sql)
            .bind(&self.project)
            .bind(id)
            .bind(&self.actor.principal)
            .bind(self.store.incarnation);
        let query = if is_owner {
            query
        } else {
            query
                .bind(self.epoch)
                .bind(&self.actor.issuer)
                .bind(self.actor.generation)
        };
        query
            .fetch_optional(db)
            .await?
            .ok_or_else(|| Fault::code("STALE_CLAIM"))
    }

    async fn save_ticket(
        &self,
        db: &mut PgConnection,
        task: &str,
        revision: i64,
        completion: Value,
    ) -> Result<(), Fault> {
        let updated = sqlx::query(
            "UPDATE checklist.tickets SET revision=revision+1,updated_at=statement_timestamp(),
               details=(details-'pending_policy_revision'-'pending_policy_snapshot')||$3::jsonb
             WHERE project_id=$1 AND id=$2 AND revision=$4",
        )
        .bind(&self.project)
        .bind(task)
        .bind(completion)
        .bind(revision)
        .execute(db)
        .await?
        .rows_affected();
        if updated != 1 {
            return Err(Error::Conflict.into());
        }
        Ok(())
    }

    async fn require_manifest_policy(
        &self,
        db: &mut PgConnection,
        task: &str,
        manifest: Option<&str>,
        policy: &Value,
    ) -> Result<(), Fault> {
        let Some(manifest) = manifest else {
            return Ok(());
        };
        let snapshot = sqlx::query_scalar::<_, Option<Value>>(
            "SELECT details->'policy_snapshot' FROM checklist.manifests
               WHERE project_id=$1 AND task_id=$2 AND id=$3",
        )
        .bind(&self.project)
        .bind(task)
        .bind(manifest)
        .fetch_one(&mut *db)
        .await?;
        if snapshot.as_ref() != Some(policy) {
            return Err(Fault::Rule(
                "POLICY_DENIED",
                json!({"reason":"submitted_round_requires_reconciliation"}),
            ));
        }
        Ok(())
    }

    async fn acknowledgment_result(
        &self,
        db: &mut PgConnection,
        task: &str,
        attempt: Option<&str>,
    ) -> Result<Value, Fault> {
        let project = &self.project;
        let mut result = json!({"task":checklist_store_tickets::get(db, project, task).await?});
        if let Some(attempt) = attempt {
            result["attempt"] = sqlx::query_scalar(
                "SELECT jsonb_build_object('id',id,'task_id',task_id,'project_id',project_id,
                    'revision',revision,'state',state,'phase',phase,'policy_revision',policy_revision)
                 FROM checklist.attempts WHERE project_id=$1 AND id=$2",
            ).bind(project).bind(attempt).fetch_one(db).await?;
        }
        Ok(result)
    }
}

fn require_positive_revision(value: &Value, field: &'static str) -> Result<i64, Fault> {
    let hint = "Read the current attempt or policy revision and pass it in the request.";
    value.as_i64().filter(|r| *r > 0).ok_or_else(|| projects::revision_required(field, hint))
}

fn policy_changed(version: i64) -> Fault {
    Fault::Rule("POLICY_CHANGED", json!({"pending_policy_revision":version}))
}

fn pending_policy<'a>(
    ticket: &'a Value,
    attempt: Option<&'a FencedAttempt<'_>>,
) -> Result<(i64, &'a Value), Fault> {
    let ticket_revision = ticket["pending_policy_revision"].as_i64();
    let ticket_policy = ticket.get("pending_policy_snapshot");
    let (version, policy) = match attempt {
        Some(attempt) => {
            let policy = &attempt.pending.details["pending_policy_snapshot"];
            if ticket_revision.is_some_and(|revision| revision != attempt.version)
                || ticket_policy.is_some_and(|snapshot| snapshot != policy)
            {
                return Err(policy_changed(ticket_revision.unwrap_or(attempt.version)));
            }
            (Some(attempt.version), Some(policy))
        }
        None => (ticket_revision, ticket_policy),
    };
    Ok((
        version.ok_or_else(|| Fault::code("INVALID_TRANSITION"))?,
        policy
            .filter(|policy| policy.is_object())
            .ok_or(Error::Conflict)?,
    ))
}

struct FencedAttempt<'a> {
    id: &'a str,
    version: i64,
    pending: PendingAttempt,
}

impl FencedAttempt<'_> {
    async fn save(
        &self,
        db: &mut PgConnection,
        project: &str,
        policy: &Value,
    ) -> Result<(), Fault> {
        let updated = sqlx::query(
            "UPDATE checklist.attempts SET revision=revision+1,policy_revision=$3,details=
               (details-'pending_policy_snapshot'-'pending_policy_revision'
                -'pending_policy_checkpoint_revision'-'pending_policy_checkpoint_id'-'pending_policy_checkpoint') ||
               jsonb_build_object('policy_snapshot',$4::jsonb,'policy_acknowledged_at',statement_timestamp())
             WHERE project_id=$1 AND id=$2 AND revision=$5 AND state='active'",
        )
        .bind(project).bind(self.id).bind(self.version).bind(policy).bind(self.pending.revision)
        .execute(db).await?.rows_affected();
        if updated != 1 {
            return Err(Error::Conflict.into());
        }
        Ok(())
    }
}

#[derive(sqlx::FromRow)]
struct PendingAttempt {
    task: String,
    phase: String,
    revision: i64,
    details: Value,
    verifier: Vec<u8>,
}
impl PendingAttempt {
    fn version(&self, token: &str, role: &str, args: &Value) -> Result<i64, Fault> {
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, token.as_bytes());
        if ring::hmac::verify(&key, b"checklist.work.claim.v1", &self.verifier).is_err() {
            return Err(Fault::code("STALE_CLAIM"));
        }
        if self.phase != "review" && role == "reviewer"
            || self.details["policy_authority_revoked"] == true
        {
            return Err(Fault::code("POLICY_DENIED"));
        }
        if args.get("task_id").is_some_and(|id| id != &self.task) {
            return Err(Fault::code("STALE_CLAIM"));
        }
        self.details["pending_policy_revision"]
            .as_i64()
            .ok_or_else(|| Fault::code("INVALID_TRANSITION"))
    }

    async fn require_checkpoint(
        &self,
        db: &mut PgConnection,
        project: &str,
        attempt_id: &str,
        principal: &str,
    ) -> Result<(), Fault> {
        if self.details["pending_policy_checkpoint_revision"]
            .as_i64()
            .is_none_or(|before| self.revision <= before)
            || self.details["last_checkpoint"].is_null()
            || self.details["last_checkpoint"] == self.details["pending_policy_checkpoint"]
        {
            return Err(Fault::code("CHECKPOINT_REQUIRED"));
        }
        let checkpoint: Option<String> = sqlx::query_scalar(
            "SELECT id::text FROM checklist.workflow_records
                 WHERE project_id=$1 AND task_id=$2 AND parent_id=$3
                   AND family='checkpoint' AND actor=$4
                 ORDER BY created_at DESC,id DESC LIMIT 1",
        )
        .bind(project)
        .bind(&self.task)
        .bind(attempt_id)
        .bind(principal)
        .fetch_optional(&mut *db)
        .await?;
        if checkpoint
            .as_deref()
            .is_none_or(|id| self.details["pending_policy_checkpoint_id"] == id)
        {
            return Err(Fault::code("CHECKPOINT_REQUIRED"));
        }
        Ok(())
    }
}
