use super::*;

pub(super) struct ReviewCompletion {
    pub(super) store: Arc<Store>,
    pub(super) owner: Option<VerifiedOwner>,
    pub(super) archives: review::Archives,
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
