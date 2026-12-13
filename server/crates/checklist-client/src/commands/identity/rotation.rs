use super::{Audience, Credentials, Error, Machine, read_success, with_json};

impl Machine {
    /// Single-flight rotation. A failed finish disables reuse of the old refresh token.
    pub async fn refresh(&mut self) -> Result<(), Error> {
        self.refresh_fenced(|| Ok(())).await
    }

    /// Persist the supervisor's rotation fence only once the validated challenge
    /// is ready to finish. A challenge alone never spends the old refresh token.
    pub async fn refresh_fenced(
        &mut self,
        before_finish: impl FnOnce() -> Result<(), Error>,
    ) -> Result<(), Error> {
        let c = self.credential()?;
        let (finish, body) = self
            .refresh_request(
                "machine",
                &c.issuer_id,
                &c.issuer_generation,
                &c.refresh_token,
                None,
            )
            .await?;
        let finish = with_json(self.report_host(finish), &body)?;
        before_finish()?;
        let previous = self.credentials.take().expect("active credential");
        let next: Credentials = read_success(finish).await?;
        next.validate(
            Audience::Machine,
            Some((&previous.issuer_id, &previous.issuer_generation)),
        )?;
        self.credentials = Some(next);
        Ok(())
    }
}
