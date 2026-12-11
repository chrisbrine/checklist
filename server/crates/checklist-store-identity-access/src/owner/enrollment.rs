use super::*;

impl IdentityService {
    pub async fn approve_enrollment(
        &self,
        access: &str,
        signed: Mutation<'_>,
        target: EnrollmentTarget,
        machine: Option<MachineApproval>,
        purpose: EnrollmentPurpose,
    ) -> Result<(Receipt, Option<ApprovedEnrollment>), AuthError> {
        let method = enrollment_method(purpose)?;
        let args = json!({"purpose":purpose,"target":target,"machine":machine});
        let issued = Arc::new(Mutex::new(None));
        let service = self.credentials.clone();
        let primary = self.primary.identity();
        let pending = issued.clone();
        let receipt = self
            .submit_owner(
                access,
                signed.owner_command(method, &args),
                move |db, owner| {
                    let service = service.clone();
                    let pending = pending.clone();
                    let target = target.clone();
                    let machine = machine.clone();
                    Box::pin(async move {
                        let epoch = check_identity(db, primary, Some(Lane::Write))
                            .await?
                            .authority_epoch;
                        let approved = service
                            .create_approval(
                                db,
                                checklist_store_identity::pairing::CreateApproval {
                                    epoch,
                                    purpose,
                                    target,
                                    machine,
                                    approving_owner: Some(owner.into_approval_owner()?),
                                },
                            )
                            .await?;
                        let id = approved.approval_id;
                        *pending.lock().map_err(|_| Error::Conflict)? = Some(approved);
                        Ok(success(json!({"approval_id": id})))
                    })
                },
            )
            .await?;
        let mut issued = issued
            .lock()
            .map_err(|_| Error::receipt_unavailable(&receipt.command_id, Error::Conflict))?
            .take();
        // A cancelled transaction attempt can have generated an unused code.
        // Publish a code only when its exact non-secret locator committed.
        if let Some(approved) = &issued
            && !matches!(&receipt.outcome, ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(data)))
                if data.get("approval_id") == Some(&json!(&approved.approval_id)))
        {
            issued = None;
        }
        Ok((receipt, issued))
    }

    pub async fn revoke_issuer(
        &self,
        access: &str,
        signed: Mutation<'_>,
        issuer: &str,
    ) -> Result<Receipt, AuthError> {
        let args = json!({"issuer_id": issuer});
        let issuer = issuer.to_owned();
        let target = issuer.clone();
        let fences = Arc::new(Mutex::new(None));
        let apply_fences = fences.clone();
        self.submit_owner_with_preparation(
            access,
            signed.owner_command("POST /v1/auth/issuers/{id}/revoke", &args),
            Some(Preparation::RevokeIssuer(&target, &fences)),
            move |db, owner| {
                let issuer = issuer.clone();
                let fences = apply_fences.clone();
                Box::pin(async move { apply_issuer_revocation(db, &issuer, owner, &fences).await })
            },
        )
        .await
    }

    pub async fn revoke_grant(
        &self,
        access: &str,
        signed: Mutation<'_>,
        project: &str,
        issuer: &str,
    ) -> Result<Receipt, AuthError> {
        let args = json!({"project_id": project, "issuer_id": issuer});
        let mut command = signed.owner_command(
            "POST /v1/auth/project-grants/{project_id}/{issuer_id}/revoke",
            &args,
        );
        command.project = Some(project);
        let project = project.to_owned();
        let issuer = issuer.to_owned();
        self.submit_owner(access, command, move |db, _| {
            let issuer = issuer.clone();
            let project = project.clone();
            Box::pin(async move { apply_grant_revocation(db, &project, &issuer).await })
        })
        .await
    }
}

async fn apply_issuer_revocation(
    db: &mut PgConnection,
    issuer: &str,
    owner: VerifiedOwner,
    fences: &Mutex<Option<triages::SessionWorkFences>>,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    let fences = fences
        .lock()
        .map_err(|_| Error::Conflict)?
        .take()
        .ok_or(Error::Conflict)?;
    let target = live_issuer(db, issuer, true).await?;
    let changed = sqlx::query!(
        "UPDATE checklist.issuer_bindings SET generation=generation+1,revoked_at=clock_timestamp()
                 WHERE id=$1 AND generation=$2 AND revoked_at IS NULL",
        issuer,
        target.generation,
    )
    .execute(&mut *db)
    .await?
    .rows_affected();
    if changed != 1 {
        return Err(Error::Unauthorized);
    }
    revoke_keys_and_families(db, issuer).await?;
    let mut work = success(json!({"issuer_id": issuer}));
    if target.kind == Audience::Agent.issuer_kind() {
        sqlx::query!(
                    "UPDATE checklist.sessions
                     SET authorization_generation=authorization_generation+1,revision=revision+1,state='fenced'
                     WHERE id=$1",
                    issuer,
                ).execute(&mut *db).await?;
        work.events = triages::reconcile_session_authority(
            db,
            &fences,
            triages::WorkAttribution {
                principal: owner.principal(),
                session: None,
                owner_proof: Some(owner.proof_id()),
            },
            triages::SessionAuthorityChange::IssuerRevoked,
        )
        .await?;
    }
    Ok(work)
}

async fn apply_grant_revocation(
    db: &mut PgConnection,
    project: &str,
    issuer: &str,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    let changed = sqlx::query!(
        "UPDATE checklist.project_grants SET generation=generation+1,revoked_at=clock_timestamp()
                 WHERE project_id=$1 AND issuer_id=$2 AND revoked_at IS NULL",
        project,
        issuer,
    )
    .execute(db)
    .await?
    .rows_affected();
    if changed != 1 {
        return Err(Error::Unauthorized);
    }
    Ok(success(json!({"project_id":project,"issuer_id":issuer})))
}

fn enrollment_method(purpose: EnrollmentPurpose) -> Result<&'static str, Error> {
    Ok(match purpose {
        EnrollmentPurpose::AdditionalOwner => "POST /v1/auth/owner/enrollments",
        EnrollmentPurpose::MachineEnroll => "POST /v1/auth/machines/enrollments",
        EnrollmentPurpose::MachineKeyRotation | EnrollmentPurpose::OwnerKeyRotation => {
            "POST /v1/auth/issuers/{id}/key-approvals"
        }
        EnrollmentPurpose::FirstOwner | EnrollmentPurpose::BrowserGatewayEnroll => {
            return Err(Error::Unauthorized);
        }
    })
}
