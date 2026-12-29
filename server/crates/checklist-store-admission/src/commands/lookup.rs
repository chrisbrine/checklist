use super::journal::{
    command_row, is_legacy, legacy_row, legacy_status, lock_removal, project_receipt,
};
use super::{
    Access, Authorize, Caller, CommandId, CommandScope, IssuerKind, Receipt, check_caller,
};
use crate::RemovalScope;
use checklist_store_core::Error;
use sqlx::PgConnection;
use uuid::Uuid;

pub struct StatusLookup<'a> {
    pub authority_epoch: i64,
    pub caller: Caller<'a>,
    pub scope: CommandScope<'a>,
    pub id: CommandId,
}

#[derive(Clone)]
pub struct CommandAddress {
    pub method: String,
    pub project: Option<String>,
    pub command_id: String,
    pub operation_id: Option<Uuid>,
}

#[derive(Clone, Copy)]
pub enum AddressLocator {
    Command(CommandId),
    Operation(Uuid),
}

pub async fn lock_store_removal(db: &mut PgConnection) -> Result<(), Error> {
    lock_removal(db, RemovalScope::Store, None, false).await?;
    Ok(())
}

pub async fn lock_project_removal(db: &mut PgConnection, project: &str) -> Result<(), Error> {
    lock_removal(db, RemovalScope::Project, Some(project), false).await?;
    Ok(())
}

pub(super) async fn lock_status_removal(
    db: &mut PgConnection,
    project: Option<&str>,
) -> Result<(), Error> {
    lock_store_removal(db).await?;
    if let Some(project) = project {
        lock_project_removal(db, project).await?;
    }
    Ok(())
}

pub async fn read_status_in_tx(
    db: &mut PgConnection,
    lookup: StatusLookup<'_>,
    policy: &impl Authorize,
) -> Result<(Receipt, bool), Error> {
    let StatusLookup {
        authority_epoch,
        caller,
        scope,
        id,
    } = lookup;
    let canonical = id.to_string();
    let grant_scope = scope.grant_scope();
    check_caller(db, authority_epoch, caller, grant_scope).await?;
    if let Some(method) = scope.designated_method() {
        policy
            .authorize(db, caller, grant_scope, Access::Receipt { method })
            .await?;
    }
    let (legacy, row) = load_status_row(db, caller, scope.project(), id, &canonical).await?;
    let method = row.method()?;
    authorize_status_method(db, caller, scope, policy, method).await?;
    let receipt = project_status_row(db, legacy, caller, &canonical, row).await?;
    Ok((receipt, legacy))
}

async fn load_status_row(
    db: &mut PgConnection,
    caller: Caller<'_>,
    project: Option<&str>,
    id: CommandId,
    canonical: &str,
) -> Result<(bool, super::CommandRow), Error> {
    let legacy = is_legacy(db, id).await?;
    let row = if legacy {
        legacy_row(db, caller.principal(), canonical, project).await?
    } else {
        command_row(db, caller.principal(), canonical).await?
    }
    .filter(|row| row.project_id.as_deref() == project)
    .ok_or(Error::NotFound)?;
    Ok((legacy, row))
}

async fn project_status_row(
    db: &mut PgConnection,
    legacy: bool,
    caller: Caller<'_>,
    canonical: &str,
    row: super::CommandRow,
) -> Result<Receipt, Error> {
    if legacy {
        return legacy_status(row);
    }
    project_receipt(db, row)
        .await
        .map_err(|error| committed_receipt_error(caller, canonical, error))
}

async fn authorize_status_method(
    db: &mut PgConnection,
    caller: Caller<'_>,
    scope: CommandScope<'_>,
    policy: &impl Authorize,
    method: &str,
) -> Result<(), Error> {
    match scope.designated_method() {
        Some(bound) if bound != method => return Err(Error::NotFound),
        Some(_) => {
            scope
                .check_designation(db, caller, Access::Receipt { method })
                .await?
        }
        None => {
            policy
                .authorize(db, caller, scope.grant_scope(), Access::Receipt { method })
                .await?
        }
    }
    Ok(())
}

pub(super) fn committed_receipt_error(caller: Caller<'_>, id: &str, error: Error) -> Error {
    if !matches!(error, Error::ResultExpired)
        && matches!(
            caller,
            Caller::Issuer {
                kind: IssuerKind::OwnerDevice | IssuerKind::BrowserReader,
                ..
            }
        )
    {
        Error::receipt_unavailable(id, error)
    } else {
        error
    }
}

pub fn status_commit_error(legacy: bool, caller: Caller<'_>, id: &str, error: Error) -> Error {
    if legacy {
        error
    } else {
        committed_receipt_error(caller, id, error)
    }
}

pub async fn find_command_address(
    db: &mut PgConnection,
    principal: &str,
    locator: AddressLocator,
) -> Result<CommandAddress, Error> {
    let row: Option<(String, Option<String>, String, Option<Uuid>)> = match locator {
        AddressLocator::Command(id) => sqlx::query_as(
            "SELECT method,project_id::text AS project,command_id::text,
                  (SELECT o.id FROM checklist.operations o WHERE o.principal=c.principal
                    AND o.command_id=c.command_id AND o.project_id IS NOT DISTINCT FROM c.project_id) AS operation_id
             FROM checklist.commands c WHERE principal=$1 AND command_id=$2 AND method IS NOT NULL",
        )
        .bind(principal)
        .bind(id.to_string())
        .fetch_optional(db)
        .await?,
        AddressLocator::Operation(id) => sqlx::query_as(
            "SELECT method,project_id::text AS project,command_id::text,id AS operation_id
             FROM checklist.operations WHERE principal=$1 AND id=$2",
        )
        .bind(principal)
        .bind(id)
        .fetch_optional(db)
        .await?,
    };
    let (method, project, command_id, operation_id) = row.ok_or(Error::NotFound)?;
    Ok(CommandAddress {
        method,
        project,
        command_id,
        operation_id,
    })
}

pub async fn owner_owns_command(
    db: &mut PgConnection,
    (principal, device_id): (&str, &str),
    id: CommandId,
    project: Option<&str>,
    incarnation: Uuid,
) -> Result<bool, Error> {
    let found: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM checklist.commands c
         WHERE c.principal=$1 AND c.command_id=$2 AND c.project_id IS NOT DISTINCT FROM $3
           AND $4=(SELECT p.device_id FROM checklist.owner_proofs p
                   WHERE p.principal=c.principal AND p.command_id=$5 AND p.incarnation=$6
                   ORDER BY p.admitted_at LIMIT 1))",
    )
    .bind(principal)
    .bind(id.to_string())
    .bind(project)
    .bind(device_id)
    .bind(id.as_uuid())
    .bind(incarnation)
    .fetch_one(db)
    .await?;
    Ok(found)
}
