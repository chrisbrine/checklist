use super::*;
use checklist_store_admission::{Operation, OperationState, ReceiptBody, ReceiptOutcome, Terminal};

#[derive(Eq, PartialEq)]
struct ReceiptScope {
    grants: Vec<(String, i64)>,
    designation: Option<(Uuid, i64)>,
}

impl ReadContext<'_> {
    pub async fn receipt_address(
        &self,
        access: &str,
        locator: ReceiptLocator,
    ) -> Result<ReceiptAddress, AuthError> {
        let (mut tx, subject) = self.scoped_snapshot(access, audience(access)?).await?;
        let address = find_receipt_address(&mut tx, &subject.principal, locator).await?;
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
        let current = find_receipt_address(&mut tx, &subject.principal, locator).await?;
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
        }
        Ok((
            subject.id,
            subject.principal,
            subject.generation,
            subject.epoch,
            coverage,
        ))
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
        if subject.audience == Audience::Agent
            && let (Some(project), Some(action)) = (address.project.as_deref(), action)
            && action.method == address.method
            && designated_request_method(action.method)
        {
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
                AgentScope::Project(generation) => (vec![(project.to_owned(), generation)], None),
                AgentScope::Designated(current, generation) => (
                    vec![(current.home_project, generation)],
                    Some((current.id, current.generation)),
                ),
            };
            return Ok(ReceiptScope {
                grants,
                designation,
            });
        }
        let grants = if subject.audience == Audience::Owner && address.project.is_none() {
            Vec::new()
        } else {
            grants(db, subject, address.project.as_deref(), action).await?
        };
        if subject.audience == Audience::Owner {
            self.credentials
                .check_original_device(db, subject, address.command_id.parse()?)
                .await?;
        }
        Ok(ReceiptScope {
            grants,
            designation: None,
        })
    }
}

pub(super) async fn hydrate_receipt_in_tx(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    address: &ReceiptAddress,
    receipt: &mut checklist_store_admission::Receipt,
) -> Result<Option<&'static str>, AuthError> {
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
        && matches!(
            operation.state,
            OperationState::Queued | OperationState::Running
        )
    {
        return Ok(deletion_wait(
            db,
            operation.id,
            address.project.as_deref().ok_or(Error::Conflict)?,
        )
        .await?);
    }
    hydrate_receipt_body(db, subject, address, receipt).await?;
    Ok(None)
}

pub(super) async fn find_receipt_address(
    db: &mut PgConnection,
    principal: &str,
    locator: ReceiptLocator,
) -> Result<ReceiptAddress, AuthError> {
    let mapped = match locator {
        ReceiptLocator::Command(id) => checklist_store_admission::AddressLocator::Command(id),
        ReceiptLocator::Operation(id) => checklist_store_admission::AddressLocator::Operation(id),
    };
    let found = checklist_store_admission::find_command_address(db, principal, mapped).await?;
    Ok(ReceiptAddress {
        method: found.method,
        project: found.project,
        command_id: found.command_id,
        operation_id: found.operation_id,
    })
}

fn receipt_body(receipt: &mut checklist_store_admission::Receipt) -> Option<&mut ReceiptBody> {
    match &mut receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(body))
        | ReceiptOutcome::Operation(Operation {
            state: OperationState::Succeeded(body),
            ..
        }) => Some(body),
        ReceiptOutcome::Terminal(Terminal::Failure { body, .. })
        | ReceiptOutcome::Operation(Operation {
            state: OperationState::Failed(Terminal::Failure { body, .. }),
            ..
        }) => body.as_mut(),
        _ => None,
    }
}

async fn hydrate_receipt_body(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    address: &ReceiptAddress,
    receipt: &mut checklist_store_admission::Receipt,
) -> Result<(), AuthError> {
    if let Some(body) = receipt_body(receipt) {
        hydrate_payload(db, subject, address, body).await?;
        project_body(db, address, body).await?;
    }
    Ok(())
}

async fn hydrate_payload(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    address: &ReceiptAddress,
    body: &mut ReceiptBody,
) -> Result<(), AuthError> {
    if let ReceiptBody::Payload(payload) = *body {
        let binding = checklist_store_admission::PayloadBinding {
            principal: &subject.principal,
            command_id: &address.command_id,
            project: address.project.as_deref(),
            method: &address.method,
            operation_id: address.operation_id,
        };
        *body = ReceiptBody::Inline(
            checklist_store_admission::read_live_command_payload(db, binding, payload).await?,
        );
    }
    Ok(())
}

async fn project_body(
    db: &mut PgConnection,
    address: &ReceiptAddress,
    body: &mut ReceiptBody,
) -> Result<(), AuthError> {
    if let (ReceiptBody::Inline(data), Some(project)) = (body, address.project.as_deref()) {
        match address.method.as_str() {
            "media_round_delete" => {
                *data = checklist_store_media_decisions::project_deletion_result(
                    db,
                    project,
                    std::mem::take(data),
                )
                .await
                .map_err(|error| match error {
                    checklist_store_media_decisions::Fault::Auth(error) => error,
                    checklist_store_media_decisions::Fault::Rule(..) => Error::ResultExpired.into(),
                })?;
            }
            "task_purge" => project_purge_receipt(db, project, data).await?,
            _ => (),
        }
    }
    Ok(())
}
