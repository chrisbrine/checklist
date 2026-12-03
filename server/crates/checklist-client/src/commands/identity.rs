use super::{Error, Server, Session, bearer, read_reply, read_success, safe_segment, with_json};
pub use checklist_domain::identity::BrokerBinding;
use checklist_domain::identity::{
    Audience, Digest, Envelope, PublicKey, WorkspaceSetup, PROJECT_SETUP, PROJECT_SETUP_METHOD,
    decode_secret, encode_secret,
};
use reqwest::{Method, RequestBuilder, header};
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Independently approved identity of the installation at the selected origin.
#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Installation {
    pub server_id: Uuid,
    pub incarnation: Uuid,
}

pub struct Attestor(EcdsaKeyPair);

impl Attestor {
    pub fn from_pkcs8(bytes: &[u8]) -> Result<Self, Error> {
        EcdsaKeyPair::from_pkcs8(
            &ECDSA_P256_SHA256_FIXED_SIGNING,
            bytes,
            &SystemRandom::new(),
        )
        .map(Self)
        .map_err(|_| Error::Invalid("invalid machine attestor"))
    }

    pub fn fingerprint(&self) -> Digest {
        self.public_key().fingerprint()
    }

    fn public_key(&self) -> PublicKey {
        PublicKey::from_sec1(self.0.public_key().as_ref()).expect("P-256 public key")
    }

    fn sign(&self, mut envelope: Envelope) -> Result<(Uuid, String), Error> {
        if !envelope.command_id.is_nil() {
            return Err(Error::Protocol(
                "unexpected command ID in authentication challenge",
            ));
        }
        envelope.command_id = Uuid::new_v4();
        Ok((envelope.command_id, self.sign_envelope(&envelope)?))
    }

    fn sign_envelope(&self, envelope: &Envelope) -> Result<String, Error> {
        let message = envelope
            .message()
            .map_err(|_| Error::Protocol("invalid challenge"))?;
        let signature = self
            .0
            .sign(&SystemRandom::new(), &message)
            .map_err(|_| Error::Invalid("machine attestation failed"))?;
        Ok(encode_secret(signature.as_ref()))
    }
}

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
}

pub struct Enrollment {
    pub session: Session,
    pub expires_at: Instant,
    issuer_id: String,
    generation: String,
    refresh: Option<String>,
    pub(crate) binding: BrokerBinding,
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
        let credentials: Credentials = read_success(with_json(finish, &payload)?).await?;
        credentials.validate(Audience::Machine, Some((&issuer, &generation)))?;
        Ok(Self {
            server,
            installation,
            key,
            credentials: Some(credentials),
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
        })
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
        let access = bearer("machine", "access", &self.credential()?.access_token)?;
        Ok(self
            .server
            .request(Method::POST, path)
            .header(header::AUTHORIZATION, access))
    }

    /// Call only with a binding just verified by the trusted provider supervisor.
    pub async fn enroll(&self, binding: &BrokerBinding) -> Result<Enrollment, Error> {
        binding
            .validate()
            .map_err(|_| Error::Invalid("invalid broker binding"))?;
        let value =
            serde_json::to_value(binding).map_err(|_| Error::Invalid("invalid broker binding"))?;
        let start = self.post(&["v1", "auth", "agents", "challenge"])?;
        let challenge: Challenge = read_success(with_json(start, &value)?).await?;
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
        let finish = self.post(&["v1", "auth", "agents", "enroll"])?;
        let credentials: Credentials = read_success(with_json(finish, &json!({
            "challenge_id": id, "command_id": command_id, "binding": value, "signature": signature
        }))?).await?;
        self.enrollment(credentials, binding, None)
    }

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
    ) -> Result<(Value, Enrollment), Error> {
        #[derive(Deserialize)]
        struct ResultBody {
            project: Value,
            credentials: Credentials,
        }
        let envelope = self
            .project_setup_challenge(setup, Some(arguments), command_id)
            .await?;
        let signature = self.key.sign_envelope(&envelope)?;
        let finish = self.post(&["v1", "auth", "agents", "enroll"])?;
        let result: ResultBody = read_success(with_json(
            finish,
            &json!({
                "setup": setup, "arguments": arguments, "challenge_id": envelope.challenge_id,
                "signature": signature,
            }),
        )?)
        .await?;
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
        let next: Credentials = read_success(with_json(finish, &body)?).await?;
        next.validate(
            Audience::Machine,
            Some((&previous.issuer_id, &previous.issuer_generation)),
        )?;
        self.credentials = Some(next);
        Ok(())
    }

    pub async fn refresh_session(
        &self,
        enrollment: &mut Enrollment,
        binding: &BrokerBinding,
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
        let (finish, body) = self
            .refresh_request(
                "agent",
                &enrollment.issuer_id,
                &enrollment.generation,
                token,
                Some(binding),
            )
            .await?;
        enrollment.refresh = None;
        let next = read_success(with_json(finish, &body)?).await?;
        *enrollment = self.enrollment(
            next,
            binding,
            Some((&enrollment.issuer_id, &enrollment.generation)),
        )?;
        Ok(())
    }

    pub(crate) async fn recover_session(
        &mut self,
        enrollment: &mut Enrollment,
        binding: &BrokerBinding,
        current_credentials: Value,
    ) -> Result<(), Error> {
        if &enrollment.binding != binding {
            return Err(Error::Invalid(
                "current verification changed the broker binding",
            ));
        }
        // The supervisor owns machine rotation. Do not consume its refresh token.
        let previous = self.credential()?;
        let credentials: Credentials = serde_json::from_value(current_credentials)
            .map_err(|_| Error::Invalid("invalid current machine credentials"))?;
        credentials.validate(
            Audience::Machine,
            Some((&previous.issuer_id, &previous.issuer_generation)),
        )?;
        self.credentials = Some(credentials);
        let next = self.enroll(binding).await?;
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

fn check_challenge(
    server: &Server,
    installation: Installation,
    challenge: &Challenge,
    purpose: &str,
    method: &str,
) -> Result<(), Error> {
    let envelope = &challenge.envelope;
    server.check_origin(&envelope.origin)?;
    if envelope.v != 1
        || envelope.server_id != installation.server_id
        || envelope.incarnation != installation.incarnation
        || envelope.purpose != purpose
        || envelope.method != method
        || envelope.project_id.is_some()
        || decode_secret::<32>(&envelope.challenge_nonce).is_err()
    {
        return Err(Error::Protocol("authentication challenge binding mismatch"));
    }
    Ok(())
}
