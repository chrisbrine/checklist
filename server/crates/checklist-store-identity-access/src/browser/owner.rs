use super::{BrowserRequest, IdentityService};
use crate::{AuthError, CommandFuture, VerifiedOwner};
use checklist_store_admission::Receipt;
use sqlx::PgConnection;

use checklist_store_identity::browser::{
    BrowserOwnerChallenge, BrowserOwnerIntent, BrowserOwnerSubmission,
};

impl IdentityService {
    pub async fn browser_owner_challenge<'a>(
        &self,
        request: &'a BrowserRequest,
        intent: BrowserOwnerIntent<'_>,
    ) -> Result<BrowserOwnerChallenge<'a>, AuthError> {
        self.credentials
            .browser_owner_challenge(&self.admission, &request.access, request.peer(), intent)
            .await
    }

    pub async fn submit_browser_owner<F>(
        &self,
        request: &BrowserRequest,
        submission: BrowserOwnerSubmission<'_>,
        apply: F,
    ) -> Result<Receipt, AuthError>
    where
        F: for<'db> FnMut(&'db mut PgConnection, VerifiedOwner) -> CommandFuture<'db> + Send,
    {
        self.credentials
            .submit_browser_owner(
                &self.admission,
                &request.access,
                request.peer(),
                submission,
                apply,
            )
            .await
    }
}
