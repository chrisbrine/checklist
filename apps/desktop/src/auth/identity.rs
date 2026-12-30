use super::*;
impl Session {
    pub fn machine_context(&self) -> Result<Value> {
        let binding = self.binding.as_ref().context("not paired")?;
        let service = &binding.service;
        let epoch = service
            .authority_epoch
            .as_i64()
            .or_else(|| service.authority_epoch.as_str()?.parse().ok())
            .context("invalid epoch")?;
        Ok(
            json!({"origin":self.transport.origin(),"server_id":service.server_id,"incarnation":service.incarnation,
            "authority_epoch":epoch,"owner_issuer_id":binding.issuer,"owner_generation":binding.generation.parse::<i64>()?}),
        )
    }

    pub async fn recheck(&mut self) -> Result<()> {
        let service: Service = crate::recovery::service(self).await?;
        ensure!(
            self.binding
                .as_ref()
                .is_some_and(|binding| binding.service == service),
            Issue::Identity
        );
        self.ensure_access().await?;
        // A valid public service response alone says nothing about revocation.
        crate::runtime::snapshot(self).await?;
        Ok(())
    }
}
