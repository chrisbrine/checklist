use checklist_store_admission::{Caller, IssuerKind, Scope, check_caller};
use checklist_store_core::{Error, Lane, Primary};
use checklist_store_identity::CredentialIdentity;
use sqlx::PgConnection;
pub async fn owner_read<T>(
    primary: &Primary,
    subject: &CredentialIdentity,
    read: impl for<'db> AsyncFnOnce(&'db mut PgConnection) -> Result<T, Error>,
) -> Result<T, Error> {
    let (mut db, current) = primary.begin(Lane::Snapshot).await?;
    check_caller(
        &mut db,
        current.authority_epoch,
        Caller::Issuer {
            id: subject.id.as_str(),
            principal: subject.principal.as_str(),
            generation: subject.generation,
            authority_epoch: subject.epoch,
            kind: IssuerKind::OwnerDevice,
        },
        Scope::Installation,
    )
    .await?;
    let data = read(&mut db).await?;
    db.commit().await.map_err(Error::from)?;
    Ok(data)
}
