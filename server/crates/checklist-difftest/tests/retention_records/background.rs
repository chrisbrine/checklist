//! Synthetic operations that run beside a real purge or archive.

use super::*;

pub(super) async fn publish(
    f: &Fixture,
    project: &str,
    run: &OperationRun,
    lease: &Lease,
) -> Result<(), Error> {
    f.store
        .finish_operation(
            (caller(), scope(project)),
            run,
            lease,
            &Runner,
            async |_| {
                let body = ReceiptBody::Inline(json!({"published":true}));
                Ok(TransactionWork::new(Terminal::Success(body)))
            },
        )
        .await
}

pub(super) async fn background(
    f: &Fixture,
    project: &str,
    removal_scope: RemovalScope,
) -> (Uuid, Lease, OperationRun) {
    background_with(
        f,
        project,
        removal_scope,
        "media_intake_preview",
        json!({"fixture":true}),
    )
    .await
}

pub(super) async fn background_with(
    f: &Fixture,
    project: &str,
    removal_scope: RemovalScope,
    method: &str,
    intent: Value,
) -> (Uuid, Lease, OperationRun) {
    let proof = f
        .service
        .mint(&f.owner.access_token, Audience::Owner)
        .await
        .unwrap();
    let wire_id = proof.command_id.to_string();
    let cmd = Command {
        caller: caller(),
        scope: scope(project),
        method,
        wire_id: &wire_id,
        proof: Some(proof.proof()),
        digest: CommandDigest::from_normalized(method, Some(project), &intent).unwrap(),
        legacy_digest: None,
        removal_scope,
        removes_content: false,
    };
    let first = f
        .store
        .submit(&cmd, &Runner, async |_| {
            Ok(TransactionWork::new(CommandOutcome::Queue {
                intent: ReceiptBody::Inline(intent.clone()),
            }))
        })
        .await
        .unwrap();
    let id = queued(first);
    let (lease, run) = start(f, project, id).await;
    (id, lease, run)
}
