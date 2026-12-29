use super::*;

impl Identity {
    pub(crate) async fn sign_owner(
        &self,
        challenge: &OwnerChallenge,
        method: &str,
        input: &checklist_domain::browser_write::WriteInput,
        session_id: &str,
    ) -> Result<String> {
        let state = self.state.read().await;
        challenge.validate(&state.0, method, input, session_id)?;
        self.key.sign_canonical(&challenge.envelope)
    }
}
