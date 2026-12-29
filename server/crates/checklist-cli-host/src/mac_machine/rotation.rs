use super::*;
use checklist_cli_native_proof::mount_path::cached_slot;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedCredentials {
    issuer_id: String,
    issuer_generation: String,
    audience: String,
    access_token: String,
    refresh_token: String,
    expires_in: u64,
}

impl MacStore {
    pub(super) fn server(&self) -> io::Result<Server> {
        cached_slot(&self.server, || {
            Server::new(self.origin(), self.trust()).map_err(io::Error::other)
        })
    }

    pub(super) fn trust(&self) -> Trust<'_> {
        self.config
            .ca_pem
            .as_ref()
            .map_or(Trust::Platform, |pem| Trust::PemRoots(pem.as_bytes()))
    }

    /// Shared parsed machine attestor, reused across requests and the file-proof socket.
    pub fn attestor(&self) -> io::Result<Attestor> {
        cached_slot(&self.attestor, || {
            Attestor::from_pkcs8(&self.key).map_err(io::Error::other)
        })
    }

    pub async fn credentials(&self) -> io::Result<Value> {
        let rotation = self.rotation.clone().lock_owned().await;
        let mut saved: Saved = read_json("credentials.json")?;
        let credentials = saved.credentials.take().ok_or_else(rotation_fenced)?;
        if !needs_rotation(saved.expires_at, now()?) {
            return validate_fresh_credentials(self.origin(), &saved.origin, credentials);
        }
        let mut machine = Machine::resume(
            self.server()?,
            &saved.origin,
            self.config.installation,
            self.attestor()?,
            credentials,
        )
        .map_err(io::Error::other)?;
        self.host.configure(&mut machine).await?;
        self.rotate(machine, saved, rotation).await
    }

    async fn rotate(
        &self,
        mut machine: Machine,
        saved: Saved,
        rotation: tokio::sync::OwnedMutexGuard<()>,
    ) -> io::Result<Value> {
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

pub(super) fn needs_rotation(expires_at: u64, now: u64) -> bool {
    expires_at <= now.saturating_add(60) || expires_at > now.saturating_add(600)
}

pub(super) fn validate_fresh_credentials(
    expected_origin: &str,
    credential_origin: &str,
    credentials: Value,
) -> io::Result<Value> {
    if expected_origin != credential_origin {
        return Err(io::Error::other("credential belongs to a different origin"));
    }
    let p: SavedCredentials = serde_json::from_value(credentials.clone())
        .map_err(|_| io::Error::other("invalid machine enrollment"))?;
    let bearer =
        |t: &str| !t.is_empty() && t.len() <= 256 && t.bytes().all(|b| b.is_ascii_graphic());
    let ok = p.audience == "machine"
        && !p.issuer_id.is_empty()
        && p.issuer_generation.parse::<u64>().is_ok_and(|n| n > 0)
        && (1..=600).contains(&p.expires_in)
        && bearer(&p.access_token)
        && bearer(&p.refresh_token);
    ok.then_some(credentials)
        .ok_or_else(|| io::Error::other("credential binding mismatch"))
}

pub(super) fn rotation_fenced() -> io::Error {
    io::Error::other(
        "Mac machine refresh outcome unknown. Preserve the enrollment and obtain fresh owner approval. Do not retry the original pairing.",
    )
}
