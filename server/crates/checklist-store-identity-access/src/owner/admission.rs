use super::*;
use checklist_domain::authority::{FileScopeBinding, FileScopeLookup, RequestedFile};
use checklist_store_identity_service::assembly::file_scopes::claim_requests;

impl IdentityService {
    pub async fn mint(&self, access: &str, audience: Audience) -> Result<Admission, AuthError> {
        let subject = self.authenticate(access, audience).await?;
        self.mint_for(access, &subject).await
    }

    pub async fn mint_for_file_scopes(
        &self,
        access: &str,
        lookup: Option<&FileScopeLookup>,
    ) -> Result<(Admission, FileScopeBinding, Option<Vec<RequestedFile>>), AuthError> {
        let (mut tx, subject) = self.scoped_snapshot(access, Audience::Agent).await?;
        let workspace = checklist_store_identity::broker::prior_broker_binding(
            &mut tx,
            subject.issuer_id(),
            subject.generation(),
        )
        .await?;
        let files = match lookup {
            Some(lookup) => Some(
                claim_requests(
                    &mut tx,
                    &credential_identity(&subject),
                    lookup,
                    (&workspace.binding.workspace_id, workspace.workspace_revision),
                )
                .await?,
            ),
            None => None,
        };
        tx.commit().await?;
        let binding = FileScopeBinding {
            session_id: subject.issuer_id().into(),
            session_generation: subject.generation(),
            workspace_id: workspace.binding.workspace_id,
            workspace_revision: workspace.workspace_revision,
            root_fingerprint: workspace.binding.root_fingerprint,
        };
        Ok((self.mint_for(access, &subject).await?, binding, files))
    }

    async fn mint_for(&self, access: &str, subject: &Subject) -> Result<Admission, AuthError> {
        let authority = match subject.audience() {
            Audience::Owner => Authority::Owner {
                attempt: None,
                receipt: None,
            },
            Audience::Agent => Authority::Agent(None),
            Audience::Machine | Audience::Browser => return Err(Error::Unauthorized.into()),
        };
        self.admission
            .mint_command(
                subject.caller(),
                &Policy {
                    service: self,
                    access,
                    authority,
                    preparation: None,
                },
            )
            .await
            .map_err(AuthError::from)
    }
}
