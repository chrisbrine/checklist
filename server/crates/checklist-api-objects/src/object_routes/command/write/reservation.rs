use super::*;
use checklist_object_operations::{uploads::Reserve, versions::Kind};
use sqlx::Acquire;

pub(super) async fn apply(
    db: &mut PgConnection,
    scope: (&Objects, &str, &Issuer<'_>),
    (intent, args): (&Intent, &Reserve),
    interrupted: Option<InterruptedUpload>,
    cleanup: Option<UploadQuotaCleanup>,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    let (_, project, issuer) = scope;
    if let Err(error) = check_source_scope(db, project, issuer, args.kind).await {
        return finish_write(intent, Err(error));
    }
    if let Some(cleanup) = cleanup {
        return reserve_with_cleanup(db, scope, (intent, args), interrupted, cleanup).await;
    }
    let result = reserve(db, scope, args, interrupted.as_ref()).await;
    finish_write(intent, result)
}

async fn reserve_with_cleanup(
    db: &mut PgConnection,
    scope: (&Objects, &str, &Issuer<'_>),
    (intent, args): (&Intent, &Reserve),
    interrupted: Option<InterruptedUpload>,
    cleanup: UploadQuotaCleanup,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    let (_, project, issuer) = scope;
    let reclaimed = match cleanup
        .reclaim(db, project, issuer, args.task_id.as_deref())
        .await
    {
        Ok(reclaimed) => reclaimed,
        Err(error) => return finish_write(intent, Err(error)),
    };
    let mut attempt = db.begin().await?;
    let data = reserve(&mut attempt, scope, args, interrupted.as_ref()).await;
    if data.is_ok() {
        attempt.commit().await?;
    } else {
        attempt.rollback().await?;
    }
    match data {
        Err(error @ ObjectsError::UploadQuota(..)) if reclaimed => {
            let (code, body) = write_failure(error);
            Ok(TransactionWork::new(
                CommandOutcome::RejectAfterMaintenance { code, body },
            ))
        }
        result => finish_write(intent, result),
    }
}

async fn reserve(
    db: &mut PgConnection,
    (objects, project, issuer): (&Objects, &str, &Issuer<'_>),
    args: &Reserve,
    interrupted: Option<&InterruptedUpload>,
) -> Result<Value, ObjectsError> {
    let first = objects.reserve(db, project, issuer, args).await;
    match (first, interrupted) {
        (Err(quota @ ObjectsError::UploadQuota(..)), Some(interrupted)) => {
            interrupted
                .resolve(db, (project, issuer), args, quota)
                .await
        }
        (result, _) => result.map(|upload| json!(upload)),
    }
}

pub(super) async fn inspect_reserve(
    input: &Submission<'_>,
    issuer: &Issuer<'_>,
) -> Result<(Option<UploadQuotaCleanup>, Option<InterruptedUpload>), Failure> {
    let Intent::Reserve(args) = input.intent else {
        return Ok((None, None));
    };
    if !source_scope_allowed(input.objects, input.project, issuer, args.kind).await? {
        return Ok((None, None));
    }
    let cleanup = UploadQuotaCleanup::inspect(input.objects, input.project, issuer).await?;
    let interrupted = input.observe_interrupted(issuer).await;
    Ok((cleanup, interrupted))
}

async fn source_scope_allowed(
    objects: &Objects,
    project: &str,
    issuer: &Issuer<'_>,
    kind: Kind,
) -> Result<bool, ObjectsError> {
    if issuer.owner || kind != Kind::SourceCapture {
        return Ok(true);
    }
    let mut db = objects.maintenance().primary().begin().await?;
    let result = check_source_scope(&mut db, project, issuer, kind).await;
    db.commit().await?;
    match result {
        Ok(()) => Ok(true),
        Err(ObjectsError::Rule("SOURCE_ATTESTATION_REFUSED")) => Ok(false),
        Err(error) => Err(error),
    }
}

async fn check_source_scope(
    db: &mut PgConnection,
    project: &str,
    issuer: &Issuer<'_>,
    kind: Kind,
) -> Result<(), ObjectsError> {
    if issuer.owner || kind != Kind::SourceCapture {
        return Ok(());
    }
    sqlx::query(
        "SELECT 1 FROM checklist.identity_broker_sessions b
         JOIN checklist.workspace_grants w ON w.id=b.workspace_id
         WHERE b.session_id=$1 AND w.project_id=$2 AND w.revoked_at IS NULL
         FOR SHARE OF b,w",
    )
    .bind(issuer.id)
    .bind(project)
    .fetch_optional(db)
    .await?
    .ok_or(ObjectsError::Rule("SOURCE_ATTESTATION_REFUSED"))?;
    Ok(())
}
