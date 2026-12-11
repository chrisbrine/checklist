use super::*;

pub struct CreateApproval {
    pub epoch: i64,
    pub purpose: Purpose,
    pub target: EnrollmentTarget,
    pub machine: Option<MachineApproval>,
    pub approving_owner: Option<ApprovalOwner>,
}

pub(super) struct ApprovalInput<'a> {
    pub epoch: i64,
    pub audience: Audience,
    pub id: Uuid,
    pub code: &'a str,
    pub key: PublicKey,
}

struct ApprovalMetadata<'a> {
    fingerprint: &'a [u8],
    purpose: &'a str,
    digest: &'a [u8],
}

impl CredentialsStore {
    pub async fn create_approval(
        &self,
        db: &mut PgConnection,
        request: CreateApproval,
    ) -> Result<ApprovedEnrollment, Error> {
        let CreateApproval {
            epoch,
            purpose,
            target,
            machine,
            approving_owner,
        } = request;
        if purpose == Purpose::BrowserGatewayEnroll {
            return Err(Error::Unauthorized);
        }
        target.validate(purpose)?;
        if purpose.audience() == Audience::Machine && target.issuer_id == "unknown" {
            return Err(Error::InvalidInput);
        }
        if approving_owner.is_none() != (purpose == Purpose::FirstOwner) {
            return Err(Error::Unauthorized);
        }
        let audience = purpose.audience();
        let (principal, generation) =
            approval_identity(db, purpose, &target, machine.as_ref()).await?;
        let id = Uuid::new_v4();
        let code = secret()?;
        let verifier = self.seal(purpose.as_str(), id, &code);
        let key_version = self.key_version;
        let identity = self.primary.identity();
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
        persist_approval(db, &binding, verifier, key_version).await?;
        Ok(ApprovedEnrollment {
            approval_id: id,
            code: encode_secret(&code),
        })
    }

    pub(super) async fn approval(
        &self,
        db: &mut PgConnection,
        input: ApprovalInput<'_>,
    ) -> Result<(ApprovalBinding, OffsetDateTime), Error> {
        let ApprovalInput {
            epoch,
            audience,
            id,
            code,
            key: _,
        } = input;
        if matches!(audience, Audience::Agent | Audience::Browser) {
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
        self.check_approval_binding(
            &binding,
            &input,
            ApprovalMetadata {
                fingerprint: &row.target_key_fingerprint,
                purpose: &row.target_key_purpose,
                digest: &row.approval_binding,
            },
        )?;
        self.check_verifier(
            binding.purpose.as_str(),
            id,
            &decode_secret(code).map_err(|_| Error::Unauthorized)?,
            row.verifier_version,
            &row.verifier,
        )?;
        check_approval_authority(db, &binding, audience).await?;
        Ok((binding, row.expires_at))
    }

    fn check_approval_binding(
        &self,
        binding: &ApprovalBinding,
        input: &ApprovalInput<'_>,
        metadata: ApprovalMetadata<'_>,
    ) -> Result<(), Error> {
        let identity = self.primary.identity();
        if binding.audience != input.audience
            || binding.incarnation != identity.incarnation
            || binding.server_id != identity.server_id
            || binding.origin != self.origin.as_str()
            || binding.approval_id != input.id
            || binding.authority_epoch != input.epoch
            || metadata.fingerprint != input.key.fingerprint().as_bytes()
            || metadata.fingerprint != binding.target.fingerprint.as_bytes()
            || metadata.purpose != binding.target.purpose.as_str()
            || metadata.digest != Digest::canonical(&binding)?.as_bytes()
            || binding.approving_owner.is_none() != (binding.purpose == Purpose::FirstOwner)
        {
            return Err(Error::Unauthorized);
        }
        Ok(())
    }
}

async fn approval_identity(
    db: &mut PgConnection,
    purpose: Purpose,
    target: &EnrollmentTarget,
    machine: Option<&MachineApproval>,
) -> Result<(String, i64), Error> {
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
        machine.ok_or(Error::InvalidInput)?.validate()?;
        (format!("machine:{}", target.issuer_id), 1)
    };
    if !checklist_domain::identity::identifier_valid(&principal) {
        return Err(Error::InvalidInput);
    }
    Ok((principal, generation))
}

async fn persist_approval(
    db: &mut PgConnection,
    binding: &ApprovalBinding,
    verifier: Vec<u8>,
    key_version: i32,
) -> Result<(), Error> {
    let id = binding.approval_id;
    let purpose = binding.purpose;
    let epoch = binding.authority_epoch;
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
    Ok(())
}

async fn check_approval_authority(
    db: &mut PgConnection,
    binding: &ApprovalBinding,
    audience: Audience,
) -> Result<(), Error> {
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
    Ok(())
}
