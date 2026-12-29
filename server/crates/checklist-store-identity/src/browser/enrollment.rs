mod activation;
use activation::{activate_reader, approve_target};

use super::{BrowserGrant, BrowserPeer, check_challenge_session, scope};
use crate::challenges::{ChallengeSpec, consume};
use crate::{
    ApprovedEnrollment, Challenge, Credentials, CredentialsStore, OperatorAuthority, json, now,
    secret, stored,
};
use crate::{Error, OffsetDateTime, PgConnection, Serialize, Value};
use checklist_domain::identity::{
    Audience, Digest, EnrollmentPurpose, KeyPurpose, Origin, PublicKey, Signature,
    browser_issuer_valid, browser_login_valid, decode_secret, encode_secret,
};
use checklist_store_core::Lane;
use serde::Deserialize;
use time::Duration;
use uuid::Uuid;

const ENROLL: &str = "browser_gateway_enroll";
const PAIR: &str = "browser_gateway_pair";
const FINISH: &str = "POST /v1/auth/browser/pair/finish";
const SIGNING: KeyPurpose = KeyPurpose::BrowserGatewaySigning;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserApproval {
    pub issuer_id: String,
    pub login: String,
    web_origin: String,
    pub fingerprint: Digest,
    #[serde(default)]
    pub projects: Vec<BrowserGrant>,
    pub reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserPairStart {
    pub approval_id: Uuid,
    pub code: String,
    pub issuer_id: String,
    pub public_key: PublicKey,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserPairFinish {
    pub approval_id: Uuid,
    pub code: String,
    pub issuer_id: String,
    pub public_key: PublicKey,
    pub challenge_id: Uuid,
    pub command_id: Uuid,
    pub signature: Signature,
}

#[derive(Deserialize, Serialize)]
struct Approval {
    request: BrowserApproval,
    server_id: Uuid,
    incarnation: Uuid,
    authority_epoch: i64,
    approval_id: Uuid,
    purpose: EnrollmentPurpose,
    operator_uid: u32,
}

#[derive(sqlx::FromRow)]
struct StoredApproval {
    verifier: Vec<u8>,
    verifier_version: i32,
    authorized_scope: Value,
    approval_binding: Vec<u8>,
    target_key_fingerprint: Vec<u8>,
    expires_at: OffsetDateTime,
}

impl CredentialsStore {
    pub async fn approve_browser_reader(
        &self,
        operator: &OperatorAuthority,
        mut request: BrowserApproval,
        origin: &Origin,
    ) -> Result<ApprovedEnrollment, Error> {
        self.require_operator(operator)?;
        validate_approval_request(&request, origin)?;
        scope::check_reason(&request.reason)?;
        // Per-project browser grants are retired (CL-1032); ignore any legacy list.
        request.projects.clear();
        let (mut tx, installation) = self.primary.begin(Lane::Write).await?;
        approve_target(&mut tx, &request).await?;
        let id = Uuid::new_v4();
        let code = secret()?;
        let identity = self.primary.identity();
        let approval = Approval {
            request,
            server_id: identity.server_id,
            incarnation: identity.incarnation,
            authority_epoch: installation.authority_epoch,
            approval_id: id,
            purpose: EnrollmentPurpose::BrowserGatewayEnroll,
            operator_uid: 0,
        };
        self.persist_browser_approval(&mut tx, &approval, &code)
            .await?;
        checklist_store_core::mark_semantic(&mut tx).await?;
        tx.commit().await?;
        Ok(ApprovedEnrollment {
            approval_id: id,
            code: encode_secret(&code),
        })
    }

    async fn persist_browser_approval(
        &self,
        db: &mut PgConnection,
        approval: &Approval,
        code: &[u8; 32],
    ) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO checklist.auth_enrollments
             (id,purpose,verifier,verifier_version,authorized_scope,target_key_fingerprint,
              target_key_purpose,approval_binding,authority_epoch,expires_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,date_trunc('second',clock_timestamp())+interval '10 minutes')",
        )
        .bind(approval.approval_id)
        .bind(ENROLL)
        .bind(self.seal(ENROLL, approval.approval_id, code))
        .bind(self.key_version)
        .bind(json(approval)?)
        .bind(approval.request.fingerprint.as_bytes())
        .bind(SIGNING.as_str())
        .bind(Digest::canonical(approval)?.as_bytes())
        .bind(approval.authority_epoch)
        .execute(db)
        .await?;
        Ok(())
    }

    pub async fn browser_pair_challenge(
        &self,
        request: BrowserPairStart,
        peer: BrowserPeer<'_>,
    ) -> Result<Challenge, Error> {
        let (mut tx, installation) = self.primary.begin(Lane::Write).await?;
        let (approval, expires) = self
            .browser_approval(&mut tx, installation.authority_epoch, &request, &peer)
            .await?;
        let issued = now(&mut tx).await?;
        let spec = pair_spec(&approval, expires.min(issued + Duration::minutes(2)))?;
        let challenge = self.new_browser_challenge(&mut tx, spec, &peer).await?;
        tx.commit().await?;
        Ok(challenge)
    }

    pub async fn browser_pair_finish(
        &self,
        request: BrowserPairFinish,
        peer: BrowserPeer<'_>,
    ) -> Result<Credentials, Error> {
        let proof = PairProof {
            challenge_id: request.challenge_id,
            command_id: request.command_id,
            signature: request.signature,
        };
        let start = BrowserPairStart {
            approval_id: request.approval_id,
            code: request.code,
            issuer_id: request.issuer_id,
            public_key: request.public_key,
        };
        let (mut tx, installation) = self.primary.begin(Lane::Write).await?;
        let epoch = installation.authority_epoch;
        let (approval, expires) = self.browser_approval(&mut tx, epoch, &start, &peer).await?;
        let spec = pair_spec(&approval, expires)?;
        self.verify_pair_proof(&mut tx, &spec, &peer, &start.public_key, &proof)
            .await?;
        consume(&mut tx, proof.challenge_id).await?;
        activate_reader(&mut tx, &approval, start.public_key).await?;
        let credentials = self
            .issue_family(&mut tx, epoch, Audience::Browser, &start.issuer_id, 1)
            .await?;
        checklist_store_core::mark_semantic(&mut tx).await?;
        tx.commit().await?;
        Ok(credentials)
    }

    async fn verify_pair_proof(
        &self,
        db: &mut PgConnection,
        spec: &ChallengeSpec<'_>,
        peer: &BrowserPeer<'_>,
        key: &PublicKey,
        proof: &PairProof,
    ) -> Result<(), Error> {
        let row = self
            .challenge_row(db, proof.challenge_id, spec.epoch, None)
            .await?;
        check_challenge_session(db, proof.challenge_id, peer).await?;
        let envelope = self.bound_envelope(&row, proof.challenge_id, spec, proof.command_id)?;
        key.verify(&envelope, &proof.signature)
            .map_err(|_| Error::Unauthorized)
    }

    async fn browser_approval(
        &self,
        db: &mut PgConnection,
        epoch: i64,
        request: &BrowserPairStart,
        peer: &BrowserPeer<'_>,
    ) -> Result<(Approval, OffsetDateTime), Error> {
        peer.validate()?;
        let row: StoredApproval = sqlx::query_as(
            "SELECT verifier::bytea,verifier_version,authorized_scope::jsonb,approval_binding::bytea,
                    target_key_fingerprint::bytea,expires_at FROM checklist.auth_enrollments
             WHERE id=$1 AND authority_epoch=$2 AND purpose=$3 AND target_key_purpose=$4
               AND used_at IS NULL AND expires_at>clock_timestamp() FOR UPDATE",
        )
        .bind(request.approval_id)
        .bind(epoch)
        .bind(ENROLL)
        .bind(SIGNING.as_str())
        .fetch_optional(db)
        .await?
        .ok_or(Error::Unauthorized)?;
        let approval: Approval = stored(row.authorized_scope)?;
        let identity = self.primary.identity();
        if !approval.matches_context(identity, epoch, request, peer)
            || row.target_key_fingerprint != approval.request.fingerprint.as_bytes()
            || row.approval_binding != Digest::canonical(&approval)?.as_bytes()
        {
            return Err(Error::Unauthorized);
        }
        self.check_verifier(
            ENROLL,
            request.approval_id,
            &decode_secret(&request.code).map_err(|_| Error::Unauthorized)?,
            row.verifier_version,
            &row.verifier,
        )?;
        Ok((approval, row.expires_at))
    }
}

struct PairProof {
    challenge_id: Uuid,
    command_id: Uuid,
    signature: Signature,
}

impl Approval {
    fn matches_context(
        &self,
        identity: checklist_store_core::Identity,
        epoch: i64,
        request: &BrowserPairStart,
        peer: &BrowserPeer<'_>,
    ) -> bool {
        self.approval_id == request.approval_id
            && self.server_id == identity.server_id
            && self.incarnation == identity.incarnation
            && self.authority_epoch == epoch
            && self.purpose == EnrollmentPurpose::BrowserGatewayEnroll
            && self.request.issuer_id == request.issuer_id
            && self.request.login == peer.login
            && self.request.web_origin == peer.origin
            && self.request.fingerprint == request.public_key.fingerprint()
    }
}

fn validate_approval_request(request: &BrowserApproval, origin: &Origin) -> Result<(), Error> {
    if !browser_issuer_valid(&request.issuer_id)
        || !browser_login_valid(&request.login)
        || request.web_origin != origin.as_str()
    {
        return Err(Error::InvalidInput);
    }
    Ok(())
}

fn pair_spec<'a>(
    approval: &'a Approval,
    expires: OffsetDateTime,
) -> Result<ChallengeSpec<'a>, Error> {
    Ok(ChallengeSpec {
        epoch: approval.authority_epoch,
        issuer_id: &approval.request.issuer_id,
        issuer_exists: false,
        generation: 1,
        purpose: PAIR,
        method: FINISH,
        project: None,
        grant_generation: None,
        command_id: None,
        digest: Digest::canonical(approval)?,
        enrollment: Some((approval.approval_id, ENROLL)),
        expires,
    })
}
