use super::*;
use crate::assembly::authorization::check_verified_agent_project as check_verified;

fn owner_work_project<'a>(authority: &Authority<'a>) -> Option<&'a str> {
    match authority {
        Authority::Owner {
            attempt: Some(attempt),
            ..
        } if attempt.method == checklist_store_agent_service::agents::t3::METHOD
            || (attempt.method == "message_send"
                && attempt.args.get("expected_destination").is_some()) =>
        {
            attempt.project
        }
        _ => None,
    }
}

impl Authorize for Policy<'_> {
    fn prepares_new(&self) -> bool {
        self.preparation.is_some() || owner_work_project(&self.authority).is_some()
    }

    async fn prepare_new(&self, db: &mut PgConnection) -> Result<(), Error> {
        if let Some(project) = owner_work_project(&self.authority) {
            checklist_store_core::lock_project_work(db, project).await?;
        }
        if let Some(preparation) = self.preparation {
            preparation.prepare(db).await?;
        }
        Ok(())
    }

    async fn reserved_command_id(&self, db: &mut PgConnection) -> Result<bool, Error> {
        let Authority::Owner {
            attempt: Some(attempt),
            ..
        } = self.authority
        else {
            return Ok(false);
        };
        if attempt.method != checklist_store_media_decisions::Method::BulkApply.name() {
            return Ok(false);
        }
        checklist_store_media_decisions::reserved_chunk_command(
            db,
            attempt.project.ok_or(Error::InvalidInput)?,
            attempt.args,
            &attempt.id.to_string(),
        )
        .await
    }

    async fn authorize(
        &self,
        db: &mut PgConnection,
        caller: Caller<'_>,
        scope: Scope<'_>,
        access: Access<'_>,
    ) -> Result<(), Error> {
        let audience = match self.authority {
            Authority::Owner { .. } => Audience::Owner,
            Authority::Agent(_) => Audience::Agent,
        };
        let subject = self
            .service
            .verify_issuer_caller(db, self.access, audience, caller)
            .await?;
        match (self.authority, access) {
            (_, Access::Mint) if scope == Scope::Installation => Ok(()),
            (
                Authority::Owner {
                    attempt: Some(attempt),
                    ..
                },
                Access::Command { method },
            ) if attempt.method == method && attempt.project == scope.project() => {
                self.service
                    .admit_owner(db, &subject, attempt, scope.grant_generation())
                    .await
            }
            (
                Authority::Owner {
                    receipt: Some(id), ..
                },
                Access::Receipt { .. },
            ) => self.service.check_original_device(db, &subject, id).await,
            (
                Authority::Agent(Some(action)),
                Access::Command { method } | Access::Receipt { method },
            ) if action.method == method => {
                if let Some(Preparation::Workflow(preparation)) = self.preparation {
                    preparation.check_role(db, action.role).await?;
                }
                check_verified(db, &credential_identity(&subject), scope, action).await
            }
            _ => Err(Error::Unauthorized),
        }
    }
}

impl<'p> Preparation<'p> {
    fn prepare<'a>(self, db: &'a mut PgConnection) -> futures_util::future::BoxFuture<'a, Result<(), Error>>
    where
        'p: 'a,
    {
        match self {
            Self::Workflow(preparation) => preparation.prepare(db),
            other => Box::pin(other.prepare_builtin(db)),
        }
    }

    async fn prepare_builtin(self, db: &mut PgConnection) -> Result<(), Error> {
        match self {
            Self::ContainerProjectGrants => {
                checklist_store_identity::broker::lock_container_project_grants(db).await
            }
            Self::MachineGrants(issuer) => super::grants::prepare_replacement(db, issuer).await,
            Self::ProjectWork(project) => {
                checklist_store_core::lock_project_work(db, project).await
            }
            Self::Workflow(_) => unreachable!(),
            Self::RevokeIssuer(issuer, prepared) => {
                let fences = triages::lock_session_work(db, issuer, None).await?;
                *prepared.lock().map_err(|_| Error::Conflict)? = Some(fences);
                Ok(())
            }
        }
    }
}

impl OwnerPreparation for OwnerHooks<'_> {
    fn prepares_new(&self, attempt: &OwnerAttempt<'_>) -> bool {
        let policy = Policy {
            service: self.service,
            access: "",
            authority: Authority::Owner {
                attempt: Some(attempt),
                receipt: None,
            },
            preparation: self.preparation,
        };
        Authorize::prepares_new(&policy)
    }
    async fn prepare_new(
        &self,
        db: &mut PgConnection,
        attempt: &OwnerAttempt<'_>,
    ) -> Result<(), Error> {
        let policy = Policy {
            service: self.service,
            access: "",
            authority: Authority::Owner {
                attempt: Some(attempt),
                receipt: None,
            },
            preparation: self.preparation,
        };
        Authorize::prepare_new(&policy, db).await
    }
    async fn reserved_command_id(
        &self,
        db: &mut PgConnection,
        attempt: &OwnerAttempt<'_>,
    ) -> Result<bool, Error> {
        let policy = Policy {
            service: self.service,
            access: "",
            authority: Authority::Owner {
                attempt: Some(attempt),
                receipt: None,
            },
            preparation: self.preparation,
        };
        Authorize::reserved_command_id(&policy, db).await
    }
}

impl IdentityService {
    /// Verify that a command's issuer caller matches the presented bearer access credential.
    pub async fn verify_issuer_caller(
        &self,
        db: &mut PgConnection,
        access: &str,
        audience: Audience,
        caller: Caller<'_>,
    ) -> Result<Subject, Error> {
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
            .check_access(db, access, audience, authority_epoch)
            .await?;
        if subject.issuer_id() != id
            || subject.principal() != principal
            || subject.generation() != generation
        {
            return Err(Error::Unauthorized);
        }
        Ok(subject)
    }
}
