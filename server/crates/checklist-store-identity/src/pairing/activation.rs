use super::*;

pub(super) async fn activate(
    db: &mut PgConnection,
    binding: &ApprovalBinding,
    key: PublicKey,
) -> Result<(), Error> {
    let target = &binding.target;
    if binding.audience == Audience::Owner
        || binding
            .machine
            .as_ref()
            .is_some_and(|machine| machine.all_projects)
    {
        crate::broker::lock_container_project_grants(db).await?;
    }
    // This singleton serializes fingerprint registration across all issuers.
    let state = owner_state(db).await?;
    if binding.purpose.successor() {
        activate_successor(db, binding, key, &state).await?;
    } else {
        activate_initial(db, binding, key).await?;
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
        crate::broker::install_machine(db, &target.issuer_id, machine).await?;
    }
    Ok(())
}

async fn activate_successor(
    db: &mut PgConnection,
    binding: &ApprovalBinding,
    key: PublicKey,
    state: &super::issuers::OwnerState,
) -> Result<(), Error> {
    let target = &binding.target;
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
            state,
            &target.issuer_id,
            binding.target_generation,
            KeyPurpose::OwnerSigning,
            signing_key,
        )
        .await?;
    }
    Ok(())
}

async fn activate_initial(
    db: &mut PgConnection,
    binding: &ApprovalBinding,
    key: PublicKey,
) -> Result<(), Error> {
    let target = &binding.target;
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
    Ok(())
}
