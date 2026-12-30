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
        self.clients = Clients::new(&trust(&self.roots), true)?;
        let service: Service = crate::recovery::service(self).await?;
        ensure!(
            self.binding
                .as_ref()
                .is_some_and(|binding| binding.service == service),
            Issue::Identity
        );
        if !self.ensure_access().await? {
            let access = (!self.access.is_empty()).then_some(self.access.as_str());
            self.transport = DesktopTransport::new(
                self.state.config(),
                &trust(&self.roots),
                self.transport.key_store().clone(),
                access,
            )?;
        }
        // A valid public service response alone says nothing about revocation.
        crate::runtime::snapshot(self).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{smoke, tests::storage};

    #[tokio::test]
    async fn recheck_rebuilds_tls_clients_and_transport_from_current_roots() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mock = smoke::launch(None).await.unwrap();
        let other = smoke::launch(None).await.unwrap();
        let (state, keys) = storage::create(storage::profile(), &mock.origin);
        let mut session = Session::new(state, Arc::new(keys), Some(mock.roots.clone())).unwrap();
        session.connect(Some(mock.pair)).await.unwrap();

        session.roots = Some(other.roots);
        let err = session.recheck().await.unwrap_err();
        assert_eq!(Issue::classify(&err), Issue::Certificate);

        session.roots = Some(mock.roots);
        session.recheck().await.unwrap();
    }
}
