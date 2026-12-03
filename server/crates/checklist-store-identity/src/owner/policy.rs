use super::*;

pub(super) struct OwnerPolicy<'a, P> {
    pub service: &'a CredentialsStore,
    pub access: &'a str,
    pub attempt: &'a OwnerAttempt<'a>,
    pub preparation: &'a P,
}

impl<P: OwnerPreparation> Authorize for OwnerPolicy<'_, P> {
    fn prepares_new(&self) -> bool {
        self.preparation.prepares_new(self.attempt)
    }
    async fn prepare_new(&self, db: &mut PgConnection) -> Result<(), Error> {
        self.preparation.prepare_new(db, self.attempt).await
    }
    async fn reserved_command_id(&self, db: &mut PgConnection) -> Result<bool, Error> {
        self.preparation.reserved_command_id(db, self.attempt).await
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
            .service
            .check_access(db, self.access, Audience::Owner, authority_epoch)
            .await?;
        if subject.id != id || subject.principal != principal || subject.generation != generation {
            return Err(Error::Unauthorized);
        }
        match access {
            Access::Command { method }
                if self.attempt.method == method && self.attempt.project == scope.project() =>
            {
                self.service
                    .admit_owner(db, &subject, self.attempt, scope.grant_generation())
                    .await
            }
            _ => Err(Error::Unauthorized),
        }
    }
}
