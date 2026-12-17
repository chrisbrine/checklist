mod pickup;
mod triage_completion;
use triage_completion::ReviewCompletion;

use super::*;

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
            Err(ReadError::Rule(code, details)) => {
                return Ok(refusal(code, self.prep.refusal_details(code, details)));
            }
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
        checklist_store_identity_service::assembly::file_scopes::validate_fresh_file_scopes(args)?;
        let subject = owner.map_or_else(|| agent_subject(&self.subject), authority::Subject::Owner);

        let review = args["phase"] == "review" && method == "work_claim";
        if review {
            let archives = self.prep.archives();
            review::validate_claim_target_with_archives(db, project, args, &subject, archives)
                .await?;
        }
        let proofs = authority::WorkProofs {
            files: self.prep.files(),
            directions: Some(review::direction_proof(&self.store)),
        };
        let mut work = authority::apply(db, &prepared, method, args, subject, proofs).await?;
        if method == "work_checkpoint" {
            checklist_store_activity_service::activity::attach_checkpoint_changes(db, project, &mut work.outcome, self.subject.issuer_id(), self.subject.generation()).await?;
        }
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
                files: &self.prep.batch_files(),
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

fn refusal(code: &str, details: Value) -> TransactionWork<CommandOutcome> {
    TransactionWork::new(CommandOutcome::Complete(Terminal::Failure {
        code: code.into(),
        body: Some(ReceiptBody::Inline(details)),
    }))
}
