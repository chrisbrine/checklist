use super::*;

impl CompatibilityWrite {
    pub(super) async fn acknowledge_policy(
        &self,
        db: &mut PgConnection,
        events: &mut Vec<checklist_store_events::EventDraft>,
    ) -> Result<Value, Fault> {
        let args = &self.args;
        let project = &self.project;
        let reason = projects::string(&args["reason"], 2000, false)?;
        let (task, attempt) = self.acknowledgment_target(db).await?;
        let current = checklist_store_tickets::raw(db, project, &task).await?;
        let revision = current["revision"].as_i64().ok_or(Error::Conflict)?;
        if self.actor.proof.is_some() {
            projects::revision(args, revision)?;
            if !current["active_attempt_id"].is_null() {
                return Err(Fault::code("CLAIM_CONFLICT"));
            }
        }
        let version = current["pending_policy_revision"]
            .as_i64()
            .or(attempt.as_ref().map(|(_, version, _)| *version))
            .ok_or_else(|| Fault::code("INVALID_TRANSITION"))?;
        let policy = current
            .get("pending_policy_snapshot")
            .or(attempt.as_ref().map(|(_, _, policy)| policy))
            .filter(|policy| policy.is_object())
            .ok_or(Error::Conflict)?;
        let manifest = current["current_manifest_id"].as_str();
        self.require_manifest_policy(db, &task, manifest, policy)
            .await?;
        sqlx::query(
            "UPDATE checklist.tickets SET revision=revision+1,updated_at=statement_timestamp(),
               details=(details-'pending_policy_revision'-'pending_policy_snapshot')||$3::jsonb
             WHERE project_id=$1 AND id=$2",
        )
        .bind(project)
        .bind(&task)
        .bind(
            json!({"completion_policy_revision":version,"completion_policy_snapshot":policy,
            "completion_policy_manifest_id":manifest}),
        )
        .execute(&mut *db)
        .await?;
        events.push(self.actor.event(
            project,
            (&task, "ticket"),
            "policy_acknowledged",
            revision + 1,
            json!({"policy_revision":version,"reason":reason}),
        ));
        self.acknowledgment_result(db, &task, attempt).await
    }

    async fn acknowledgment_target(
        &self,
        db: &mut PgConnection,
    ) -> Result<(String, Option<(&str, i64, Value)>), Fault> {
        let args = &self.args;
        if self.actor.proof.is_none() {
            self.acknowledgment_attempt(db).await
        } else {
            if args.get("attempt_id").is_some() || args.get("claim_token").is_some() {
                return Err(Fault::code("FORBIDDEN"));
            }
            Ok((projects::id(&args["task_id"])?.to_owned(), None))
        }
    }
    async fn acknowledgment_attempt(
        &self,
        db: &mut PgConnection,
    ) -> Result<(String, Option<(&str, i64, Value)>), Fault> {
        let args = &self.args;
        let project = &self.project;
        let attempt_id = projects::id(&args["attempt_id"])?;
        let token = args["claim_token"]
            .as_str()
            .filter(|s| s.len() == 64)
            .ok_or_else(|| Fault::code("STALE_CLAIM"))?;
        let pending = self.load_pending_attempt(db, attempt_id).await?;
        let version = pending.version(token, self.role, args)?;
        pending
            .require_checkpoint(db, project, attempt_id, &self.actor.principal)
            .await?;
        sqlx::query(
                "UPDATE checklist.attempts SET revision=revision+1,policy_revision=$3,details=
                   (details-'pending_policy_snapshot'-'pending_policy_revision'
                    -'pending_policy_checkpoint_revision'-'pending_policy_checkpoint_id'-'pending_policy_checkpoint') ||
                   jsonb_build_object('policy_snapshot',$4::jsonb,'policy_acknowledged_at',statement_timestamp())
                 WHERE project_id=$1 AND id=$2",
            ).bind(project).bind(attempt_id).bind(version).bind(&pending.details["pending_policy_snapshot"])
             .execute(&mut *db).await?;
        Ok((
            pending.task,
            Some((
                attempt_id,
                version,
                pending.details["pending_policy_snapshot"].clone(),
            )),
        ))
    }
    async fn load_pending_attempt(
        &self,
        db: &mut PgConnection,
        attempt_id: &str,
    ) -> Result<PendingAttempt, Fault> {
        let project = &self.project;
        let row: Option<(String, String, i64, Value, Vec<u8>)> = sqlx::query_as(
                "SELECT a.task_id::text,a.phase,a.revision::bigint,a.details,a.token_verifier::bytea
                 FROM checklist.attempts a JOIN checklist.identity_broker_sessions b ON b.session_id=a.session_id
                 WHERE a.project_id=$1 AND a.id=$2 AND a.session_id=$3 AND a.principal=$4
                   AND a.authorization_generation=$5 AND a.state='active' AND a.token_verifier IS NOT NULL
                   AND a.authority_incarnation=$6 AND a.authority_epoch=$7
                   AND a.details->>'workspace_id'=b.workspace_id
                   AND a.details->>'workspace_revision'=b.workspace_revision::text
                   AND a.details->>'installation'=b.attestation->>'native_installation'
                   AND a.details->>'execution_domain'=b.attestation->>'binding_scope'
                 FOR UPDATE OF a",
            ).bind(project).bind(attempt_id).bind(&self.actor.issuer).bind(&self.actor.principal)
             .bind(self.actor.generation).bind(self.store.incarnation).bind(self.epoch)
             .fetch_optional(&mut *db).await?;
        let (task, phase, revision, details, verifier) =
            row.ok_or_else(|| Fault::code("STALE_CLAIM"))?;
        Ok(PendingAttempt {
            task,
            phase,
            revision,
            details,
            verifier,
        })
    }
    async fn require_manifest_policy(
        &self,
        db: &mut PgConnection,
        task: &str,
        manifest: Option<&str>,
        policy: &Value,
    ) -> Result<(), Fault> {
        let project = &self.project;
        if let Some(manifest) = manifest {
            let snapshot = sqlx::query_scalar::<_, Option<Value>>(
                "SELECT details->'policy_snapshot' FROM checklist.manifests
                   WHERE project_id=$1 AND task_id=$2 AND id=$3",
            )
            .bind(project)
            .bind(task)
            .bind(manifest)
            .fetch_one(&mut *db)
            .await?;
            if snapshot.as_ref() != Some(policy) {
                return Err(Fault::Rule(
                    "POLICY_DENIED",
                    json!({
                        "reason":"submitted_round_requires_reconciliation"
                    }),
                ));
            }
        }
        Ok(())
    }
    async fn acknowledgment_result(
        &self,
        db: &mut PgConnection,
        task: &str,
        attempt: Option<(&str, i64, Value)>,
    ) -> Result<Value, Fault> {
        let project = &self.project;
        let mut result = json!({"task":checklist_store_tickets::get(db, project, task).await?});
        if let Some((attempt, _, _)) = attempt {
            result["attempt"] = sqlx::query_scalar(
                "SELECT jsonb_build_object('id',id,'task_id',task_id,'project_id',project_id,
                    'revision',revision,'state',state,'phase',phase,'policy_revision',policy_revision)
                 FROM checklist.attempts WHERE project_id=$1 AND id=$2",
            ).bind(project).bind(attempt).fetch_one(db).await?;
        }
        Ok(result)
    }
}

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
        let version = self.details["pending_policy_revision"]
            .as_i64()
            .ok_or_else(|| Fault::code("INVALID_TRANSITION"))?;
        Ok(version)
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
