use super::{IdentityService, Mutation, VerifiedOwner, live_issuer, success};
use checklist_domain::identity::{Audience, MachineHost, identifier_valid};
use checklist_store_admission::{CommandOutcome, Receipt, TransactionWork};
use checklist_store_core::{AuthError, Error};
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

const ASSOCIATE: &str = "POST /v1/auth/issuers/{issuer_id}/host";
const RENAME: &str = "POST /v1/auth/computers/{computer_id}/rename";

type Work = TransactionWork<CommandOutcome>;

impl IdentityService {
    pub async fn associate_host(
        &self,
        access: &str,
        signed: Mutation<'_>,
        issuer: &str,
        host: MachineHost,
    ) -> Result<Receipt, AuthError> {
        if !identifier_valid(issuer) {
            return Err(Error::InvalidInput.into());
        }
        host.validate().map_err(|_| Error::InvalidInput)?;
        let args = json!({"issuer_id":issuer,"host":host});
        let issuer = issuer.to_owned();
        self.submit_owner(
            access,
            signed.owner_command(ASSOCIATE, &args),
            move |db, owner| Box::pin(associate(db, owner, issuer.clone(), host.clone())),
        )
        .await
    }

    pub async fn rename_host(
        &self,
        access: &str,
        signed: Mutation<'_>,
        computer_id: Uuid,
        name: &str,
    ) -> Result<Receipt, AuthError> {
        if computer_id.is_nil() {
            return Err(Error::InvalidInput.into());
        }
        MachineHost::validate_name(name).map_err(|_| Error::InvalidInput)?;
        let args = json!({"computer_id":computer_id,"name":name});
        let name = name.to_owned();
        self.submit_owner(
            access,
            signed.owner_command(RENAME, &args),
            move |db, owner| Box::pin(rename(db, owner, computer_id, name.clone())),
        )
        .await
    }
}

async fn associate(
    db: &mut PgConnection,
    owner: VerifiedOwner,
    issuer: String,
    host: MachineHost,
) -> Result<Work, Error> {
    let previous_id = current_association(db, &issuer).await?;
    let id = host.computer_id;
    let platform = host.platform.as_str();
    let inserted = sqlx::query(
        "INSERT INTO checklist.roster_physical_hosts(computer_id, name, platform)
         VALUES ($1, $2, $3) ON CONFLICT (computer_id) DO NOTHING",
    )
    .bind(id)
    .bind(&host.name)
    .bind(platform)
    .execute(&mut *db)
    .await?
    .rows_affected()
        == 1;
    let (previous_name, stored_platform) = lock_host(db, id).await?;
    if stored_platform != platform {
        return Err(Error::Conflict);
    }
    let name_changed = previous_name != host.name;
    if name_changed {
        set_name(db, id, &host.name).await?;
    }
    let association_changed = previous_id != Some(id);
    if association_changed {
        sqlx::query(
            "UPDATE checklist.identity_machines SET physical_host_id=$2 WHERE issuer_id=$1",
        )
        .bind(&issuer)
        .bind(id)
        .execute(&mut *db)
        .await?;
    }
    let changed = association_changed || name_changed;
    if changed {
        history(
            db,
            &owner,
            id,
            &host.name,
            PriorHost {
                issuer: Some(&issuer),
                computer_id: previous_id,
                name: (!inserted).then_some(&previous_name),
            },
        )
        .await?;
    }
    Ok(success(json!({
        "issuer_id":issuer,"host":host,"previous_computer_id":previous_id,"changed":changed
    })))
}

async fn rename(
    db: &mut PgConnection,
    owner: VerifiedOwner,
    id: Uuid,
    name: String,
) -> Result<Work, Error> {
    let (previous_name, platform) = lock_host(db, id).await?;
    let changed = previous_name != name;
    if changed {
        set_name(db, id, &name).await?;
        history(
            db,
            &owner,
            id,
            &name,
            PriorHost {
                issuer: None,
                computer_id: None,
                name: Some(&previous_name),
            },
        )
        .await?;
    }
    Ok(success(json!({
        "host":{"computer_id":id,"name":name,"platform":platform},
        "previous_name":previous_name,"changed":changed
    })))
}

async fn current_association(db: &mut PgConnection, issuer: &str) -> Result<Option<Uuid>, Error> {
    // Serialize attachment with other updates and with revocation of this exact issuer.
    if live_issuer(db, issuer, true).await?.kind != Audience::Machine.issuer_kind() {
        return Err(Error::Unauthorized);
    }
    sqlx::query_scalar(
        "SELECT physical_host_id FROM checklist.identity_machines WHERE issuer_id=$1",
    )
    .bind(issuer)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unauthorized)
}

async fn lock_host(db: &mut PgConnection, id: Uuid) -> Result<(String, String), Error> {
    sqlx::query_as(
        "SELECT name, platform FROM checklist.roster_physical_hosts WHERE computer_id=$1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound)
}

async fn set_name(db: &mut PgConnection, id: Uuid, name: &str) -> Result<(), Error> {
    sqlx::query("UPDATE checklist.roster_physical_hosts SET name=$2 WHERE computer_id=$1")
        .bind(id)
        .bind(name)
        .execute(db)
        .await?;
    Ok(())
}

struct PriorHost<'a> {
    issuer: Option<&'a str>,
    computer_id: Option<Uuid>,
    name: Option<&'a str>,
}

async fn history(
    db: &mut PgConnection,
    owner: &VerifiedOwner,
    id: Uuid,
    name: &str,
    prior: PriorHost<'_>,
) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO checklist.roster_host_history
         (owner_proof_id, issuer_id, computer_id, previous_computer_id, previous_name, name)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(owner.proof_id())
    .bind(prior.issuer)
    .bind(id)
    .bind(prior.computer_id)
    .bind(prior.name)
    .bind(name)
    .execute(db)
    .await?;
    Ok(())
}
