use super::{Command, input::Proof};
use checklist_domain::identity::{Audience, Digest, Envelope, KeyPurpose, decode_secret};
use checklist_store_core::Error;
use checklist_store_identity::{owner::VerifiedOwner, pairing};
use checklist_store_projects::Fault;
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
pub(super) struct Installation {
    pub server_id: Uuid,
    pub incarnation: Uuid,
    pub authority_epoch: i64,
    pub now: i64,
}

pub(super) async fn verify(
    db: &mut PgConnection,
    command: &Command,
    owner: &VerifiedOwner,
    root: Digest,
) -> Result<Installation, Fault> {
    let proof = command.input.proof();
    let key = machine_key(db, &command.project, proof).await?;
    let installation = sqlx::query_as(
        "SELECT server_id,incarnation,authority_epoch::bigint,
                floor(extract(epoch FROM clock_timestamp()))::bigint AS now
         FROM checklist.installation WHERE singleton",
    )
    .fetch_one(db)
    .await?;
    key.verify(
        &envelope(command, owner, root, proof, &installation)?,
        &proof.signature,
    )
    .map_err(|_| refused())?;
    Ok(installation)
}

async fn machine_key(
    db: &mut PgConnection,
    project: &str,
    proof: &Proof,
) -> Result<checklist_domain::identity::PublicKey, Fault> {
    let issuer = pairing::live_issuer(db, &proof.machine_id, false)
        .await
        .map_err(authority_error)?;
    if issuer.kind != Audience::Machine.issuer_kind()
        || issuer.generation != proof.machine_generation
    {
        return Err(refused());
    }
    let generation: Option<i64> = sqlx::query_scalar(
        "SELECT generation::bigint FROM checklist.project_grants
         WHERE project_id=$1 AND issuer_id=$2 AND revoked_at IS NULL FOR SHARE",
    )
    .bind(project)
    .bind(&proof.machine_id)
    .fetch_optional(&mut *db)
    .await?;
    if generation != Some(proof.machine_grant_generation) {
        return Err(refused());
    }
    pairing::current_key(
        db,
        &proof.machine_id,
        proof.machine_generation,
        KeyPurpose::MachineAttestation,
    )
    .await
    .map_err(authority_error)
}

fn envelope(
    command: &Command,
    owner: &VerifiedOwner,
    root: Digest,
    proof: &Proof,
    installation: &Installation,
) -> Result<Envelope, Fault> {
    let nonce = command.nonce.as_deref().ok_or_else(refused)?;
    if decode_secret::<32>(nonce).is_err()
        || !(1..=60).contains(&(proof.expires_at - installation.now))
    {
        return Err(refused());
    }
    let owner = owner.clone().into_approval_owner()?;
    let payload_sha256 = Digest::canonical(&(
        "checklist-owner-workspace-v1",
        owner.issuer_id,
        owner.generation,
        installation.authority_epoch,
        proof.machine_grant_generation,
        root,
        &command.unsigned,
    ))?;
    Ok(Envelope {
        v: 1,
        purpose: "owner_workspace".into(),
        server_id: installation.server_id,
        incarnation: installation.incarnation,
        origin: command.origin.clone(),
        issuer_id: proof.machine_id.clone(),
        issuer_generation: proof.machine_generation.to_string(),
        challenge_id: command.id,
        challenge_nonce: nonce.to_owned(),
        expires_at: proof.expires_at.to_string(),
        method: command.method.to_owned(),
        project_id: Some(command.project.clone()),
        command_id: command.id,
        payload_sha256,
    })
}

fn refused() -> Fault {
    Fault::code("MACHINE_PROOF_REFUSED")
}

fn authority_error(error: Error) -> Fault {
    match error {
        Error::Unauthorized | Error::NotFound => refused(),
        other => other.into(),
    }
}
