use super::*;

impl Identity {
    pub(crate) async fn sign_owner(
        &self,
        challenge: &OwnerChallenge,
        action: checklist_domain::browser_write::BrowserAction,
        input: &checklist_domain::browser_write::WriteInput,
        session_id: &str,
    ) -> Result<String> {
        let state = self.state.lock().await;
        challenge.validate(&state.0, action, input, session_id)?;
        self.key.sign_canonical(&challenge.envelope)
    }
}
