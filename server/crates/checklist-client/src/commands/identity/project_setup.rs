use super::{
    Challenge, Credentials, Enrollment, Error, LiveBinding, Machine, check_challenge, read_success,
    with_json,
};
use checklist_domain::identity::{Envelope, PROJECT_SETUP, PROJECT_SETUP_METHOD, WorkspaceSetup};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::Instant;
use uuid::Uuid;

impl Machine {
    pub(crate) async fn check_project_setup(&self, setup: &WorkspaceSetup) -> Result<(), Error> {
        self.project_setup_challenge(setup, None, Uuid::nil())
            .await?;
        Ok(())
    }

    pub(crate) async fn create_first_project(
        &self,
        setup: &WorkspaceSetup,
        arguments: &Value,
        command_id: Uuid,
        check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> std::io::Result<Option<Value>>>,
        deadline: Instant,
    ) -> Result<(Value, Enrollment), Error> {
        #[derive(Deserialize)]
        struct ResultBody {
            project: Value,
            credentials: Credentials,
        }
        let envelope = check
            .send(self.project_setup_challenge(setup, Some(arguments), command_id))
            .await?;
        let signature = self.key.sign_envelope(&envelope)?;
        let finish = self.post(&["v1", "auth", "agents", "enroll"])?;
        let finish = with_json(
            finish,
            &json!({
                "setup": setup, "arguments": arguments, "challenge_id": envelope.challenge_id,
                "signature": signature,
            }),
        )?;
        check.verify().await?;
        if Instant::now() >= deadline {
            return Err(Error::Network);
        }
        let result: ResultBody = check.observe_issuer(read_success(finish).await)?;
        let mut binding = setup.binding.clone();
        binding.roles.retain(|role| role == "worker");
        Ok((
            result.project,
            self.enrollment(result.credentials, &binding, None)?,
        ))
    }

    async fn project_setup_challenge(
        &self,
        setup: &WorkspaceSetup,
        arguments: Option<&Value>,
        command_id: Uuid,
    ) -> Result<Envelope, Error> {
        setup
            .validate()
            .map_err(|_| Error::Invalid("invalid verified workspace setup binding"))?;
        let start = self.post(&["v1", "auth", "agents", "challenge"])?;
        let challenge: Challenge = read_success(with_json(
            start,
            &json!({
                "setup": setup, "arguments": arguments,
            }),
        )?)
        .await?;
        check_challenge(
            &self.server,
            self.installation,
            &challenge,
            PROJECT_SETUP,
            PROJECT_SETUP_METHOD,
        )?;
        let machine = self.credential()?;
        let expected = setup
            .digest(arguments)
            .map_err(|_| Error::Invalid("invalid project setup parameters"))?;
        let envelope = challenge.envelope;
        if challenge.approval_id.is_some()
            || envelope.issuer_id != machine.issuer_id
            || envelope.issuer_generation != machine.issuer_generation
            || envelope.command_id != command_id
            || envelope.payload_sha256 != expected
        {
            return Err(Error::Protocol(
                "project setup challenge has a different binding",
            ));
        }
        Ok(envelope)
    }
}
