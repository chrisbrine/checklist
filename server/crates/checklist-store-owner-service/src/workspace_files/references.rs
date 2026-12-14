use super::{Command, exact_revision, input};
use checklist_domain::identity::Digest;
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use checklist_store_identity::owner::VerifiedOwner;
use checklist_store_projects::{Fault, workspace::Workspace};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub(super) async fn save(
    db: &mut PgConnection,
    command: &Command,
    owner: &VerifiedOwner,
    input: &input::Save,
    workspace: &Workspace,
) -> Result<(Value, Option<EventDraft>), Fault> {
    let project = &command.project;
    let resolved_task = checklist_store_projects::keys::resolve_id(
        db,
        project,
        checklist_store_projects::keys::KeyKind::Task,
        "task_id",
        &input.task_id,
    )
    .await?;
    let task = resolved_task.as_str();
    let revision = visible_ticket(db, project, task, true).await?;
    exact_revision(input.expected_ticket_revision, revision)?;
    if let Some(request) = &input.request {
        verify_request(db, project, task, request, input.file.kind).await?;
    }
    let (attachment, revision) = attachment_version(db, project, task, input).await?;
    let proof = owner.proof_id();
    save_attachment(db, (project, task, &attachment), revision, input, owner).await?;
    save_reference(db, project, &attachment, revision, input, proof).await?;
    let data = json!({"id":attachment,"project_id":project,"task_id":task,"revision":revision,
        "mode":"external_reference","name":input.file.name,"size":input.file.size,"sha256":input.file.sha256,
        "kind":input.file.kind.as_str(),"workspace_revision":workspace.revision,
        "machine_id":workspace.machine_id,"root_ref":workspace.root_ref,"local_ref":input.file.local_ref});
    let event = command.event(
        owner,
        (&attachment, "attachment"),
        "attachment_updated",
        revision,
        json!({"task_id":task,"mode":"external_reference","origin":"human_ui"}),
    );
    Ok((data, Some(event)))
}

async fn visible_ticket(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    requires_writable: bool,
) -> Result<i64, Fault> {
    sqlx::query_scalar(
        "SELECT t.revision::bigint FROM checklist.tickets t
         JOIN checklist.projects p ON p.id=t.project_id
         WHERE t.project_id=$1 AND t.id=$2 AND NOT t.trashed AND NOT t.purged
           AND (NOT $3 OR NOT p.archived)
         FOR SHARE OF t",
    )
    .bind(project)
    .bind(task)
    .bind(requires_writable)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| Fault::Rule("NOT_FOUND", json!({"field": "task_id"})))
}

async fn verify_request(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    input: &input::Request,
    kind: input::Kind,
) -> Result<(), Fault> {
    let found: Option<bool> = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM jsonb_array_elements(r.form->'file_requests') f
             WHERE f->>'id'=$7 AND
                 (COALESCE(f->>'kind',f->>'selection','file')='directory')=($6='directory'))
         FROM checklist.human_requests r
         WHERE r.project_id=$1 AND r.task_id=$2 AND r.id=$3 AND r.revision=$4
           AND r.form_revision=$5 AND r.state='pending' FOR SHARE OF r",
    )
    .bind(project)
    .bind(task)
    .bind(&input.request_id)
    .bind(input.expected_revision)
    .bind(input.form_revision)
    .bind(kind.as_str())
    .bind(&input.file_request_id)
    .fetch_optional(db)
    .await?;
    if found != Some(true) {
        return Err(Fault::code("REQUEST_CHANGED"));
    }
    Ok(())
}

async fn attachment_version(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    input: &input::Save,
) -> Result<(String, i64), Fault> {
    let Some((id, expected)) = input.attachment_id.as_ref().zip(input.expected_revision) else {
        return Ok((Uuid::new_v4().to_string(), 1));
    };
    let current: i64 = sqlx::query_scalar(
        "SELECT a.revision::bigint FROM checklist.attachments a
         WHERE a.project_id=$1 AND a.task_id=$2 AND a.id=$3
           AND a.mode='external_reference' AND NOT a.unlinked
         FOR UPDATE OF a",
    )
    .bind(project)
    .bind(task)
    .bind(id)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound)?;
    exact_revision(expected, current)?;
    Ok((id.clone(), current.checked_add(1).ok_or(Error::Conflict)?))
}

async fn save_attachment(
    db: &mut PgConnection,
    (project, task, id): (&str, &str, &str),
    revision: i64,
    input: &input::Save,
    owner: &VerifiedOwner,
) -> Result<(), Fault> {
    let count = sqlx::query(include_str!("save_attachment.sql"))
        .bind(project)
        .bind(id)
        .bind(task)
        .bind(revision)
        .bind(&input.file.name)
        .bind(input.file.sha256.as_bytes())
        .bind(input.file.size)
        .bind(json!({"origin":"human_ui","author":owner.principal()}))
        .bind(input.expected_revision)
        .execute(db)
        .await?
        .rows_affected();
    if count != 1 {
        return Err(Error::Conflict.into());
    }
    Ok(())
}

async fn save_reference(
    db: &mut PgConnection,
    project: &str,
    id: &str,
    revision: i64,
    input: &input::Save,
    proof: Uuid,
) -> Result<(), Fault> {
    let request = input.request.as_ref();
    sqlx::query(
        "INSERT INTO checklist.owner_file_references
             (project_id,attachment_id,revision,workspace_revision,owner_proof_id,
              local_ref,kind,name,sha256,size,request_id,form_revision,file_request_id)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)",
    )
    .bind(project)
    .bind(id)
    .bind(revision)
    .bind(input.workspace_revision)
    .bind(proof)
    .bind(input.file.local_ref)
    .bind(input.file.kind.as_str())
    .bind(&input.file.name)
    .bind(input.file.sha256.as_bytes())
    .bind(input.file.size)
    .bind(request.map(|r| r.request_id.as_str()))
    .bind(request.map(|r| r.form_revision))
    .bind(request.map(|r| r.file_request_id.as_str()))
    .execute(db)
    .await?;
    Ok(())
}

pub(super) async fn reveal(
    db: &mut PgConnection,
    command: &Command,
    input: &input::Reveal,
    workspace: &Workspace,
) -> Result<Value, Fault> {
    let project = &command.project;
    let task = checklist_store_projects::keys::resolve_id(
        db,
        project,
        checklist_store_projects::keys::KeyKind::Task,
        "task_id",
        &input.task_id,
    )
    .await?;
    visible_ticket(db, project, &task, false).await?;
    let (revision, digest): (i64, Option<String>) = sqlx::query_as(
        "SELECT revision::bigint,details->>'output_sha256' FROM checklist.workflow_records
         WHERE project_id=$1 AND task_id=$2 AND id=$3 AND family='source_execution' FOR SHARE",
    )
    .bind(project)
    .bind(&task)
    .bind(&input.execution_id)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound)?;
    exact_revision(input.expected_revision, revision)?;
    let digest = digest.and_then(|hex| serde_json::from_value::<Digest>(Value::String(hex)).ok());
    if digest != Some(input.sha256) {
        return Err(Fault::code("FILE_ACCESS_REQUIRED"));
    }
    let root_fingerprint = Digest::from_slice(&workspace.root_fingerprint)?;
    Ok(
        json!({"project_id":project,"task_id":task,"execution_id":input.execution_id,
        "revision":revision,"machine_id":workspace.machine_id,"workspace_revision":workspace.revision,
        "root_ref":workspace.root_ref,"root_fingerprint":root_fingerprint,"local_ref":input.local_ref,
        "sha256":input.sha256,"expires_at":input.machine_proof.expires_at}),
    )
}
