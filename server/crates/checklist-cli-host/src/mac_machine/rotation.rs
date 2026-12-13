use super::*;

impl MacStore {
    pub async fn credentials(&self) -> io::Result<Value> {
        let rotation = self.rotation.clone().lock_owned().await;
        let mut saved: Saved = read_json("credentials.json")?;
        let credentials = saved.credentials.take().ok_or_else(rotation_fenced)?;
        let now = now()?;
        let mut machine = Machine::resume(
            self.server()?,
            &saved.origin,
            self.config.installation,
            self.attestor()?,
            credentials,
        )
        .map_err(io::Error::other)?;
        if saved.expires_at <= now + 60 || saved.expires_at > now + 600 {
            self.host.configure(&mut machine).await?;
            return self.rotate(machine, saved, rotation).await;
        }
        machine.machine_enrollment().map_err(io::Error::other)
    }

    async fn rotate(
        &self,
        mut machine: Machine,
        saved: Saved,
        rotation: tokio::sync::OwnedMutexGuard<()>,
    ) -> io::Result<Value> {
        // Disconnecting a workload must not cancel a started rotation.
        let lease = self.lease.try_clone()?;
        tokio::spawn(async move {
            let _guard = (lease, rotation);
            machine
                .refresh_fenced(|| {
                    persist(&saved).map_err(|_| {
                        checklist_client::commands::Error::Invalid("Mac rotation fence failed")
                    })
                })
                .await
                .map_err(io::Error::other)?;
            persist(&Saved::new(machine.origin(), &machine)?)?;
            machine.machine_enrollment().map_err(io::Error::other)
        })
        .await
        .map_err(io::Error::other)?
    }
}

pub(super) fn rotation_fenced() -> io::Error {
    io::Error::other(
        "Mac machine refresh outcome unknown. Preserve the enrollment and obtain fresh owner approval. Do not retry the original pairing.",
    )
}
