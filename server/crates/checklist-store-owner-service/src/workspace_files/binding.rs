use super::{Command, exact_revision, input::Bind, proof};
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use checklist_store_identity::owner::VerifiedOwner;
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(super) async fn bind(
    db: &mut PgConnection,
    command: &Command,
    owner: &VerifiedOwner,
    input: &Bind,
) -> Result<(Value, Option<EventDraft>), Fault> {
    let project = &command.project;
    let (revision, archived): (i64, bool) = sqlx::query_as(
        "SELECT revision::bigint,archived FROM checklist.projects WHERE id=$1 FOR UPDATE",
    )
    .bind(project)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::NotFound)?;
    if archived {
        return Err(Fault::code("PROJECT_ARCHIVED"));
    }
    exact_revision(input.expected_revision, revision)?;
    let installation = proof::verify(db, command, owner, input.root.root_fingerprint).await?;
    let revision: i64 = sqlx::query_scalar(
        "UPDATE checklist.projects SET revision=revision+1,settings_revision=settings_revision+1,updated_at=clock_timestamp()
         WHERE id=$1 RETURNING revision::bigint",
    )
    .bind(project)
    .fetch_one(&mut *db)
    .await?;
    save(db, project, revision, owner, input, installation).await?;
    let data = json!({"project_id":project,"revision":revision,"workspace_revision":revision,
        "workspace_label":input.root.label,"root_ref":input.root.root_ref,
        "root_fingerprint":input.root.root_fingerprint,"machine_id":input.machine_proof.machine_id});
    let event = command.event(
        owner,
        (project, "project"),
        "project_updated",
        revision,
        json!({"origin":"human_ui","workspace_revision":revision}),
    );
    Ok((data, Some(event)))
}

async fn save(
    db: &mut PgConnection,
    project: &str,
    revision: i64,
    owner: &VerifiedOwner,
    input: &Bind,
    installation: proof::Installation,
) -> Result<(), Fault> {
    sqlx::query(include_str!("save_binding.sql"))
        .bind(project)
        .bind(revision)
        .bind(&input.machine_proof.machine_id)
        .bind(input.machine_proof.machine_generation)
        .bind(input.machine_proof.machine_grant_generation)
        .bind(installation.incarnation)
        .bind(installation.authority_epoch)
        .bind(input.root.root_ref)
        .bind(input.root.root_fingerprint.as_bytes())
        .bind(&input.root.label)
        .bind(owner.proof_id())
        .execute(db)
        .await?;
    Ok(())
}
