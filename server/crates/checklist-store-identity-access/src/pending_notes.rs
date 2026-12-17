//! CL-410: observe pending notes on eligible replies to a native pickup session.
use crate::{IdentityService, owner::credential_identity};
use checklist_domain::identity::Audience;
use checklist_store_communication_service::communication::{
    attach_pending_notes, pending_notes_unavailable,
};
use checklist_store_core::Error;
use checklist_store_identity_service::assembly::{audience, mcp_auth::observe_pending_notes};
use checklist_store_projects::ReadError;
use serde_json::Value;

impl IdentityService {
    pub async fn with_pending_notes(
        &self,
        access: &str,
        args: &Value,
        mut result: Value,
        wait: bool,
    ) -> Value {
        if result["isError"] != false
            || !result["structuredContent"].is_object()
            || !matches!(audience(access), Ok(Audience::Agent))
        {
            return result;
        }
        let observed = self
            .without_mcp_scope(self.observe_pending(access, args["project_id"].as_str(), wait))
            .await;
        match observed {
            Ok(Some(notes)) => attach_pending_notes(&mut result, notes),
            Ok(None) => (),
            Err(_) => attach_pending_notes(&mut result, pending_notes_unavailable()),
        }
        result
    }

    async fn observe_pending(
        &self,
        access: &str,
        project: Option<&str>,
        wait: bool,
    ) -> Result<Option<Value>, ReadError> {
        let mut s = self
            .inbox_snapshot(access, Audience::Agent, project, wait)
            .await?;
        let notes = if s.carry_deferred {
            Some(pending_notes_unavailable())
        } else {
            let key = self.credentials().received_cursor_key();
            let caller = credential_identity(&s.caller);
            observe_pending_notes(&mut s.tx, &caller, project, Some(key.as_ref())).await?
        };
        s.tx.commit().await.map_err(Error::from)?;
        Ok(notes)
    }
}
