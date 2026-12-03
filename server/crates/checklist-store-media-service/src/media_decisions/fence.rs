use super::*;

pub(super) async fn fence_deletion_writer(
    db: &mut PgConnection,
    context: &DeletionContext<'_>,
    (caller, scope): (Caller<'_>, Scope<'_>),
    lease: &Lease,
    policy: &impl Authorize,
    (authority_epoch, identity): (i64, checklist_store_core::Identity),
) -> Result<(), Error> {
    sqlx::query("SELECT epoch FROM checklist.store_removal_fence FOR UPDATE")
        .fetch_one(&mut *db)
        .await?;
    let epoch: i64 = sqlx::query_scalar(
        "SELECT epoch FROM checklist.project_removal_fences 
         WHERE project_id=$1 FOR UPDATE",
    )
    .bind(context.project)
    .fetch_one(&mut *db)
    .await?;
    check_caller(db, authority_epoch, caller, scope).await?;
    policy
        .authorize(
            db,
            caller,
            scope,
            Access::RunOperation {
                method: Method::RoundDelete.name(),
            },
        )
        .await?;
    let job = lock_lease(db, identity, lease).await?;
    if job.kind != "operation"
        || job.target_id != lease.target_id
        || job.dedupe_key != lease.target_id
    {
        return Err(Error::LeaseLost);
    }
    let captured: Option<i64> = sqlx::query_scalar(
        "SELECT o.captured_removal_epoch FROM checklist.operations o JOIN checklist.commands c
            USING(principal,command_id)
         JOIN checklist.internal_receipts r ON r.id='operation-authority:'||o.id::text
         WHERE o.id=$1 AND o.principal=$2 AND o.command_id=$3 AND o.project_id=$4
           AND o.state='running' AND o.method='media_round_delete' AND o.grant_generation=$5
           AND o.incarnation=$6 AND o.removal_scope='project' AND c.state='accepted'
           AND c.digest IS NOT DISTINCT FROM o.intent_digest AND c.method=o.method
           AND r.family='operation_authority' AND r.project_id=o.project_id AND r.subject_id=o.id::text
           AND r.state=$7 AND r.details->'identity'=$8",
    )
    .bind(context.operation).bind(caller.principal()).bind(context.command).bind(context.project)
    .bind(scope.grant_generation()).bind(identity.incarnation).bind(lease.epoch().to_string())
    .bind(json!({
        "issuer":context.auth.issuer,"kind":if context.auth.owner {"owner_device"} else {"agent_session"},
        "generation":context.auth.binding["generation"],"authority_epoch":authority_epoch
    })).fetch_optional(&mut *db).await?.flatten();
    match captured {
        None => return Err(Error::LeaseLost),
        Some(captured) if captured != epoch => return Err(Error::ResultExpired),
        Some(_) => {}
    }
    engine::lock_deletion_graph(db, context.project).await
}
