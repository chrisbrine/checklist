use super::Fixture;
use checklist_domain::identity::{
    Audience, BrokerBinding, Digest, EnrollmentTarget, Envelope, KeyPurpose, PublicKey, Signature,
    encode_secret,
};
use checklist_store_admission::Admission;
use checklist_store_identity::{
    ApprovedEnrollment, Credentials, PairFinish, PairStart, owner::OwnerHeaders,
};
use checklist_store_runtime::identity::{IdentityService, Mutation};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING as SIGN_ALG, EcdsaKeyPair, KeyPair};
use serde_json::{Value, json};
use uuid::Uuid;

pub struct Key(EcdsaKeyPair);

impl Default for Key {
    fn default() -> Self {
        Self::new()
    }
}

impl Key {
    pub fn new() -> Self {
        Self::new_with_pkcs8().0
    }

    pub(crate) fn new_with_pkcs8() -> (Self, Vec<u8>) {
        let doc = EcdsaKeyPair::generate_pkcs8(&SIGN_ALG, &SystemRandom::new()).expect("test key");
        let bytes = doc.as_ref().to_vec();
        (Self::from_pkcs8(&bytes), bytes)
    }

    pub fn from_pkcs8(bytes: &[u8]) -> Self {
        Self(
            EcdsaKeyPair::from_pkcs8(&SIGN_ALG, bytes, &SystemRandom::new()).expect("test keypair"),
        )
    }

    pub fn public(&self) -> PublicKey {
        PublicKey::from_sec1(self.0.public_key().as_ref()).expect("uncompressed software P-256 key")
    }

    pub fn target(&self, issuer: &str, purpose: KeyPurpose) -> EnrollmentTarget {
        let fingerprint = self.public().fingerprint();
        EnrollmentTarget {
            issuer_id: issuer.to_owned(),
            fingerprint,
            generation: None,
            purpose,
        }
    }

    pub fn sign(&self, envelope: &Envelope) -> Signature {
        Signature::parse(&self.wire_signature(envelope)).expect("test signature format")
    }

    pub fn wire_signature(&self, envelope: &Envelope) -> String {
        self.sign_bytes(&envelope.message().expect("canonical message"))
    }

    pub fn sign_bytes(&self, bytes: &[u8]) -> String {
        let sig = self.0.sign(&SystemRandom::new(), bytes).unwrap();
        encode_secret(sig.as_ref())
    }
}

pub fn pair_start(approved: &ApprovedEnrollment, key: &Key) -> PairStart {
    PairStart {
        approval_id: approved.approval_id,
        code: approved.code.clone(),
        public_key: key.public(),
    }
}

pub fn pair_finish(approved: &ApprovedEnrollment, key: &Key, envelope: &Envelope) -> PairFinish {
    PairFinish {
        approval_id: approved.approval_id,
        code: approved.code.clone(),
        public_key: key.public(),
        challenge_id: envelope.challenge_id,
        command_id: envelope.command_id,
        signature: key.sign(envelope),
    }
}

pub async fn pair(
    s: &IdentityService,
    a: Audience,
    p: &ApprovedEnrollment,
    k: &Key,
) -> Credentials {
    let start = pair_start(p, k);
    let mut e = s.pair_challenge(a, start).await.unwrap().envelope;
    e.command_id = Uuid::new_v4();
    s.finish_pair(a, pair_finish(p, k, &e)).await.unwrap()
}

pub struct Signed {
    admission: Admission,
    command_id: String,
    pub headers: OwnerHeaders,
}

impl Signed {
    pub fn mutation(&self) -> Mutation<'_> {
        Mutation {
            command_id: &self.command_id,
            admission: Some(self.admission.proof()),
            signature: Some(&self.headers),
        }
    }
}

/// Attach signed owner command admission and device signature headers to a reqwest builder.
pub fn apply_signed_headers(
    request: reqwest::RequestBuilder,
    signed: &Signed,
) -> reqwest::RequestBuilder {
    let mutation = signed.mutation();
    let challenge = signed.headers.challenge_id.to_string();
    let signature = encode_secret(signed.headers.signature.as_bytes());
    [
        ("checklist-command-id", mutation.command_id),
        ("checklist-command-admission", mutation.admission.unwrap()),
        ("checklist-device-id", signed.headers.device_id.as_str()),
        ("checklist-challenge-id", challenge.as_str()),
        ("checklist-signature", signature.as_str()),
    ]
    .into_iter()
    .fold(request, |req, (name, value)| req.header(name, value))
}

pub async fn sign_command(f: &Fixture, m: &str, p: Option<&str>, a: &Value) -> Signed {
    sign_command_as(&f.service, &f.owner, &f.owner_key, m, p, a).await
}

pub async fn sign_command_as(
    service: &IdentityService,
    owner: &Credentials,
    key: &Key,
    method: &str,
    project: Option<&str>,
    args: &Value,
) -> Signed {
    let tok = &owner.access_token;
    let adm = service.mint(tok, Audience::Owner).await.unwrap();
    let digest = command_digest(method, project, args);
    let cid = adm.command_id.as_uuid();
    let challenge = service.owner_challenge(tok, method, project, cid, digest);
    let env = challenge.await.unwrap().envelope;
    let headers = OwnerHeaders {
        device_id: owner.issuer_id.clone(),
        challenge_id: env.challenge_id,
        signature: key.sign(&env),
    };
    Signed {
        command_id: adm.command_id.to_string(),
        admission: adm,
        headers,
    }
}

pub fn command_digest(method: &str, project: Option<&str>, args: &Value) -> Digest {
    Digest::canonical(&json!({"method":method,"project_id":project,"args":args}))
        .expect("logical fixture digest")
}

pub fn native_binding() -> BrokerBinding {
    BrokerBinding {
        provider: "codex".to_owned(),
        native_installation: "supervised-provider".to_owned(),
        conversation: "conversation-1".to_owned(),
        subagent: None,
        parent_session: None,
        workspace_id: "approved-root".to_owned(),
        root_ref: "fixture-root-ref".to_owned(),
        root_fingerprint: Digest::hash(b"approved-root"),
        binding_scope: "fixture-namespace".to_owned(),
        roles: ["worker", "orchestrator"].map(str::to_owned).into(),
        capabilities: ["settings_read", "settings_write", "human_request_answer"]
            .map(str::to_owned)
            .into(),
    }
}
