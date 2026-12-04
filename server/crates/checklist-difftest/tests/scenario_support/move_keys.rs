use checklist_store_records::importer::{
    CutoverApproval, IdentityLink, IndependentVerification, RestoreVerification, Signed, digest,
};
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair},
};
use sqlx::PgPool;

pub(super) async fn seed_issuer(
    pool: &PgPool,
    device: &str,
    principal: &str,
    kind: &str,
    key: &Key,
    purpose: &str,
) {
    sqlx::query(
        "WITH saved AS (INSERT INTO checklist.issuer_bindings(id,principal,kind,generation,created_at)
         VALUES ($1,$2,$3,$4,clock_timestamp()) RETURNING id)
         INSERT INTO checklist.issuer_keys (issuer_id,generation,purpose,public_key,fingerprint)
         SELECT id,$4,$5,$6,$7 FROM saved",
    ).bind(device).bind(principal).bind(kind).bind(1_i64).bind(purpose)
        .bind(key.public()).bind(&digest(key.public())[..]).execute(pool).await.unwrap();
}

pub(crate) struct Key(EcdsaKeyPair);

impl Key {
    pub(crate) fn new() -> Self {
        let random = SystemRandom::new();
        let bytes =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &random).unwrap();
        Self(
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, bytes.as_ref(), &random)
                .unwrap(),
        )
    }

    pub(crate) fn public(&self) -> &[u8] {
        self.0.public_key().as_ref()
    }

    // A Value bound selects the Serialize implementation without a direct
    // serde dependency in this gate's manifest.
    pub(crate) fn signature<T>(&self, purpose: &str, value: &T) -> Vec<u8>
    where
        for<'a> serde_json::Value: From<Proof<'a, T>>,
    {
        let body = serde_json::Value::from(Proof(value));
        let bytes = Signed::message(purpose, &body).unwrap();
        self.0
            .sign(&SystemRandom::new(), &bytes)
            .unwrap()
            .as_ref()
            .to_vec()
    }

    pub(crate) fn signed<T>(&self, purpose: &str, statement: T) -> Signed<T>
    where
        for<'a> serde_json::Value: From<Proof<'a, T>>,
    {
        let signature = self.signature(purpose, &statement);
        Signed {
            statement,
            signature,
        }
    }
}

pub struct Proof<'a, T>(&'a T);

impl From<Proof<'_, IdentityLink>> for serde_json::Value {
    fn from(proof: Proof<'_, IdentityLink>) -> Self {
        serde_json::to_value(proof.0).unwrap()
    }
}

impl From<Proof<'_, IndependentVerification>> for serde_json::Value {
    fn from(proof: Proof<'_, IndependentVerification>) -> Self {
        serde_json::to_value(proof.0).unwrap()
    }
}

impl From<Proof<'_, CutoverApproval>> for serde_json::Value {
    fn from(proof: Proof<'_, CutoverApproval>) -> Self {
        serde_json::to_value(proof.0).unwrap()
    }
}

impl From<Proof<'_, RestoreVerification>> for serde_json::Value {
    fn from(proof: Proof<'_, RestoreVerification>) -> Self {
        serde_json::to_value(proof.0).unwrap()
    }
}
