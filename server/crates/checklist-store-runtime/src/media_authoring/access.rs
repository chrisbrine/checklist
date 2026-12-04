//! Bind media authoring to the runtime's verified primary.

use super::{IdentityService, Mutation, Subject};
use crate::{
    Error,
    admission::{Receipt, Scope, Terminal, TransactionWork},
    media_authoring::{Fault, Method},
    projects::{Actor, ResourceView},
};
use checklist_store_media_service::media_authoring::AuthoringAccess;
use serde_json::Value;
use sqlx::PgConnection;

impl IdentityService {
    fn media_authoring(&self) -> AuthoringAccess<'_> {
        AuthoringAccess {
            primary: &self.store.primary,
            identity: self,
            key_version: self.key_version,
        }
    }

    pub async fn write_media(
        &self,
        access: &str,
        method: Method,
        project: &str,
        args: &Value,
        mutation: Mutation<'_>,
    ) -> Result<Receipt, Fault> {
        self.media_authoring()
            .write_media(access, method, project, args, mutation)
            .await
    }

    pub async fn read_media(
        &self,
        access: &str,
        method: Method,
        project: &str,
        args: &Value,
    ) -> Result<ResourceView, Fault> {
        self.media_authoring()
            .read_media(access, method, project, args)
            .await
    }

    pub(crate) async fn apply_media_operation(
        &self,
        db: &mut PgConnection,
        operation: (Method, &Value),
        scope: Scope<'_>,
        subject: &Subject,
        actor: Actor,
    ) -> Result<TransactionWork<Terminal>, Error> {
        self.media_authoring()
            .apply_media_operation(db, operation, scope, subject, actor)
            .await
    }
}
