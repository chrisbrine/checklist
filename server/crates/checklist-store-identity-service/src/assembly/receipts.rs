use super::*;
use checklist_store_admission::{ReceiptBody, ReceiptOutcome};
use checklist_store_native::attachment_recovery::{self, UploadIssuer};

#[derive(Eq, PartialEq)]
struct ReceiptScope {
    grants: Vec<(String, i64)>,
    designation: Option<(Uuid, i64)>,
}

impl ServiceRead<'_> {
    pub async fn receipt_address(
        &self,
        access: &str,
        locator: ReceiptLocator,
    ) -> Result<ReceiptAddress, AuthError> {
        let (mut tx, subject) = self.scoped_snapshot(access, audience(access)?).await?;
        let address =
            checklist_store_admission::find_command_address(&mut tx, &subject.principal, locator)
                .await?;
        tx.commit().await?;
        Ok(address)
    }

    /// Absent actions requests owner-only recovery of the admitted receipt ID.
    pub async fn receipt_response_coverage(
        &self,
        access: &str,
        address: &ReceiptAddress,
        actions: Option<&[AgentAction]>,
    ) -> Result<impl Eq + Send + Sync + use<>, AuthError> {
        let (mut tx, subject) = self.scoped_snapshot(access, audience(access)?).await?;
        let locator = ReceiptLocator::Command(address.command_id.parse()?);
        let current =
            checklist_store_admission::find_command_address(&mut tx, &subject.principal, locator)
                .await?;
        if current.project != address.project
            || current.method != address.method
            || current.operation_id != address.operation_id
        {
            return Err(Error::NotFound.into());
        }
        let coverage = match actions {
            Some(actions) => {
                self.receipt_scopes(&mut tx, &subject, address, actions)
                    .await?
            }
            None if subject.audience == Audience::Owner => Vec::new(),
            None => return Err(Error::Unauthorized.into()),
        };
        tx.commit().await?;
        if actions.is_none() {
            self.check_owner_recovery_error(access, address).await?;
        }
        Ok((
            subject.id,
            subject.principal,
            subject.generation,
            subject.epoch,
            coverage,
        ))
    }

    async fn check_owner_recovery_error(
        &self,
        access: &str,
        address: &ReceiptAddress,
    ) -> Result<(), AuthError> {
        let proved = self
            .credentials
            .owner_recovery_error(
                access,
                address.command_id.parse()?,
                address.project.as_deref(),
                None,
                Error::Unauthorized.into(),
            )
            .await;
        if !matches!(proved, AuthError::Store(Error::ReceiptUnavailable { .. })) {
            return Err(proved);
        }
        Ok(())
    }

    async fn receipt_scopes(
        &self,
        db: &mut PgConnection,
        subject: &CredentialIdentity,
        address: &ReceiptAddress,
        actions: &[AgentAction],
    ) -> Result<Vec<Option<ReceiptScope>>, AuthError> {
        if subject.audience == Audience::Owner {
            return Ok(vec![Some(
                self.authorize_receipt(db, subject, address, None).await?,
            )]);
        }
        let requires_all = matches!(address.method.as_str(), "group_edit" | "triage_save");
        let mut scopes = Vec::new();
        for &action in actions {
            match self
                .authorize_receipt(db, subject, address, Some(action))
                .await
            {
                Ok(scope) => scopes.push(Some(scope)),
                Err(AuthError::Store(Error::Unauthorized)) if !requires_all => scopes.push(None),
                Err(error) => return Err(error),
            }
        }
        if !scopes.iter().any(Option::is_some) {
            return Err(Error::Unauthorized.into());
        }
        Ok(scopes)
    }

    async fn authorize_receipt(
        &self,
        db: &mut PgConnection,
        subject: &CredentialIdentity,
        address: &ReceiptAddress,
        action: Option<AgentAction>,
    ) -> Result<ReceiptScope, AuthError> {
        if subject.audience == Audience::Agent {
            return authorize_agent_receipt(db, subject, address, action).await;
        }
        let grants = if address.project.is_none() {
            Vec::new()
        } else {
            grants(db, subject, address.project.as_deref(), action).await?
        };
        self.credentials
            .check_original_device(db, subject, address.command_id.parse()?)
            .await?;
        Ok(ReceiptScope {
            grants,
            designation: None,
        })
    }
}

async fn authorize_agent_receipt(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    address: &ReceiptAddress,
    action: Option<AgentAction>,
) -> Result<ReceiptScope, AuthError> {
    let act = action.ok_or(Error::Unauthorized)?;
    let Some(project) = address.project.as_deref() else {
        let (grants, designation) =
            authorization::agent_store_check_scope(db, subject, &address.method, act).await?;
        return Ok(ReceiptScope {
            grants,
            designation,
        });
    };
    if act.method == address.method && designated_request_method(act.method) {
        return authorize_agent_designated(db, subject, project, act).await;
    }
    let grants = grants(db, subject, Some(project), Some(act)).await?;
    Ok(ReceiptScope {
        grants,
        designation: None,
    })
}

pub(super) async fn hydrate_receipt_in_tx(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    address: &ReceiptAddress,
    receipt: &mut checklist_store_admission::Receipt,
) -> Result<(Option<&'static str>, Option<Value>), AuthError> {
    if receipt.command_id != address.command_id {
        return Err(Error::Conflict.into());
    }
    checklist_store_media_decisions::check_deletion_projection(
        db,
        &subject.principal,
        &address.command_id,
    )
    .await?;
    if address.method == "media_round_delete"
        && let ReceiptOutcome::Operation(operation) = &receipt.outcome
        && checklist_store_admission::is_pending_operation(receipt)
    {
        let wait = deletion_wait(
            db,
            operation.id,
            address.project.as_deref().ok_or(Error::Conflict)?,
        )
        .await?;
        return Ok((wait, None));
    }
    if let Some(body) = checklist_store_admission::receipt_body_mut(receipt) {
        checklist_store_admission::hydrate_receipt_payload(db, &subject.principal, address, body)
            .await?;
        project_body(db, address, body).await?;
    }
    let issuer = UploadIssuer {
        principal: &subject.principal,
        id: &subject.id,
        generation: subject.generation,
        epoch: subject.epoch,
    };
    let recovery = attachment_recovery::project(db, &issuer, address, receipt).await?;
    Ok((None, recovery))
}

async fn authorize_agent_designated(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    project: &str,
    action: AgentAction,
) -> Result<ReceiptScope, AuthError> {
    let observed = agent_scope(db, subject, project, action).await?;
    let scope = observed.bind(project, action.method);
    check_agent_project(db, subject, scope.grant_scope(), action).await?;
    scope
        .check_designation(
            db,
            caller(subject),
            Access::Receipt {
                method: action.method,
            },
        )
        .await?;
    let (grants, designation) = match observed {
        AgentScope::Project(g) => (vec![(project.to_owned(), g)], None),
        AgentScope::Designated(c, g) => (vec![(c.home_project, g)], Some((c.id, c.generation))),
    };
    Ok(ReceiptScope {
        grants,
        designation,
    })
}

fn map_deletion_fault(error: checklist_store_media_decisions::Fault) -> AuthError {
    match error {
        checklist_store_media_decisions::Fault::Auth(error) => error,
        checklist_store_media_decisions::Fault::Rule(..) => Error::ResultExpired.into(),
    }
}

async fn project_body(
    db: &mut PgConnection,
    address: &ReceiptAddress,
    body: &mut ReceiptBody,
) -> Result<(), AuthError> {
    let (ReceiptBody::Inline(data), Some(project)) = (body, address.project.as_deref()) else {
        return Ok(());
    };
    match address.method.as_str() {
        "media_round_delete" => {
            *data = checklist_store_media_decisions::project_deletion_result(
                db,
                project,
                std::mem::take(data),
            )
            .await
            .map_err(map_deletion_fault)?;
        }
        "task_purge" => project_purge_receipt(db, project, data).await?,
        _ => (),
    }
    Ok(())
}
