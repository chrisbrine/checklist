#[cfg(test)]
mod fixtures;
mod owner;
mod proof;
pub(crate) use proof::OwnerChallenge;

use std::{sync::Arc, time::Duration};

use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::{sync::RwLock, time::Instant};
use uuid::Uuid;

use crate::{
    Failure, Result,
    config::Config,
    private::Volume,
    upstream::{AuthFailure, Upstream},
    wire,
};
use proof::{Challenge, PAIR_FINISH, REFRESH_FINISH, SigningKey, generation_valid};

const STATE: &str = "pairing.json";
const RENEW_MARGIN: Duration = Duration::from_secs(60);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Approval {
    approval_id: String,
    code: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Credentials {
    issuer_id: String,
    issuer_generation: String,
    audience: String,
    access_token: String,
    refresh_token: String,
    expires_in: u64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Pairing {
    issuer_id: String,
    issuer_generation: String,
    server_id: Uuid,
    incarnation: Uuid,
    approval_id: Uuid,
    fingerprint: String,
    login: String,
    browser_origin: String,
    api_origin: String,
    refresh_token: Option<String>,
}

#[derive(Clone)]
pub(crate) struct Access {
    pub(crate) token: String,
    pub(crate) expires: Instant,
}

pub(crate) struct Identity {
    volume: Volume,
    key: SigningKey,
    state: Arc<RwLock<(Pairing, Option<Access>)>>,
}

impl Identity {
    pub(crate) fn provision(volume: &Volume) -> Result<String> {
        Ok(SigningKey::load(volume, true)?.fingerprint())
    }

    pub(crate) fn load(volume: Volume, config: &Config, upstream: &Upstream) -> Result<Self> {
        let key = SigningKey::load(&volume, false)?;
        let bytes = volume
            .load(STATE, 8192)?
            .ok_or(Failure("gateway requires operator pairing"))?;
        let pairing: Pairing = wire::decode(&bytes)?;
        pairing.validate(config, upstream, &key)?;
        Ok(Self {
            volume,
            key,
            state: Arc::new(RwLock::new((pairing, None))),
        })
    }

    pub(crate) async fn pair(
        volume: &Volume,
        config: &Config,
        upstream: &Upstream,
        approval: Approval,
    ) -> Result<()> {
        let id = approval.validate()?;
        let key = SigningKey::load(volume, true)?;
        let session_id = wire::random::<16>()?;
        let mut input = json!({
            "approval_id": id, "code": approval.code, "issuer_id": config.issuer_id,
            "public_key": key.public_key(),
        });
        let reply: Challenge = upstream
            .auth(
                "/v1/auth/browser/pair/challenge",
                None,
                Some(input.clone()),
                &session_id,
            )
            .await?;
        reply.envelope.validate(
            "browser_gateway_pair",
            PAIR_FINISH,
            &upstream.origin_text,
            &config.issuer_id,
        )?;
        if reply.approval_id != Some(id) {
            return Err(Failure("browser pairing approval mismatch"));
        }
        let mut pairing = Pairing {
            issuer_id: config.issuer_id.clone(),
            issuer_generation: reply.envelope.issuer_generation.clone(),
            server_id: reply.envelope.server_id,
            incarnation: reply.envelope.incarnation,
            approval_id: id,
            fingerprint: key.fingerprint(),
            login: config.expected_login.clone(),
            browser_origin: config.expected_browser_origin.clone(),
            api_origin: upstream.origin_text.clone(),
            refresh_token: None,
        };
        let proof = key.sign(reply.envelope)?;
        input
            .as_object_mut()
            .expect("pair input is an object")
            .extend(
                proof
                    .as_object()
                    .expect("signing proof is an object")
                    .clone(),
            );
        pairing.persist(volume).await?;
        let credentials: Credentials = upstream
            .auth(PAIR_FINISH, None, Some(input), &session_id)
            .await?;
        credentials.validate(&pairing)?;
        pairing.refresh_token = Some(credentials.refresh_token);
        pairing.persist(volume).await
    }

    pub(crate) async fn access(
        self: &Arc<Self>,
        api: &Arc<Upstream>,
    ) -> Result<Access, AuthFailure> {
        if let Some(access) = self.cached_access().await {
            return Ok(access);
        }
        let mut state = self.state.clone().write_owned().await;
        if let Some(access) = fresh_access(&state.1) {
            return Ok(access);
        }
        let identity = self.clone();
        let api = api.clone();
        // A disconnected browser must not cancel a credential rotation for all sessions.
        tokio::spawn(async move {
            let (pairing, cached) = &mut *state;
            let access = identity.rotate(&api, pairing, cached).await?;
            *cached = Some(access.clone());
            Ok(access)
        })
        .await
        .map_err(|_| Failure("browser credential rotation failed"))?
    }

    async fn cached_access(&self) -> Option<Access> {
        let state = self.state.read().await;
        fresh_access(&state.1)
    }

    async fn rotate(
        &self,
        api: &Upstream,
        pairing: &mut Pairing,
        cached: &mut Option<Access>,
    ) -> Result<Access, AuthFailure> {
        let token = pairing
            .refresh_token
            .as_deref()
            .ok_or(AuthFailure::Refused)?;
        let session_id = wire::random::<16>()?;
        let reply: Challenge = api
            .auth(
                "/v1/auth/browser/token/challenge",
                Some(token),
                None,
                &session_id,
            )
            .await?;
        let envelope = reply.envelope;
        envelope.validate(
            "token_refresh",
            REFRESH_FINISH,
            &api.origin_text,
            &pairing.issuer_id,
        )?;
        if reply.approval_id.is_some()
            || envelope.issuer_generation != pairing.issuer_generation
            || envelope.server_id != pairing.server_id
            || envelope.incarnation != pairing.incarnation
        {
            return Err(AuthFailure::Refused);
        }
        let proof = self.key.sign(envelope)?;
        // Persist the fence before the finish request can spend the token. Cancellation
        // or loss of its reply leaves this file fenced even across process restarts.
        let token = pairing.refresh_token.take().expect("active refresh token");
        *cached = None;
        pairing.persist(&self.volume).await?;
        let started = Instant::now();
        let next: Credentials = api
            .auth(REFRESH_FINISH, Some(&token), Some(proof), &session_id)
            .await
            .map_err(|_| AuthFailure::Refused)?;
        self.persist_rotation(pairing, &token, next, started).await
    }

    async fn persist_rotation(
        &self,
        pairing: &mut Pairing,
        token: &str,
        next: Credentials,
        started: Instant,
    ) -> Result<Access, AuthFailure> {
        next.validate(pairing).map_err(|_| AuthFailure::Refused)?;
        if next.refresh_token == token {
            return Err(AuthFailure::Refused);
        }
        pairing.refresh_token = Some(next.refresh_token);
        if let Err(error) = pairing.persist(&self.volume).await {
            pairing.refresh_token = None;
            return Err(error.into());
        }
        Ok(Access {
            token: next.access_token,
            expires: started + Duration::from_secs(next.expires_in),
        })
    }
}

impl Approval {
    fn validate(&self) -> Result<Uuid> {
        if !wire::opaque(&self.code, 32) {
            return Err(Failure("invalid one-use browser code"));
        }
        Uuid::parse_str(&self.approval_id)
            .ok()
            .filter(|_| wire::canonical_id(&self.approval_id))
            .ok_or(Failure("invalid browser approval ID"))
    }
}

impl Pairing {
    async fn persist(&self, volume: &Volume) -> Result<()> {
        let bytes = serde_json::to_vec(self).map_err(|_| Failure("cannot encode pairing state"))?;
        volume.replace_async(STATE, bytes).await
    }

    fn validate(&self, config: &Config, api: &Upstream, key: &SigningKey) -> Result<()> {
        if self.issuer_id != config.issuer_id
            || self.login != config.expected_login
            || self.browser_origin != config.expected_browser_origin
            || self.api_origin != api.origin_text
            || self.fingerprint != key.fingerprint()
            || !generation_valid(&self.issuer_generation)
            || self.server_id.is_nil()
            || self.incarnation.is_nil()
            || self.approval_id.is_nil()
            || self
                .refresh_token
                .as_deref()
                .is_none_or(|token| !bearer_valid(token, "refresh"))
        {
            return Err(Failure("gateway state requires fresh operator pairing"));
        }
        Ok(())
    }
}

impl Credentials {
    fn validate(&self, pairing: &Pairing) -> Result<()> {
        if self.audience != "browser"
            || self.issuer_id != pairing.issuer_id
            || self.issuer_generation != pairing.issuer_generation
            || !(1..=600).contains(&self.expires_in)
            || !bearer_valid(&self.access_token, "access")
            || !bearer_valid(&self.refresh_token, "refresh")
        {
            return Err(Failure("browser credential binding mismatch"));
        }
        Ok(())
    }
}

fn fresh_access(cached: &Option<Access>) -> Option<Access> {
    cached
        .as_ref()
        .filter(|access| access.expires.saturating_duration_since(Instant::now()) > RENEW_MARGIN)
        .cloned()
}

fn bearer_valid(token: &str, expected: &str) -> bool {
    let mut parts = token.split('.');
    matches!((parts.next(), parts.next(), parts.next(), parts.next(), parts.next()),
        (Some("browser"), Some(kind), Some(id), Some(secret), None)
            if kind == expected && wire::canonical_id(id) && wire::opaque(secret, 32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn access_rwlock_fast_path_allows_concurrent_readers() {
        let addr: std::net::SocketAddr = "127.0.0.1:9".parse().unwrap();
        let api = Arc::new(crate::upstream::fixture(addr));
        let config = Config::fixture(addr);
        let (identity, _) = Identity::fixture(&config, &api, Uuid::new_v4(), Uuid::new_v4());
        let identity = Arc::new(identity);
        let (first, second) = tokio::join!(identity.access(&api), identity.access(&api));
        assert_eq!(first.ok().unwrap().token, second.ok().unwrap().token);
    }
}
