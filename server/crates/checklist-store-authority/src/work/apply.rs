use super::{
    Binding, Prepared, Result as WorkResult, StoreGeneration, Subject, Work, add_proof_storage,
    binding, claims, directions::DirectionProof, namespaces, retry_discovery, task_for_command,
    tickets, transfers,
};
use checklist_domain::authority::VerifiedFiles;
use checklist_store_admission::TransactionWork;
use checklist_store_projects::{Fault, ReadError, project};
use serde_json::Value;
use sqlx::{Acquire, PgConnection};

pub struct FrozenClaim<'a> {
    pub batch: &'a str,
    pub digest: &'a str,
    pub attempt: &'a str,
}

#[derive(Clone, Copy)]
pub struct WorkProofs<'a> {
    pub files: Option<&'a VerifiedFiles>,
    pub directions: Option<DirectionProof<'a>>,
}

impl<'a> From<Option<&'a VerifiedFiles>> for WorkProofs<'a> {
    fn from(files: Option<&'a VerifiedFiles>) -> Self {
        Self {
            files,
            directions: None,
        }
    }
}

pub async fn apply_frozen_claim(
    db: &mut PgConnection,
    prepared: &Prepared,
    args: &Value,
    subject: Subject<'_>,
    proof: Option<&VerifiedFiles>,
    frozen: &FrozenClaim<'_>,
) -> std::result::Result<TransactionWork<Value>, ReadError> {
    apply_atomic(
        db,
        prepared,
        "work_claim",
        args,
        Application {
            subject,
            proofs: proof.into(),
            frozen: Some(frozen),
        },
    )
    .await
}

pub async fn apply<'a>(
    db: &mut PgConnection,
    prepared: &Prepared,
    method: &str,
    args: &Value,
    subject: Subject<'_>,
    proofs: impl Into<WorkProofs<'a>>,
) -> std::result::Result<TransactionWork<Value>, ReadError> {
    apply_atomic(
        db,
        prepared,
        method,
        args,
        Application {
            subject,
            proofs: proofs.into(),
            frozen: None,
        },
    )
    .await
}

async fn apply_atomic(
    db: &mut PgConnection,
    prepared: &Prepared,
    method: &str,
    args: &Value,
    application: Application<'_>,
) -> std::result::Result<TransactionWork<Value>, ReadError> {
    let mut savepoint = db.begin().await?;
    match apply_inner(&mut savepoint, prepared, method, args, application).await {
        Ok(result) => {
            savepoint.commit().await?;
            Ok(result)
        }
        Err(error) => {
            savepoint.rollback().await?;
            Err(error.into())
        }
    }
}

async fn apply_inner(
    db: &mut PgConnection,
    prepared: &Prepared,
    method: &str,
    args: &Value,
    application: Application<'_>,
) -> WorkResult<TransactionWork<Value>> {
    let Application {
        subject,
        proofs,
        frozen,
    } = application;
    let proof = proofs.files;
    let p = &prepared.project;
    let task = task_for_command(db, method, p, args).await?;
    let mut storage = namespaces(db, p, &task).await?;
    add_proof_storage(&mut storage, proof);
    if task != prepared.task || !storage.is_subset(&prepared.fences.storage) {
        return Err(retry_discovery(db).await);
    }
    let worker = verified_worker(db, p, &task, &subject).await?;
    verify_files(args, proof, &worker)?;
    let mut work = load_work(db, p, &task, &subject, worker, proof).await?;
    let output = match method {
        "work_claim" => claims::claim(db, &mut work, args, proofs, frozen).await?,
        "work_claim_recover" => claims::recover_credential(db, &work, args).await?,
        "work_release" | "work_recover" => claims::end(db, &mut work, method, args, proof).await?,
        "work_checkpoint" | "work_scope_adjust" => {
            claims::checkpoint(db, &mut work, method, args, proofs).await?
        }
        _ => transfers::command(db, &mut work, method, args, proof).await?,
    };
    Ok(TransactionWork {
        events: work.events,
        ..TransactionWork::new(output)
    })
}

struct Application<'a> {
    subject: Subject<'a>,
    proofs: WorkProofs<'a>,
    frozen: Option<&'a FrozenClaim<'a>>,
}
async fn verified_worker(
    db: &mut PgConnection,
    p: &str,
    task: &str,
    subject: &Subject<'_>,
) -> WorkResult<Option<Binding>> {
    let worker = match *subject {
        Subject::Agent {
            session,
            principal,
            generation,
        } => {
            let worker = binding(db, p, session).await?;
            if worker.principal != principal || worker.generation != generation {
                let ticket = tickets::raw(db, p, task).await?;
                return Err(checklist_store_claim_stale::stale_session_generation(
                    &ticket, task, session,
                ));
            }
            Some(worker)
        }
        Subject::Owner { .. } => None,
    };

    Ok(worker)
}
fn file_refusal(reason: &'static str) -> Fault {
    let next = match reason {
        "file_scope_proof_expired" => "Retry immediately with a fresh broker admission and proof.",
        "workspace_binding_mismatch" => {
            "Reconnect from the approved workspace and request a new proof."
        }
        _ => "Request a fresh proof from the broker in the approved workspace.",
    };
    Fault::Rule(
        "FILE_ACCESS_REQUIRED",
        serde_json::json!({"reason":reason,"next_step":next}),
    )
}

fn verify_files(
    args: &Value,
    proof: Option<&VerifiedFiles>,
    worker: &Option<Binding>,
) -> WorkResult<()> {
    if args
        .get("file_scopes")
        .is_some_and(|scopes| !scopes.is_array())
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    if args["file_scopes"]
        .as_array()
        .is_some_and(|scopes| !scopes.is_empty())
        && proof.is_none()
    {
        return Err(file_refusal("file_scope_proof_required"));
    }
    if let Some(proof) = proof {
        if args["file_scopes"]
            .as_array()
            .is_some_and(|files| files.len() != proof.files().len())
        {
            return Err(file_refusal("file_scope_proof_invalid"));
        }
        let b = worker
            .as_ref()
            .ok_or_else(|| file_refusal("workspace_binding_mismatch"))?;
        if proof.session != b.session
            || proof.generation != b.generation
            || proof.workspace != b.workspace
            || proof.workspace_revision != b.workspace_revision
            || proof.root_fingerprint.as_slice() != b.root_fingerprint
        {
            return Err(file_refusal("workspace_binding_mismatch"));
        }
    }

    Ok(())
}

async fn confirm_file_scope_time(
    db: &mut PgConnection,
    proof: Option<&VerifiedFiles>,
) -> WorkResult<()> {
    if let Some(expiry) = proof.and_then(VerifiedFiles::expires_at) {
        let fresh: bool = sqlx::query_scalar("SELECT clock_timestamp() < to_timestamp($1::bigint)")
            .bind(expiry)
            .fetch_one(db)
            .await?;
        if !fresh {
            return Err(file_refusal("file_scope_proof_expired"));
        }
    }
    Ok(())
}
async fn load_work<'a>(
    db: &mut PgConnection,
    p: &'a str,
    task: &'a str,
    subject: &Subject<'_>,
    worker: Option<Binding>,
    proof: Option<&VerifiedFiles>,
) -> WorkResult<Work<'a>> {
    let generation = StoreGeneration::read(db).await?;
    let assigned_owner: bool = sqlx::query_scalar(
        "SELECT assigned_owner FROM checklist.tickets WHERE project_id=$1 AND id=$2 FOR UPDATE",
    )
    .bind(p)
    .bind(task)
    .fetch_one(&mut *db)
    .await?;
    let ticket = tickets::raw(db, p, task).await?;
    let settings = project(db, p).await?;
    if ticket["purged"] == true || settings["archived"] == true {
        return Err(Fault::code("NOT_FOUND"));
    }
    confirm_file_scope_time(db, proof).await?;
    let work = Work {
        project: p,
        task,
        actor: subject.actor(),
        binding: worker,
        generation,
        ticket,
        assigned_owner,
        settings,
        events: Vec::new(),
    };

    Ok(work)
}
