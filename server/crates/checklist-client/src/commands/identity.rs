mod conversation_proof;
mod delivery_hints;
#[cfg(test)]
mod machine_host;
mod project_setup;

pub use conversation_proof::{PendingConversationProof, validate_conversation_proof_reply};

use super::{
    Error, MachineHost, Server, Session, bearer, mcp::channel::LiveBinding, read_reply,
    read_success, safe_segment, with_json,
};
use checklist_domain::identity::{
    AttestationError, Audience, Envelope, decode_secret, encode_secret,
};
pub use checklist_domain::identity::{Attestor, BrokerBinding, Installation};
use reqwest::{Method, RequestBuilder, header};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

const HOST_HEADER: &str = "checklist-host";

#[derive(Deserialize)]
struct Challenge {
    #[serde(flatten)]
    envelope: Envelope,
    approval_id: Option<Uuid>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Credentials {
    issuer_id: String,
    issuer_generation: String,
    audience: Audience,
    access_token: String,
    refresh_token: String,
    expires_in: u64,
}

impl Credentials {
    fn validate(&self, audience: Audience, expected: Option<(&str, &str)>) -> Result<(), Error> {
        if self.audience != audience
            || self.issuer_id.is_empty()
            || self
                .issuer_generation
                .parse::<u64>()
                .ok()
                .is_none_or(|n| n == 0)
            || expected.is_some_and(|(id, generation)| {
                self.issuer_id != id || self.issuer_generation != generation
            })
            || !(1..=600).contains(&self.expires_in)
        {
            return Err(Error::Protocol("credential binding mismatch"));
        }
        bearer(audience.as_str(), "access", &self.access_token)?;
        bearer(audience.as_str(), "refresh", &self.refresh_token)?;
        Ok(())
    }
}

pub struct Machine {
    server: Server,
    installation: Installation,
    key: Attestor,
    credentials: Option<Credentials>,
    host: Option<header::HeaderValue>,
}

pub struct Enrollment {
    pub session: Session,
    pub expires_at: Instant,
    issuer_id: String,
    generation: String,
    refresh: Option<String>,
    pub(crate) binding: BrokerBinding,
}

impl Enrollment {
    pub fn recipient_identity(&self) -> (&str, &str) {
        (&self.issuer_id, &self.generation)
    }
}

impl Machine {
    /// Pair with a code supplied on the trusted supervisor's private channel.
    pub async fn pair(
        server: Server,
        installation: Installation,
        key: Attestor,
        approval_id: &str,
        code: &str,
    ) -> Result<Self, Error> {
        Self::pair_fenced(server, installation, key, approval_id, code, |_| Ok(())).await
    }

    /// Record the exact finish command before a request could consume the one-use code.
    /// Failures before this fence cannot have activated the machine.
    pub async fn pair_fenced(
        server: Server,
        installation: Installation,
        key: Attestor,
        approval_id: &str,
        code: &str,
        before_finish: impl FnOnce(Uuid) -> Result<(), Error>,
    ) -> Result<Self, Error> {
        let approval = super::canonical_id(approval_id)?;
        decode_secret::<32>(code).map_err(|_| Error::Invalid("invalid machine pairing code"))?;
        let payload = json!({"approval_id":approval, "code":code, "public_key":key.public_key()});
        let start = server.request(
            Method::POST,
            &["v1", "auth", "machines", "pair", "challenge"],
        );
        let challenge: Challenge = read_success(with_json(start, &payload)?).await?;
        check_challenge(
            &server,
            installation,
            &challenge,
            "machine_pair",
            "POST /v1/auth/machines/pair",
        )?;
        if challenge.approval_id != Some(approval) {
            return Err(Error::Protocol("machine pairing approval mismatch"));
        }
        let challenge_id = challenge.envelope.challenge_id;
        let issuer = challenge.envelope.issuer_id.clone();
        let generation = challenge.envelope.issuer_generation.clone();
        let (command_id, signature) = key.sign(challenge.envelope)?;
        let mut payload = payload;
        payload["challenge_id"] = json!(challenge_id);
        payload["command_id"] = json!(command_id);
        payload["signature"] = json!(signature);
        let finish = server.request(Method::POST, &["v1", "auth", "machines", "pair"]);
        let finish = with_json(finish, &payload)?;
        before_finish(command_id)?;
        let credentials: Credentials = read_success(finish).await?;
        credentials.validate(Audience::Machine, Some((&issuer, &generation)))?;
        Ok(Self {
            server,
            installation,
            key,
            credentials: Some(credentials),
            host: None,
        })
    }

    /// Resume credentials restored by a trusted supervisor for the same installation.
    pub fn resume(
        server: Server,
        credential_origin: &str,
        installation: Installation,
        key: Attestor,
        credentials: Value,
    ) -> Result<Self, Error> {
        server.check_origin(credential_origin)?;
        let credentials: Credentials = serde_json::from_value(credentials)
            .map_err(|_| Error::Invalid("invalid machine enrollment"))?;
        credentials.validate(Audience::Machine, None)?;
        Ok(Self {
            server,
            installation,
            key,
            credentials: Some(credentials),
            host: None,
        })
    }

    /// Set display metadata supplied by the trusted machine supervisor.
    pub fn set_host(&mut self, host: Option<&MachineHost>) -> Result<(), Error> {
        self.host = host.map(host_header).transpose()?;
        Ok(())
    }

    pub(super) fn report_host(&self, request: RequestBuilder) -> RequestBuilder {
        match &self.host {
            Some(host) => request.header(HOST_HEADER, host.clone()),
            None => request,
        }
    }

    pub fn origin(&self) -> &str {
        self.server.origin()
    }

    /// Transfer the machine-only credential to the trusted supervisor's
    /// protected enrollment store. Never send this down a conversation channel.
    pub fn machine_enrollment(&self) -> Result<Value, Error> {
        serde_json::to_value(self.credential()?)
            .map_err(|_| Error::Protocol("invalid machine enrollment"))
    }

    fn credential(&self) -> Result<&Credentials, Error> {
        self.credentials
            .as_ref()
            .ok_or(Error::Invalid("machine must re-enroll"))
    }

    fn post(&self, path: &[&str]) -> Result<RequestBuilder, Error> {
        self.machine_request(Method::POST, path)
    }

    fn machine_request(&self, method: Method, path: &[&str]) -> Result<RequestBuilder, Error> {
        let access = bearer("machine", "access", &self.credential()?.access_token)?;
        Ok(self
            .server
            .request(method, path)
            .header(header::AUTHORIZATION, access))
    }

    /// The verifier checks the live native binding at both HTTPS requests.
    pub(crate) async fn enroll(
        &self,
        binding: &BrokerBinding,
        check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> std::io::Result<Option<Value>>>,
    ) -> Result<Enrollment, Error> {
        binding
            .validate()
            .map_err(|_| Error::Invalid("invalid broker binding"))?;
        let value =
            serde_json::to_value(binding).map_err(|_| Error::Invalid("invalid broker binding"))?;
        let start = self.post(&["v1", "auth", "agents", "challenge"])?;
        let start = with_json(start, &value)?;
        check.verify().await?;
        let challenge: Challenge = read_success(start).await?;
        check_challenge(
            &self.server,
            self.installation,
            &challenge,
            "agent_enroll",
            "POST /v1/auth/agents/enroll",
        )?;
        let machine = self.credential()?;
        if challenge.approval_id.is_some()
            || challenge.envelope.issuer_id != machine.issuer_id
            || challenge.envelope.issuer_generation != machine.issuer_generation
        {
            return Err(Error::Protocol(
                "agent challenge has a different machine binding",
            ));
        }
        let id = challenge.envelope.challenge_id;
        let (command_id, signature) = self.key.sign(challenge.envelope)?;
        let finish = self.agent_enrollment(&json!({
            "challenge_id": id, "command_id": command_id, "binding": value, "signature": signature
        }))?;
        check.verify().await?;
        let credentials = read_success(finish).await?;
        self.enrollment(credentials, binding, None)
    }

    fn agent_enrollment(&self, body: &Value) -> Result<RequestBuilder, Error> {
        let finish = self.post(&["v1", "auth", "agents", "enroll"])?;
        with_json(self.report_host(finish), body)
    }

    fn enrollment(
        &self,
        credentials: Credentials,
        binding: &BrokerBinding,
        expected: Option<(&str, &str)>,
    ) -> Result<Enrollment, Error> {
        credentials.validate(Audience::Agent, expected)?;
        Ok(Enrollment {
            session: self
                .server
                .session(self.origin(), &credentials.access_token)?,
            expires_at: Instant::now() + Duration::from_secs(credentials.expires_in),
            issuer_id: credentials.issuer_id,
            generation: credentials.issuer_generation,
            refresh: Some(credentials.refresh_token),
            binding: binding.clone(),
        })
    }

    /// Single-flight rotation. A failed finish disables reuse of the old refresh token.
    pub async fn refresh(&mut self) -> Result<(), Error> {
        let credentials = self.credential()?;
        let (finish, body) = self
            .refresh_request(
                "machine",
                &credentials.issuer_id,
                &credentials.issuer_generation,
                &credentials.refresh_token,
                None,
            )
            .await?;
        let previous = self.credentials.take().expect("active credential");
        let next: Credentials = read_success(with_json(self.report_host(finish), &body)?).await?;
        next.validate(
            Audience::Machine,
            Some((&previous.issuer_id, &previous.issuer_generation)),
        )?;
        self.credentials = Some(next);
        Ok(())
    }

    pub(crate) async fn refresh_session(
        &self,
        enrollment: &mut Enrollment,
        binding: &BrokerBinding,
        check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> std::io::Result<Option<Value>>>,
    ) -> Result<(), Error> {
        self.server.check_origin(enrollment.session.origin())?;
        if &enrollment.binding != binding {
            return Err(Error::Invalid(
                "current verification changed the broker binding",
            ));
        }
        let token = enrollment
            .refresh
            .as_deref()
            .ok_or(Error::Invalid("session must re-enroll"))?;
        check.verify().await?;
        let (finish, body) = self
            .refresh_request(
                "agent",
                &enrollment.issuer_id,
                &enrollment.generation,
                token,
                Some(binding),
            )
            .await?;
        let finish = with_json(finish, &body)?;
        check.verify().await?;
        enrollment.refresh = None;
        let next = read_success(finish).await?;
        *enrollment = self.enrollment(
            next,
            binding,
            Some((&enrollment.issuer_id, &enrollment.generation)),
        )?;
        Ok(())
    }

    pub fn update_machine_credentials(&mut self, current_credentials: Value) -> Result<(), Error> {
        // The supervisor owns machine rotation. Do not consume its refresh token.
        let previous = self.credential()?;
        let credentials: Credentials = serde_json::from_value(current_credentials)
            .map_err(|_| Error::Invalid("invalid current machine credentials"))?;
        credentials.validate(
            Audience::Machine,
            Some((&previous.issuer_id, &previous.issuer_generation)),
        )?;
        self.credentials = Some(credentials);
        Ok(())
    }

    pub(crate) async fn recover_session(
        &mut self,
        enrollment: &mut Enrollment,
        binding: &BrokerBinding,
        current_credentials: Value,
        check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> std::io::Result<Option<Value>>>,
    ) -> Result<(), Error> {
        if &enrollment.binding != binding {
            return Err(Error::Invalid(
                "current verification changed the broker binding",
            ));
        }
        self.update_machine_credentials(current_credentials)?;
        let next = self.enroll(binding, check).await?;
        if next.issuer_id != enrollment.issuer_id {
            return Err(Error::Protocol(
                "fresh enrollment changed the verified session",
            ));
        }
        *enrollment = next;
        Ok(())
    }

    async fn refresh_request(
        &self,
        audience: &str,
        issuer: &str,
        generation: &str,
        refresh: &str,
        binding: Option<&BrokerBinding>,
    ) -> Result<(RequestBuilder, Value), Error> {
        let token = bearer(audience, "refresh", refresh)?;
        let request = self
            .server
            .request(Method::POST, &["v1", "auth", "token", "challenge"])
            .header(header::AUTHORIZATION, token.clone());
        let challenge: Challenge = read_success(request).await?;
        check_challenge(
            &self.server,
            self.installation,
            &challenge,
            "token_refresh",
            "POST /v1/auth/token/refresh",
        )?;
        if challenge.approval_id.is_some()
            || challenge.envelope.issuer_id != issuer
            || challenge.envelope.issuer_generation != generation
        {
            return Err(Error::Protocol("refresh challenge binding mismatch"));
        }
        let id = challenge.envelope.challenge_id;
        let (command_id, signature) = self.key.sign(challenge.envelope)?;
        let request = self
            .server
            .request(Method::POST, &["v1", "auth", "token", "refresh"])
            .header(header::AUTHORIZATION, token);
        Ok((
            request,
            json!({"challenge_id":id, "command_id":command_id, "signature":signature, "binding":binding}),
        ))
    }

    pub async fn observations(&self, body: Value) -> Result<Value, Error> {
        self.host_post(&["v1", "host", "observations"], &body).await
    }

    pub async fn lease(&self, body: Value) -> Result<Value, Error> {
        self.host_post(&["v1", "host", "deliveries", "lease"], &body)
            .await
    }

    pub async fn delivery_result(&self, delivery_id: &str, body: Value) -> Result<Value, Error> {
        safe_segment(delivery_id)?;
        self.host_post(&["v1", "host", "deliveries", delivery_id, "result"], &body)
            .await
    }

    async fn host_post(&self, route: &[&str], body: &Value) -> Result<Value, Error> {
        if !body.is_object() {
            return Err(Error::Invalid("expected machine route arguments"));
        }
        read_reply(with_json(self.post(route)?, body)?).await
    }
}

fn host_header(host: &MachineHost) -> Result<header::HeaderValue, Error> {
    let invalid = Error::Invalid("invalid machine host report");
    let value = host.to_report_header().map_err(|_| invalid.clone())?;
    let mut header = header::HeaderValue::from_str(&value).map_err(|_| invalid)?;
    header.set_sensitive(true);
    Ok(header)
}

fn check_challenge(
    server: &Server,
    installation: Installation,
    challenge: &Challenge,
    purpose: &str,
    method: &str,
) -> Result<(), Error> {
    let envelope = &challenge.envelope;
    server.check_origin(&envelope.origin)?;
    if !installation.accepts_challenge(envelope, purpose, method) {
        return Err(Error::Protocol("authentication challenge binding mismatch"));
    }
    Ok(())
}

impl From<AttestationError> for Error {
    fn from(error: AttestationError) -> Self {
        match error {
            AttestationError::Invalid(message) => Self::Invalid(message),
            AttestationError::Protocol(message) => Self::Protocol(message),
        }
    }
}
