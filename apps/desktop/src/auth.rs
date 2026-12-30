use crate::state::State;
use anyhow::{Context, Result, ensure};
use checklist_client_transport::{
    health::Trust,
    http::{Clients, read_success, with_json},
};
use checklist_desktop_core::{DesktopTransport, OwnerKeyStore, RefreshCredentials};
use checklist_domain::identity::{Envelope, decode_secret, encode_secret};
use reqwest::RequestBuilder;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;
use zeroize::Zeroizing;

#[cfg(checklist_mac_bundle)]
#[path = "../../macos/Bridge/mac.rs"]
pub(crate) mod mac;

#[derive(Deserialize, Serialize, PartialEq)]
struct Service {
    server_id: Uuid,
    incarnation: Uuid,
    authority_epoch: Value,
    #[serde(default)]
    transfer_origin: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Binding {
    service: Service,
    issuer: String,
    generation: String,
}

#[derive(Deserialize)]
struct Tokens {
    access_token: String,
    refresh_token: String,
    issuer_id: String,
    issuer_generation: String,
    audience: String,
    expires_in: u64,
}

pub struct Pair {
    pub server_id: Uuid,
    pub approval: Uuid,
    pub code: Zeroizing<String>,
}

pub struct Session {
    #[cfg(checklist_mac_bundle)]
    pub provisioning: bool,
    pub state: Arc<State>,
    pub clients: Clients,
    pub transport: DesktopTransport,
    roots: Option<String>,
    binding: Option<Binding>,
    access: Zeroizing<String>,
    renew: Instant,
}

impl Session {
    pub fn new(
        state: Arc<State>,
        keys: Arc<dyn OwnerKeyStore>,
        roots: Option<String>,
    ) -> Result<Self> {
        let trust = trust(&roots);
        let clients = Clients::new(&trust, true)?;
        let transport = DesktopTransport::new(state.config(), &trust, keys, None)?;
        let binding = state.load("binding")?;
        Ok(Self {
            state,
            #[cfg(checklist_mac_bundle)]
            provisioning: false,
            clients,
            transport,
            roots,
            binding,
            access: Zeroizing::default(),
            renew: Instant::now(),
        })
    }

    pub fn post(&self, path: &str) -> RequestBuilder {
        self.clients
            .single_use
            .post(format!("{}{path}", self.transport.origin()))
    }

    pub fn authorized(&self, request: RequestBuilder) -> RequestBuilder {
        request.bearer_auth(self.access.as_str())
    }

    pub async fn ensure_access(&mut self) -> Result<bool> {
        let due = Instant::now() >= self.renew;
        if due {
            self.connect(None).await?
        }
        Ok(due)
    }

    pub async fn connect(&mut self, pair: Option<Pair>) -> Result<()> {
        let base = self.transport.origin();
        let service: Service =
            read_success(self.clients.pooled.get(format!("{base}/v1/service"))).await?;
        #[cfg(checklist_mac_bundle)]
        let pair = mac::pairing::select(self, &service, pair)?;
        let (tokens, proof) = match pair {
            Some(p) => self.pair(&service, p).await?,
            None => self.refresh(&service).await?,
        };
        validate_tokens(&tokens, &proof)?;
        #[cfg(checklist_mac_bundle)]
        if self.provisioning {
            mac::pairing::finish(self, &service, &tokens)?;
        }
        self.install(service, tokens)
    }

    fn install(&mut self, service: Service, tokens: Tokens) -> Result<()> {
        let base = self.transport.origin();
        if let Some(origin) = service.transfer_origin.as_ref() {
            self.state
                .update(|c| Ok(c.with_transfer_origins(vec![origin.clone()])?))?;
        }
        let binding = Binding {
            service,
            issuer: tokens.issuer_id,
            generation: tokens.issuer_generation,
        };
        let refresh = RefreshCredentials::new(base, &binding.issuer, &tokens.refresh_token)?;
        let transport = DesktopTransport::new(
            self.state.config(),
            &trust(&self.roots),
            self.transport.key_store().clone(),
            Some(&tokens.access_token),
        )?;
        self.state.store("binding", &binding)?;
        transport.key_store().store_refresh_credentials(refresh)?;
        self.binding = Some(binding);
        self.access = Zeroizing::new(tokens.access_token);
        self.renew = Instant::now() + Duration::from_secs(tokens.expires_in.saturating_sub(30));
        self.transport = transport;
        Ok(())
    }

    async fn pair(&self, service: &Service, pair: Pair) -> Result<(Tokens, Envelope)> {
        ensure!(
            self.binding.is_none() && service.server_id == pair.server_id,
            "unconfirmed or already paired"
        );
        decode_secret::<32>(&pair.code)?;
        let public = self.transport.key_store().public_key()?;
        let mut fields = json!({"approval_id":pair.approval,"code":*pair.code,
            "public_key":encode_secret(public.as_bytes())});
        let request = self.post("/v1/auth/owner/pair/challenge");
        let mut challenge: Value = read_success(with_json(request, &fields)?).await?;
        ensure!(
            challenge["approval_id"].take() == pair.approval.to_string(),
            "unexpected approval"
        );
        challenge
            .as_object_mut()
            .context("bad challenge")?
            .remove("approval_id");
        let mut proof: Envelope = serde_json::from_value(challenge)?;
        let route = "/v1/auth/owner/pair/finish";
        self.prove(&mut proof, service, "owner_pair", route, &mut fields)?;
        Ok((
            read_success(with_json(self.post(route), &fields)?).await?,
            proof,
        ))
    }

    async fn refresh(&self, service: &Service) -> Result<(Tokens, Envelope)> {
        let binding = self.binding.as_ref().context("pair this device first")?;
        ensure!(binding.service == *service, "server identity changed");
        let origin = self.transport.origin();
        let keys = self.transport.key_store();
        let saved = keys.load_refresh_credentials(origin)?;
        let (root, finish, purpose) = if saved.is_some() {
            ("/v1/auth/token", "refresh", "token_refresh")
        } else {
            ("/v1/auth/owner/reauth", "finish", "owner_reauth")
        };
        let mut fields = json!({});
        let mut challenge = self.post(&format!("{root}/challenge"));
        let route = format!("{root}/{finish}");
        let mut request = self.post(&route);
        if let Some(c) = saved.as_ref() {
            ensure!(c.issuer_id() == binding.issuer, "unexpected stored issuer");
            challenge = challenge.bearer_auth(c.refresh_token());
            request = request.bearer_auth(c.refresh_token());
        } else {
            fields["issuer_id"] = json!(binding.issuer);
            challenge = with_json(challenge, &fields)?;
        }
        let mut proof = self.renew_challenge(challenge, saved.is_some()).await?;
        self.check_issuer(&proof)?;
        self.prove(&mut proof, service, purpose, &route, &mut fields)?;
        keys.clear_refresh_credentials(origin)?;
        Ok((read_success(with_json(request, &fields)?).await?, proof))
    }

    async fn renew_challenge(&self, challenge: RequestBuilder, refresh: bool) -> Result<Envelope> {
        let origin = self.transport.origin();
        let keys = self.transport.key_store();
        let proof: Envelope = match read_success(challenge).await {
            Err(checklist_client_transport::Error::Http(reqwest::StatusCode::UNAUTHORIZED))
                if refresh =>
            {
                keys.clear_refresh_credentials(origin)?;
                anyhow::bail!("refresh refused, reopen for device reauthentication");
            }
            result => result?,
        };
        Ok(proof)
    }

    fn prove(
        &self,
        e: &mut Envelope,
        service: &Service,
        purpose: &str,
        route: &str,
        fields: &mut Value,
    ) -> Result<()> {
        self.validate(e, service)?;
        ensure!(
            e.method == format!("POST {route}") && e.purpose == purpose,
            "wrong challenge purpose"
        );
        ensure!(
            e.command_id.is_nil() && e.project_id.is_none(),
            "wrong challenge scope"
        );
        e.command_id = Uuid::new_v4();
        fields["command_id"] = json!(e.command_id);
        fields["challenge_id"] = json!(e.challenge_id);
        fields["signature"] = json!(self.transport.key_store().sign_envelope(e)?);
        Ok(())
    }

    fn check_issuer(&self, e: &Envelope) -> Result<()> {
        let binding = self.binding.as_ref().context("unpaired")?;
        ensure!(
            e.issuer_id == binding.issuer && e.issuer_generation == binding.generation,
            "issuer mismatch"
        );
        self.validate(e, &binding.service)
    }

    fn validate(&self, e: &Envelope, service: &Service) -> Result<()> {
        ensure!(
            e.v == 1 && e.origin == self.transport.origin() && !e.challenge_id.is_nil(),
            "wrong origin or version"
        );
        ensure!(
            e.server_id == service.server_id && e.incarnation == service.incarnation,
            "wrong installation"
        );
        decode_secret::<32>(&e.challenge_nonce)?;
        let remaining = OffsetDateTime::parse(&e.expires_at, &Rfc3339)? - OffsetDateTime::now_utc();
        ensure!(
            remaining.is_positive() && remaining.whole_seconds() <= 125,
            "challenge expired"
        );
        Ok(())
    }

    pub async fn challenge(&self, fields: &Value) -> Result<Envelope> {
        let request = self.authorized(self.post("/v1/auth/owner/challenges"));
        let proof = read_success(with_json(request, fields)?).await?;
        self.check_issuer(&proof)?;
        Ok(proof)
    }
}

fn trust(roots: &Option<String>) -> Trust<'_> {
    roots
        .as_ref()
        .map_or(Trust::Platform, |pem| Trust::PemRoots(pem.as_bytes()))
}

fn validate_tokens(tokens: &Tokens, proof: &Envelope) -> Result<()> {
    ensure!(
        tokens.issuer_id == proof.issuer_id && tokens.issuer_generation == proof.issuer_generation,
        "session binding mismatch"
    );
    ensure!(
        tokens.audience == "owner" && (1..=600).contains(&tokens.expires_in),
        "invalid owner session"
    );
    Ok(())
}
