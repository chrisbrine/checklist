use super::challenges::{ChallengeSpec, MACHINE_PAIR, OWNER_PAIR, consume};
use super::{
    Challenge, Credentials, IdentityService, OperatorAuthority, json, now, secret, stored,
};
use crate::base::{Error, Lane};
use checklist_domain::identity::{
    Audience, Digest, EnrollmentPurpose as Purpose, EnrollmentTarget, KeyPurpose, MachineApproval,
    PublicKey, Signature, decode_secret, encode_secret,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgConnection;
use time::{Duration, OffsetDateTime};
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
pub(super) struct ApprovalOwner {
    pub issuer_id: String,
    pub generation: i64,
}

pub(super) struct LiveIssuer {
    pub principal: String,
    pub generation: i64,
    pub kind: String,
}

impl IdentityService {
    /// Initial setup runs only through the local operator channel after independently
    /// confirming the displayed owner signing fingerprint.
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
        let (mut tx, installation) = self.store.begin(Lane::Write).await?;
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
                installation.authority_epoch,
                Purpose::FirstOwner,
                target,
                None,
                None,
            )
            .await?;
        crate::base::mark_semantic(&mut tx).await?;
        tx.commit().await?;
        Ok(approval)
    }

    pub(super) async fn create_approval(
        &self,
        db: &mut PgConnection,
        epoch: i64,
        purpose: Purpose,
        target: EnrollmentTarget,
        machine: Option<MachineApproval>,
        approving_owner: Option<ApprovalOwner>,
    ) -> Result<ApprovedEnrollment, Error> {
        target.validate(purpose)?;
        if purpose.audience() == Audience::Machine && target.issuer_id == "unknown" {
            return Err(Error::InvalidInput);
        }
        if approving_owner.is_none() != (purpose == Purpose::FirstOwner) {
            return Err(Error::Unauthorized);
        }
        let audience = purpose.audience();
        let (principal, generation) = if purpose.successor() {
            let issuer = live_issuer(db, &target.issuer_id, false).await?;
            if issuer.kind != audience.issuer_kind() {
                return Err(Error::Unauthorized);
            }
            if machine.is_some() {
                return Err(Error::InvalidInput);
            }
            let successor = issuer.generation.checked_add(1).ok_or(Error::Conflict)?;
            if target.generation.as_deref() != Some(successor.to_string().as_str()) {
                return Err(Error::Unauthorized);
            }
            (issuer.principal, successor)
        } else if audience == Audience::Owner {
            if machine.is_some() {
                return Err(Error::InvalidInput);
            }
            let state = owner_state(db).await?;
            if state.initialized == (purpose == Purpose::FirstOwner) {
                return Err(Error::Unauthorized);
            }
            (state.principal, 1)
        } else {
            machine.as_ref().ok_or(Error::InvalidInput)?.validate()?;
            (format!("machine:{}", target.issuer_id), 1)
        };
        if !checklist_domain::identity::identifier_valid(&principal) {
            return Err(Error::InvalidInput);
        }
        let id = Uuid::new_v4();
        let code = secret()?;
        let verifier = self.seal(purpose.as_str(), id, &code);
        let key_version = self.key_version;
        let identity = self.store.identity();
        let binding = ApprovalBinding {
            purpose,
            target,
            target_generation: generation,
            principal,
            machine,
            audience,
            server_id: identity.server_id,
            incarnation: identity.incarnation,
            origin: self.origin.as_str().to_owned(),
            approval_id: id,
            authority_epoch: epoch,
            approving_owner,
        };
        let digest = Digest::canonical(&binding)?;
        let scope = json(&binding)?;
        sqlx::query!(
            "INSERT INTO checklist.auth_enrollments
             (id,purpose,verifier,verifier_version,authorized_scope,target_key_fingerprint,
              target_key_purpose,approval_binding,authority_epoch,expires_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,date_trunc('second',clock_timestamp())+interval '10 minutes')",
            id, purpose.as_str(), verifier, key_version, scope, &binding.target.fingerprint.as_bytes()[..],
            binding.target.purpose.as_str(), &digest.as_bytes()[..], epoch,
        ).execute(db).await?;
        Ok(ApprovedEnrollment {
            approval_id: id,
            code: encode_secret(&code),
        })
    }

    pub async fn pair_challenge(
        &self,
        audience: Audience,
        request: PairStart,
    ) -> Result<Challenge, Error> {
        let (mut tx, installation) = self.store.begin(Lane::Write).await?;
        let (binding, expires) = self
            .approval(
                &mut tx,
                installation.authority_epoch,
                audience,
                request.approval_id,
                &request.code,
                request.public_key,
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
        let (mut tx, installation) = self.store.begin(Lane::Write).await?;
        let (binding, expires) = self
            .approval(
                &mut tx,
                installation.authority_epoch,
                audience,
                request.approval_id,
                &request.code,
                request.public_key,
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
        let consumed = sqlx::query!(
            "UPDATE checklist.auth_enrollments SET used_at=clock_timestamp()
             WHERE id=$1 AND used_at IS NULL AND expires_at > clock_timestamp()",
            request.approval_id,
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if consumed != 1 {
            return Err(Error::Unauthorized);
        }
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
        crate::base::mark_semantic(&mut tx).await?;
        tx.commit().await?;
        Ok(result)
    }

    async fn approval(
        &self,
        db: &mut PgConnection,
        epoch: i64,
        audience: Audience,
        id: Uuid,
        code: &str,
        key: PublicKey,
    ) -> Result<(ApprovalBinding, OffsetDateTime), Error> {
        if audience == Audience::Agent {
            return Err(Error::Unauthorized);
        }
        let row = sqlx::query_as!(
            StoredEnrollment,
            r#"SELECT verifier::bytea AS "verifier!", verifier_version,
                      authorized_scope::jsonb AS "authorized_scope!",
                      approval_binding::bytea AS "approval_binding!",
                      target_key_fingerprint::bytea AS "target_key_fingerprint!",
                      target_key_purpose, expires_at
               FROM checklist.auth_enrollments
               WHERE id=$1 AND authority_epoch=$2 AND used_at IS NULL AND expires_at > clock_timestamp()
               FOR UPDATE"#,
            id, epoch,
        ).fetch_optional(&mut *db).await?.ok_or(Error::Unauthorized)?;
        let binding: ApprovalBinding = stored(row.authorized_scope)?;
        let identity = self.store.identity();
        if binding.audience != audience
            || binding.incarnation != identity.incarnation
            || binding.server_id != identity.server_id
            || binding.origin != self.origin.as_str()
            || binding.approval_id != id
            || binding.authority_epoch != epoch
            || row.target_key_fingerprint != key.fingerprint().as_bytes()
            || row.target_key_fingerprint != binding.target.fingerprint.as_bytes()
            || row.target_key_purpose != binding.target.purpose.as_str()
            || row.approval_binding != Digest::canonical(&binding)?.as_bytes()
            || binding.approving_owner.is_none() != (binding.purpose == Purpose::FirstOwner)
        {
            return Err(Error::Unauthorized);
        }
        self.check_verifier(
            binding.purpose.as_str(),
            id,
            &decode_secret(code).map_err(|_| Error::Unauthorized)?,
            row.verifier_version,
            &row.verifier,
        )?;
        // Lock the target and approver in issuer order when both are needed.
        let approver_first = binding.approving_owner.as_ref().is_some_and(|owner| {
            !binding.purpose.successor() || owner.issuer_id < binding.target.issuer_id
        });
        if approver_first {
            check_approving_owner(db, binding.approving_owner.as_ref()).await?;
        }
        if binding.purpose.successor() {
            let prior = live_issuer(db, &binding.target.issuer_id, true).await?;
            if prior.generation.checked_add(1) != Some(binding.target_generation)
                || prior.kind != audience.issuer_kind()
                || prior.principal != binding.principal
            {
                return Err(Error::Unauthorized);
            }
        }
        if !approver_first {
            check_approving_owner(db, binding.approving_owner.as_ref()).await?;
        }
        if audience == Audience::Owner && !binding.purpose.successor() {
            let owner = owner_state(db).await?;
            if owner.principal != binding.principal
                || owner.initialized == (binding.purpose == Purpose::FirstOwner)
            {
                return Err(Error::Unauthorized);
            }
        }
        Ok((binding, row.expires_at))
    }
}

async fn check_approving_owner(
    db: &mut PgConnection,
    owner: Option<&ApprovalOwner>,
) -> Result<(), Error> {
    if let Some(owner) = owner {
        let issuer = live_issuer(db, &owner.issuer_id, false).await?;
        if issuer.kind != Audience::Owner.issuer_kind() || issuer.generation != owner.generation {
            return Err(Error::Unauthorized);
        }
    }
    Ok(())
}

fn pair_spec(
    binding: &ApprovalBinding,
    expires: OffsetDateTime,
) -> Result<ChallengeSpec<'_>, Error> {
    let (purpose, method) = match binding.audience {
        Audience::Machine => (MACHINE_PAIR, "POST /v1/auth/machines/pair"),
        Audience::Owner => (OWNER_PAIR, "POST /v1/auth/owner/pair/finish"),
        Audience::Agent => return Err(Error::Unauthorized),
    };
    Ok(ChallengeSpec {
        epoch: binding.authority_epoch,
        issuer_id: &binding.target.issuer_id,
        issuer_exists: binding.purpose.successor(),
        generation: binding.target_generation,
        purpose,
        method,
        project: None,
        grant_generation: None,
        command_id: None,
        digest: Digest::canonical(binding)?,
        enrollment: Some((binding.approval_id, binding.purpose.as_str())),
        expires,
    })
}

async fn activate(
    db: &mut PgConnection,
    binding: &ApprovalBinding,
    key: PublicKey,
) -> Result<(), Error> {
    let target = &binding.target;
    // This singleton serializes fingerprint registration across all issuers.
    let state = owner_state(db).await?;
    if binding.purpose.successor() {
        let prior = live_issuer(db, &target.issuer_id, true).await?;
        if prior.generation.checked_add(1) != Some(binding.target_generation)
            || prior.kind != binding.audience.issuer_kind()
            || prior.principal != binding.principal
        {
            return Err(Error::Unauthorized);
        }
        let signing_key = if target.purpose == KeyPurpose::OwnerTransport {
            Some(
                current_key(
                    db,
                    &target.issuer_id,
                    prior.generation,
                    KeyPurpose::OwnerSigning,
                )
                .await?,
            )
        } else {
            None
        };
        revoke_keys_and_families(db, &target.issuer_id).await?;
        let primary_key = signing_key.unwrap_or(key);
        sqlx::query!(
            "UPDATE checklist.issuer_bindings SET generation=$2, public_key=$3 WHERE id=$1",
            &target.issuer_id,
            binding.target_generation,
            &primary_key.as_bytes()[..],
        )
        .execute(&mut *db)
        .await?;
        if let Some(signing_key) = signing_key {
            install_key(
                db,
                &state,
                &target.issuer_id,
                binding.target_generation,
                KeyPurpose::OwnerSigning,
                signing_key,
            )
            .await?;
        }
    } else {
        if binding.audience == Audience::Owner {
            let count = sqlx::query_scalar!(
                r#"SELECT count(*) AS "count!" FROM checklist.issuer_bindings
                   WHERE kind='owner_device' AND revoked_at IS NULL"#,
            )
            .fetch_one(&mut *db)
            .await?;
            if count >= 8 || (count != 0 && binding.purpose == Purpose::FirstOwner) {
                return Err(Error::Conflict);
            }
        }
        insert_issuer(
            db,
            &target.issuer_id,
            &binding.principal,
            binding.audience,
            Some(key),
        )
        .await?;
        if binding.purpose == Purpose::FirstOwner {
            sqlx::query!("UPDATE checklist.identity_owner_state SET initialized=true")
                .execute(&mut *db)
                .await?;
        }
        if binding.audience == Audience::Owner {
            inherit_owner_grants(db, &target.issuer_id, &binding.principal).await?;
        }
    }
    install_key(
        db,
        &state,
        &target.issuer_id,
        binding.target_generation,
        target.purpose,
        key,
    )
    .await?;
    if let Some(machine) = &binding.machine {
        super::broker::install_machine(db, &target.issuer_id, machine).await?;
    }
    Ok(())
}

pub(super) async fn insert_issuer(
    db: &mut PgConnection,
    id: &str,
    principal: &str,
    audience: Audience,
    key: Option<PublicKey>,
) -> Result<(), Error> {
    let affected =
        sqlx::query!(
        "INSERT INTO checklist.issuer_bindings(id,principal,kind,generation,public_key,created_at)
         VALUES ($1,$2,$3,1,$4,clock_timestamp()) ON CONFLICT DO NOTHING",
        id, principal, audience.issuer_kind(), key.as_ref().map(|key| &key.as_bytes()[..]),
    )
        .execute(db)
        .await?
        .rows_affected();
    if affected != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

pub(super) async fn install_key(
    db: &mut PgConnection,
    owner: &OwnerState,
    id: &str,
    generation: i64,
    purpose: KeyPurpose,
    key: PublicKey,
) -> Result<(), Error> {
    let fingerprint = key.fingerprint();
    if PublicKey::from_sec1(&owner.recovery_public_key)?.fingerprint() == fingerprint {
        return Err(Error::Unauthorized);
    }
    check_key_purpose(db, fingerprint, Some(purpose.as_str())).await?;
    sqlx::query!(
        "INSERT INTO checklist.issuer_keys(issuer_id,generation,purpose,public_key,fingerprint)
         VALUES ($1,$2,$3,$4,$5)",
        id,
        generation,
        purpose.as_str(),
        &key.as_bytes()[..],
        &fingerprint.as_bytes()[..],
    )
    .execute(db)
    .await?;
    Ok(())
}

async fn check_key_purpose(
    db: &mut PgConnection,
    fingerprint: Digest,
    matching_purpose: Option<&str>,
) -> Result<(), Error> {
    let conflicts = sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT FROM checklist.issuer_keys
            WHERE fingerprint=$1 AND ($2::text IS NULL OR purpose<>$2)) AS "conflicts!""#,
        &fingerprint.as_bytes()[..],
        matching_purpose,
    )
    .fetch_one(db)
    .await?;
    if conflicts {
        return Err(Error::Unauthorized);
    }
    Ok(())
}

pub(super) async fn current_key(
    db: &mut PgConnection,
    id: &str,
    generation: i64,
    purpose: KeyPurpose,
) -> Result<PublicKey, Error> {
    let key = sqlx::query_scalar!(
        "SELECT public_key FROM checklist.issuer_keys WHERE issuer_id=$1 AND generation=$2
         AND purpose=$3 AND revoked_at IS NULL FOR SHARE",
        id,
        generation,
        purpose.as_str(),
    )
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unauthorized)?;
    PublicKey::from_sec1(&key).map_err(|_| Error::Conflict)
}

pub(super) async fn live_issuer(
    db: &mut PgConnection,
    id: &str,
    exclusive: bool,
) -> Result<LiveIssuer, Error> {
    let row = if exclusive {
        sqlx::query_as!(
            LiveIssuer,
            r#"SELECT principal::text AS "principal!",generation::bigint AS "generation!",kind
               FROM checklist.issuer_bindings WHERE id=$1 AND revoked_at IS NULL FOR UPDATE"#,
            id,
        )
        .fetch_optional(db)
        .await?
    } else {
        sqlx::query_as!(
            LiveIssuer,
            r#"SELECT principal::text AS "principal!",generation::bigint AS "generation!",kind
               FROM checklist.issuer_bindings WHERE id=$1 AND revoked_at IS NULL FOR SHARE"#,
            id,
        )
        .fetch_optional(db)
        .await?
    };
    row.ok_or(Error::Unauthorized)
}

pub(super) async fn revoke_keys_and_families(db: &mut PgConnection, id: &str) -> Result<(), Error> {
    sqlx::query!(
        "UPDATE checklist.issuer_keys SET revoked_at=clock_timestamp()
         WHERE issuer_id=$1 AND revoked_at IS NULL",
        id,
    )
    .execute(&mut *db)
    .await?;
    revoke_families(db, id).await
}

pub(super) async fn revoke_families(db: &mut PgConnection, id: &str) -> Result<(), Error> {
    sqlx::query!(
        "UPDATE checklist.identity_token_families SET revoked_at=clock_timestamp()
         WHERE issuer_id=$1 AND revoked_at IS NULL",
        id,
    )
    .execute(db)
    .await?;
    Ok(())
}

pub(super) struct OwnerState {
    pub principal: String,
    pub initialized: bool,
    pub recovery_public_key: Vec<u8>,
}

pub(super) async fn owner_state(db: &mut PgConnection) -> Result<OwnerState, Error> {
    sqlx::query_as!(
        OwnerState,
        r#"SELECT principal::text AS "principal!",initialized,recovery_public_key
           FROM checklist.identity_owner_state FOR UPDATE"#,
    )
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unauthorized)
}

/// Project grants belong to the approved owner principal. A new device copies
/// only still-current explicit project scope recorded for that principal.
pub(super) async fn inherit_owner_grants(
    db: &mut PgConnection,
    device: &str,
    principal: &str,
) -> Result<(), Error> {
    sqlx::query!(
        "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities)
         SELECT DISTINCT ON (g.project_id) g.project_id,$1::text,1,g.capabilities
           FROM checklist.project_grants g JOIN checklist.issuer_bindings i ON i.id=g.issuer_id
          WHERE i.kind='owner_device' AND i.principal=$2 AND i.id<>$1 AND g.revoked_at IS NULL
          ORDER BY g.project_id,g.generation DESC,i.id
         ON CONFLICT DO NOTHING",
        device,
        principal,
    )
    .execute(db)
    .await?;
    Ok(())
}
