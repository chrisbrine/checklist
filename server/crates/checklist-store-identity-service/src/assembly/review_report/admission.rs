use super::*;
use checklist_store_admission::queues::Lease;
use checklist_store_identity::owner::CommandFuture;

struct ReservationPolicy<'a> {
    credentials: &'a CredentialsStore,
    access: &'a str,
    preparation: Option<&'a Preparation>,
}

impl Authorize for ReservationPolicy<'_> {
    fn prepares_new(&self) -> bool {
        self.preparation.is_some()
    }
    async fn prepare_new(&self, db: &mut PgConnection) -> Result<(), Error> {
        if let Some(preparation) = self.preparation {
            preparation.prepare(db).await?;
        }
        Ok(())
    }
    async fn authorize(
        &self,
        db: &mut PgConnection,
        caller: Caller<'_>,
        scope: Scope<'_>,
        access: Access<'_>,
    ) -> Result<(), Error> {
        let Caller::Issuer {
            id,
            principal,
            generation,
            authority_epoch,
            ..
        } = caller
        else {
            return Err(Error::Unauthorized);
        };
        let subject = self
            .credentials
            .check_access(db, self.access, Audience::Agent, authority_epoch)
            .await?;
        if subject.id != id || subject.principal != principal || subject.generation != generation {
            return Err(Error::Unauthorized);
        }
        match access {
            Access::Command { method } | Access::Receipt { method } if method == METHOD => {
                if let Some(preparation) = self.preparation {
                    preparation.check_role(db, ACTION.role).await?;
                }
                check_agent_project(db, &subject, scope, ACTION).await
            }
            _ => Err(Error::Unauthorized),
        }
    }
}

impl ReportService<'_> {
    pub(super) async fn claim_report_job(&self, operation: Uuid) -> Result<Option<Lease>, Error> {
        // Only a definite PostgreSQL lock-timeout rolls back the lease acquisition.
        // Each retry uses a fresh transaction. No staging or publication is repeated.
        for _ in 0..3 {
            let result = self
                .admission
                .claim_exact_operation_job(operation, METHOD)
                .await;
            if !matches!(&result, Err(error) if error.sqlstate() == Some("55P03")) {
                return result;
            }
        }
        self.admission
            .claim_exact_operation_job(operation, METHOD)
            .await
    }

    pub(super) async fn reserve_command(
        &self,
        input: &ReportCommand<'_>,
        preparation: &Preparation,
        submission: Submission,
    ) -> Result<Receipt, Error> {
        validate_args(input.args)?;
        let (mut tx, state) = self.read.primary.begin(Lane::Read).await?;
        let subject = self
            .read
            .credentials
            .check_access(
                &mut tx,
                input.access,
                Audience::Agent,
                state.authority_epoch,
            )
            .await?;
        let generation = project_generation(&mut tx, &subject, input.project).await?;
        tx.commit().await?;
        let command = Command {
            caller: caller(&subject),
            scope: Scope::Project {
                id: input.project,
                grant_generation: generation,
            },
            method: METHOD,
            wire_id: input.mutation.command_id,
            proof: input.mutation.admission,
            digest: CommandDigest::from_normalized(METHOD, Some(input.project), input.args)?,
            legacy_digest: None,
            removal_scope: RemovalScope::Project,
            removes_content: false,
        };
        let policy = ReservationPolicy {
            credentials: self.read.credentials,
            access: input.access,
            preparation: Some(preparation),
        };
        self.admission
            .submit(&command, &policy, async move |db| {
                let run: CommandFuture<'_> = Box::pin(submission.reserve(db));
                run.await
            })
            .await
    }

    pub(super) async fn fresh_receipt(
        &self,
        access: &str,
        project: &str,
        id: &str,
    ) -> Result<Receipt, Error> {
        let (mut tx, state) = self.read.primary.begin(Lane::Read).await?;
        let subject = self
            .read
            .credentials
            .check_access(&mut tx, access, Audience::Agent, state.authority_epoch)
            .await?;
        let observed = agent_scope(&mut tx, &subject, project, ACTION).await?;
        tx.commit().await?;
        let scope = observed.bind(project, METHOD);
        let policy = ReservationPolicy {
            credentials: self.read.credentials,
            access,
            preparation: None,
        };
        self.admission
            .command_status_in_scope(caller(&subject), scope, id, &policy)
            .await
    }
}
