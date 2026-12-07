use super::*;
use sqlx::Acquire;

#[derive(Clone)]
pub(super) struct Execution {
    pub(super) prep: Arc<Preparation>,
    pub(super) subject: Arc<Subject>,
    pub(super) store: Arc<Store>,
    pub(super) key_version: i32,
    pub(super) command_id: String,
    pub(super) grant: i64,
    pub(super) transient: Arc<Mutex<Option<Value>>>,
}

impl Execution {
    pub(super) async fn apply(
        self,
        db: &mut PgConnection,
        owner: Option<VerifiedOwner>,
    ) -> Result<TransactionWork<CommandOutcome>, Error> {
        *self.transient.lock().map_err(|_| Error::Conflict)? = None;
        let prepared = self.prep.take()?;
        let result = match prepared {
            Ok(prepared) => self.apply_prepared(db, prepared, owner.as_ref()).await,
            Err(error) => Err(error),
        };
        let mut work = match result {
            Ok(work) => work,
            Err(ReadError::Rule(code, details)) => return Ok(refusal(code, details)),
            Err(ReadError::Auth(AuthError::Store(Error::InvalidInput))) => {
                return Ok(refusal("INVALID_INPUT", json!({})));
            }
            Err(ReadError::Auth(AuthError::Store(Error::NotFound))) => {
                return Ok(refusal("NOT_FOUND", json!({})));
            }
            Err(ReadError::Auth(error)) => return Err(error.into()),
        };
        let durable = if self.prep.method() == "batch_claim" {
            Some(batches::redact_claims(&work.outcome))
        } else if work.outcome.get("claim_token").is_some() {
            let mut redacted = work.outcome.clone();
            if let Some(object) = redacted.as_object_mut() {
                object.remove("claim_token");
            }
            Some(redacted)
        } else {
            None
        };
        if let Some(redacted) = durable {
            *self.transient.lock().map_err(|_| Error::Conflict)? =
                Some(std::mem::replace(&mut work.outcome, redacted));
        }
        Ok(TransactionWork {
            outcome: CommandOutcome::Complete(Terminal::Success(ReceiptBody::Inline(work.outcome))),
            events: work.events,
            wake_jobs: work.wake_jobs,
            protected_refcount: work.protected_refcount,
        })
    }

    async fn apply_prepared(
        &self,
        db: &mut PgConnection,
        prepared: Prepared,
        owner: Option<&VerifiedOwner>,
    ) -> Result<TransactionWork<Value>, ReadError> {
        match prepared {
            Prepared::Authority(prepared) => self.apply_authority(db, prepared, owner).await,
            Prepared::Review(prepared) => self.apply_review(db, prepared, owner).await,
            Prepared::Batch(prepared) => self.apply_batch(db, prepared, owner).await,
            Prepared::Triage(command, members) => {
                self.apply_triage(db, command, members, owner).await
            }
            Prepared::Epic(command) => self.apply_epic(db, command, owner).await,
            Prepared::Connection(_) => Err(Error::InvalidInput.into()),
        }
    }

    async fn apply_authority(
        &self,
        db: &mut PgConnection,
        prepared: authority::Prepared,
        owner: Option<&VerifiedOwner>,
    ) -> Result<TransactionWork<Value>, ReadError> {
        let project = self.prep.project();
        let method = self.prep.method();
        let args = self.prep.args();
        let subject = owner.map_or_else(|| agent_subject(&self.subject), authority::Subject::Owner);

        let review = args["phase"] == "review" && method == "work_claim";
        if review {
            review::validate_claim_target_with_archives(
                db,
                project,
                args,
                &subject,
                self.prep.archives(),
            )
            .await?;
        }
        let mut work = authority::apply(db, &prepared, method, args, subject, None).await?;
        self.pin_authority_review(db, owner, &work, review).await?;
        self.pickup_authority(db, owner, &mut work).await?;
        Ok(work)
    }

    async fn apply_review(
        &self,
        db: &mut PgConnection,
        prepared: review::Prepared,
        owner: Option<&VerifiedOwner>,
    ) -> Result<TransactionWork<Value>, ReadError> {
        let method = self.prep.method();
        let args = self.prep.args();
        let subject = owner.map_or_else(|| agent_subject(&self.subject), authority::Subject::Owner);

        review::apply_with_store(db, &prepared, method, args, subject, &self.store).await
    }

    async fn apply_batch(
        &self,
        db: &mut PgConnection,
        prepared: batches::Prepared,
        owner: Option<&VerifiedOwner>,
    ) -> Result<TransactionWork<Value>, ReadError> {
        let method = self.prep.method();
        let args = self.prep.args();
        let subject = owner.map_or_else(|| agent_subject(&self.subject), authority::Subject::Owner);

        batches::apply_with_context(
            db,
            &prepared,
            method,
            args,
            subject,
            batches::Context {
                files: &[],
                store: Some(&self.store),
            },
        )
        .await
    }

    async fn apply_triage(
        &self,
        db: &mut PgConnection,
        command: &'static str,
        members: Vec<triages::transition::MemberId>,
        owner: Option<&VerifiedOwner>,
    ) -> Result<TransactionWork<Value>, ReadError> {
        let project = self.prep.project();
        let args = self.prep.args();

        let actor = self.actor(owner);
        let complete = ReviewCompletion {
            store: self.store.clone(),
            owner: owner.cloned(),
            archives: self.prep.archives().clone(),
        };
        let binding = json!([
            self.store.identity().incarnation,
            self.subject.authority_epoch(),
            self.subject.audience(),
            self.subject.issuer_id(),
            self.subject.generation(),
            self.key_version,
            [[project, self.grant]],
        ]);
        let mut work = triages::TriageWrite {
            project,
            actor: &actor,
            events: Vec::new(),
        };
        let output = triages::commands::apply(
            db,
            command,
            args,
            triages::commands::ApplyContext {
                condition_scope: triages::commands::ConditionScope::Resource(&binding),
                discovered: &members,
                complete: Some(&complete),
            },
            &mut work,
        )
        .await?;
        let mut result = TransactionWork::new(output);
        result.events = work.events;
        self.pickup_triage(db, owner, &mut result).await?;
        Ok(result)
    }
    async fn apply_epic(
        &self,
        db: &mut PgConnection,
        command: &'static str,
        owner: Option<&VerifiedOwner>,
    ) -> Result<TransactionWork<Value>, ReadError> {
        let project = self.prep.project();
        let args = self.prep.args();

        let actor = self.actor(owner);
        let mut events = Vec::new();
        let value = projects::apply(db, command, Some(project), args, &actor, &mut events).await?;
        let mut result = TransactionWork::new(value);
        result.events = events;
        Ok(result)
    }
    async fn pin_authority_review(
        &self,
        db: &mut PgConnection,
        owner: Option<&VerifiedOwner>,
        work: &TransactionWork<Value>,
        review: bool,
    ) -> Result<(), ReadError> {
        let project = self.prep.project();
        let method = self.prep.method();
        let review_takeover = method == "work_takeover" && work.outcome["phase"] == "review";
        if (review || review_takeover)
            && let Some(attempt) = work.outcome["id"].as_str()
        {
            let subject =
                owner.map_or_else(|| agent_subject(&self.subject), authority::Subject::Owner);
            if review_takeover {
                review::validate_takeover_target(
                    db,
                    project,
                    attempt,
                    &subject,
                    self.prep.archives(),
                )
                .await?;
            }
            review::pin_review_requirements(db, project, attempt, &subject).await?;
        }
        Ok(())
    }
    async fn pickup_authority(
        &self,
        db: &mut PgConnection,
        owner: Option<&VerifiedOwner>,
        work: &mut TransactionWork<Value>,
    ) -> Result<(), ReadError> {
        let project = self.prep.project();
        let method = self.prep.method();
        let args = self.prep.args();
        if owner.is_none()
            && matches!(
                method,
                "work_claim" | "work_takeover" | "work_checkpoint" | "work_handoff_accept"
            )
        {
            let task = work.outcome["task_id"]
                .as_str()
                .or_else(|| args["task_id"].as_str())
                .map(str::to_owned);
            if let Some(task) = task {
                add_pickup(
                    db,
                    project,
                    Some(&task),
                    None,
                    self.subject.issuer_id(),
                    work,
                )
                .await?;
            }
        }
        Ok(())
    }
    async fn pickup_triage(
        &self,
        db: &mut PgConnection,
        owner: Option<&VerifiedOwner>,
        result: &mut TransactionWork<Value>,
    ) -> Result<(), ReadError> {
        let project = self.prep.project();
        let method = self.prep.method();
        let args = self.prep.args();
        if method == "triage_orchestrate"
            && owner.is_none()
            && matches!(
                args["action"].as_str(),
                Some("start" | "takeover" | "resume" | "checkpoint")
            )
            && let Some(triage) = result.outcome["id"].as_str()
        {
            let triage = triage.to_owned();
            add_pickup(
                db,
                project,
                None,
                Some(&triage),
                self.subject.issuer_id(),
                result,
            )
            .await?;
        }
        Ok(())
    }
    fn actor(&self, owner: Option<&VerifiedOwner>) -> Actor {
        Actor {
            principal: self.subject.principal().to_owned(),
            issuer: self.subject.issuer_id().to_owned(),
            generation: self.subject.generation(),
            key_version: self.key_version,
            proof: owner.map(VerifiedOwner::proof_id),
            command_id: self.command_id.clone(),
        }
    }
}

async fn add_pickup(
    db: &mut PgConnection,
    project: &str,
    task: Option<&str>,
    triage: Option<&str>,
    session: &str,
    work: &mut TransactionWork<Value>,
) -> Result<(), ReadError> {
    let mut pickup_tx = db.begin().await?;
    match communication::pickup(&mut pickup_tx, project, task, triage, session).await {
        Ok(pickup) => {
            pickup_tx.commit().await?;
            work.events.extend(pickup.events);
            work.wake_jobs |= pickup.wake_jobs;
        }
        // Pickup can return this before any delivery is written if the
        // current actor lacks an inbox grant or is not an eligible recipient.
        Err(ReadError::Auth(AuthError::Store(Error::Unauthorized))) => pickup_tx.rollback().await?,
        Err(error) => return Err(error),
    }
    Ok(())
}

struct ReviewCompletion {
    store: Arc<Store>,
    owner: Option<VerifiedOwner>,
    archives: review::Archives,
}

impl triages::transition::CompleteMember for ReviewCompletion {
    fn complete<'db>(
        &self,
        db: &'db mut PgConnection,
        project: &'db str,
        args: &'db Value,
        actor: &'db Actor,
        events: &'db mut Vec<crate::events::EventDraft>,
    ) -> std::pin::Pin<Box<dyn Future<Output = projects::CommandResult> + Send + 'db>> {
        let store = self.store.clone();
        let owner = self.owner.clone();
        let archives = self.archives.clone();
        Box::pin(async move {
            let subject = match &owner {
                Some(owner) => authority::Subject::Owner(owner),
                None => authority::Subject::Agent {
                    session: &actor.issuer,
                    principal: &actor.principal,
                    generation: actor.generation,
                },
            };
            let result = review::complete_under_fence_with_archives(
                db, project, args, &subject, &store, &archives,
            )
            .await
            .map_err(|error| match error {
                ReadError::Rule(code, details) => Fault::Rule(code, details),
                ReadError::Auth(error) => Fault::Store(error.into()),
            })?;
            events.extend(result.events);
            Ok(result.outcome)
        })
    }
}

fn refusal(code: &str, details: Value) -> TransactionWork<CommandOutcome> {
    TransactionWork::new(CommandOutcome::Complete(Terminal::Failure {
        code: code.into(),
        body: Some(ReceiptBody::Inline(details)),
    }))
}
