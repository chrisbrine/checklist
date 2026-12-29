mod activation;
mod approvals;
use activation::activate;
use approvals::ApprovalInput;
pub use approvals::CreateApproval;

mod enrollment;
mod issuers;

use enrollment::{check_approving_owner, pair_spec};
pub(crate) use issuers::check_key_purpose;

#[cfg(feature = "difftest-fixture")]
pub(crate) use issuers::OwnerState;
pub(crate) use issuers::{install_key, owner_state};

pub use issuers::{
    current_key, inherit_owner_grants, insert_issuer, live_issuer, revoke_families,
    revoke_keys_and_families,
};

#[cfg(feature = "difftest-fixture")]
use super::OperatorAuthority;
use super::challenges::consume;
use super::{Challenge, Credentials, CredentialsStore, json, now, secret, stored};
use super::{Error, OffsetDateTime, PgConnection, Serialize, Value};
use checklist_domain::identity::{
    Audience, Digest, EnrollmentPurpose as Purpose, EnrollmentTarget, KeyPurpose, MachineApproval,
    PublicKey, Signature, decode_secret, encode_secret,
};
use checklist_store_core::Lane;
use serde::Deserialize;
use time::Duration;
use uuid::Uuid;

#[derive(Serialize)]
pub struct ApprovedEnrollment {
    pub approval_id: Uuid,
    pub code: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairStart {
    pub approval_id: Uuid,
    pub code: String,
    pub public_key: PublicKey,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairFinish {
    pub approval_id: Uuid,
    pub code: String,
    pub public_key: PublicKey,
    pub challenge_id: Uuid,
    pub command_id: Uuid,
    pub signature: Signature,
}

struct StoredEnrollment {
    verifier: Vec<u8>,
    verifier_version: i32,
    authorized_scope: Value,
    approval_binding: Vec<u8>,
    target_key_fingerprint: Vec<u8>,
    target_key_purpose: String,
    expires_at: OffsetDateTime,
}

#[derive(Deserialize, Serialize)]
struct ApprovalBinding {
    purpose: Purpose,
    target: EnrollmentTarget,
    target_generation: i64,
    principal: String,
    machine: Option<MachineApproval>,
    audience: Audience,
    server_id: Uuid,
    incarnation: Uuid,
    origin: String,
    approval_id: Uuid,
    authority_epoch: i64,
    approving_owner: Option<ApprovalOwner>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct ApprovalOwner {
    pub issuer_id: String,
    pub generation: i64,
}

pub struct LiveIssuer {
    pub principal: String,
    pub generation: i64,
    pub kind: String,
}

impl CredentialsStore {
    /// Initial setup runs only through the local operator channel after independently
    /// confirming the displayed owner signing fingerprint.
    #[cfg(feature = "difftest-fixture")]
    pub async fn approve_first_owner(
        &self,
        operator: &OperatorAuthority,
        principal: &str,
        recovery_key: PublicKey,
        target: EnrollmentTarget,
    ) -> Result<ApprovedEnrollment, Error> {
        self.require_operator(operator)?;
        if !checklist_domain::identity::identifier_valid(principal) {
            return Err(Error::InvalidInput);
        }
        let (mut tx, installation) = self.primary.begin(Lane::Write).await?;
        sqlx::query!(
            "INSERT INTO checklist.identity_owner_state(principal,recovery_public_key)
             VALUES ($1,$2) ON CONFLICT DO NOTHING",
            principal,
            &recovery_key.as_bytes()[..],
        )
        .execute(&mut *tx)
        .await?;
        let state = owner_state(&mut tx).await?;
        if state.initialized
            || state.principal != principal
            || state.recovery_public_key != recovery_key.as_bytes()
            || target.fingerprint == recovery_key.fingerprint()
        {
            return Err(Error::Conflict);
        }
        check_key_purpose(&mut tx, recovery_key.fingerprint(), None).await?;
        let approval = self
            .create_approval(
                &mut tx,
                CreateApproval {
                    epoch: installation.authority_epoch,
                    purpose: Purpose::FirstOwner,
                    target,
                    machine: None,
                    approving_owner: None,
                },
            )
            .await?;
        checklist_store_core::mark_semantic(&mut tx).await?;
        tx.commit().await?;
        Ok(approval)
    }

    pub async fn pair_challenge(
        &self,
        audience: Audience,
        request: PairStart,
    ) -> Result<Challenge, Error> {
        let (mut tx, installation) = self.primary.begin(Lane::Write).await?;
        let (binding, expires) = self
            .approval(
                &mut tx,
                ApprovalInput {
                    epoch: installation.authority_epoch,
                    audience,
                    id: request.approval_id,
                    code: &request.code,
                    key: request.public_key,
                },
            )
            .await?;
        let timestamp = now(&mut tx).await?;
        let spec = pair_spec(&binding, expires.min(timestamp + Duration::seconds(120)))?;
        let challenge = self.new_challenge(&mut tx, spec).await?;
        tx.commit().await?;
        Ok(challenge)
    }

    pub async fn finish_pair(
        &self,
        audience: Audience,
        request: PairFinish,
    ) -> Result<Credentials, Error> {
        let (mut tx, installation) = self.primary.begin(Lane::Write).await?;
        lock_pair_grants(&mut tx, audience).await?;
        let (binding, expires) = self
            .approval(
                &mut tx,
                ApprovalInput {
                    epoch: installation.authority_epoch,
                    audience,
                    id: request.approval_id,
                    code: &request.code,
                    key: request.public_key,
                },
            )
            .await?;
        let spec = pair_spec(&binding, expires)?;
        let row = self
            .challenge_row(
                &mut tx,
                request.challenge_id,
                installation.authority_epoch,
                spec.issuer_exists.then_some(spec.issuer_id),
            )
            .await?;
        let envelope =
            self.bound_envelope(&row, request.challenge_id, &spec, request.command_id)?;
        request
            .public_key
            .verify(&envelope, &request.signature)
            .map_err(|_| Error::Unauthorized)?;
        consume(&mut tx, request.challenge_id).await?;
        consume_enrollment(&mut tx, request.approval_id).await?;
        activate(&mut tx, &binding, request.public_key).await?;
        let result = self
            .issue_family(
                &mut tx,
                installation.authority_epoch,
                audience,
                &binding.target.issuer_id,
                binding.target_generation,
            )
            .await?;
        checklist_store_core::mark_semantic(&mut tx).await?;
        tx.commit().await?;
        Ok(result)
    }
}

async fn lock_pair_grants(db: &mut PgConnection, audience: Audience) -> Result<(), Error> {
    if matches!(audience, Audience::Owner | Audience::Machine) {
        crate::broker::lock_container_project_grants(db).await?;
    }
    Ok(())
}

async fn consume_enrollment(db: &mut PgConnection, approval_id: Uuid) -> Result<(), Error> {
    let consumed = sqlx::query!(
        "UPDATE checklist.auth_enrollments SET used_at=clock_timestamp()
             WHERE id=$1 AND used_at IS NULL AND expires_at > clock_timestamp()",
        approval_id,
    )
    .execute(db)
    .await?
    .rows_affected();
    (consumed == 1).then_some(()).ok_or(Error::Unauthorized)
}
