use super::{AgentAction, IdentityService, Mutation};
use crate::{admission::Receipt, projects::ReadError};
use checklist_domain::identity::Permission;
use checklist_object_operations::versions::Objects;
use checklist_store_identity_service::assembly::source_archives::SourceArchiveInput;
use serde_json::Value;
use std::sync::Arc;

const METHOD: &str = "review_evidence_add";
const ACTION: AgentAction = AgentAction {
    method: METHOD,
    capability: METHOD,
    role: "reviewer",
    permission: Permission::Write,
};

impl IdentityService {
    /// Receipt and exact staging reservation commit before the inline worker
    /// sends bytes. An interrupted worker needs the original authenticated
    /// request again. The journal never includes the report or claim token.
    pub async fn write_review_report(
        &self,
        access: &str,
        project: &str,
        args: &Value,
        mutation: Mutation<'_>,
        objects: Arc<Objects>,
    ) -> Result<Receipt, ReadError> {
        let archives = self
            .prepare_source_archives(SourceArchiveInput {
                access,
                project,
                method: METHOD,
                args,
                action: Some(ACTION),
                command: Some(mutation.command_id.parse()?),
            })
            .await;
        let service = checklist_store_identity_service::assembly::review_report::ReportService {
            read: checklist_store_identity_service::assembly::ReadContext {
                primary: &self.store.primary,
                credentials: self.credentials(),
            },
            admission: &self.store.admission,
        };
        let result = service
            .write(
                checklist_store_identity_service::assembly::review_report::ReportRequest {
                    access,
                    project,
                    args,
                    mutation:
                        checklist_store_identity_service::assembly::review_report::ReportMutation {
                            command_id: mutation.command_id,
                            admission: mutation.admission,
                            signature: mutation.signature,
                        },
                    objects,
                    archives: &archives.verified,
                },
            )
            .await;
        self.release_source_archives(archives).await;
        result
    }
}
