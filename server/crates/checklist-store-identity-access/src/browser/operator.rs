use crate::{ApprovedEnrollment, IdentityService, OperatorAuthority};
use checklist_domain::identity::Origin;
use checklist_store_core::Error;
use checklist_store_events::{EventDraft, finish_transaction};
use checklist_store_identity::browser::{BrowserApproval, BrowserRevoke, BrowserScopeChange};
use serde_json::{Value, json};
use uuid::Uuid;

impl IdentityService {
    pub async fn set_browser_reader_scope(
        &self,
        operator: &OperatorAuthority,
        request: BrowserScopeChange,
    ) -> Result<Value, Error> {
        let (tx, projects) = self
            .credentials()
            .prepare_browser_reader_scope(operator, &request)
            .await?;
        let event = operator_event(
            "browser_reader_scope_set",
            &request.issuer_id,
            json!({
                "expected_issuer_generation": request.expected_issuer_generation,
                "reason": request.reason, "projects": projects,
            }),
        );
        finish_transaction(tx, vec![event], false).await?;
        Ok(json!({"projects":projects}))
    }

    pub async fn revoke_browser_reader(
        &self,
        operator: &OperatorAuthority,
        request: BrowserRevoke,
    ) -> Result<Value, Error> {
        let (tx, generation) = self
            .credentials()
            .prepare_browser_reader_revoke(operator, &request)
            .await?;
        let event = operator_event(
            "browser_reader_revoked",
            &request.issuer_id,
            json!({
                "expected_issuer_generation": request.expected_issuer_generation,
                "reason": request.reason, "grant": request.grant, "generation": generation,
            }),
        );
        finish_transaction(tx, vec![event], false).await?;
        Ok(json!({"generation":generation}))
    }

    pub async fn approve_browser_reader(
        &self,
        operator: &OperatorAuthority,
        request: BrowserApproval,
        origin: &Origin,
    ) -> Result<ApprovedEnrollment, Error> {
        self.credentials()
            .approve_browser_reader(operator, request, origin)
            .await
    }
}

fn operator_event(kind: &str, issuer: &str, payload: Value) -> EventDraft {
    EventDraft {
        id: Uuid::new_v4(),
        project_id: None,
        entity_id: Some(issuer.to_owned()),
        actor: "operator:uid:0".to_owned(),
        kind: kind.to_owned(),
        entity_kind: Some("browser_reader".to_owned()),
        entity_revision: None,
        visibility: "owner".to_owned(),
        visibility_key: None,
        owner_proof_id: None,
        payload,
    }
}
