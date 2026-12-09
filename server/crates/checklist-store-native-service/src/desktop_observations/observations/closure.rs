use super::*;

pub(super) async fn desktop_closure(
    context: DesktopTransaction,
    target: &Target,
    process: ProcessProof,
    registry: RegistryProof,
    policy: &impl NativePolicy,
) -> Result<Value, AuthError> {
    let DesktopTransaction { mut tx, epoch } = context;
    let Some((process_state, registry_state, registry_digest)) =
        closure_proof(target.provider, process, registry)
    else {
        let machine = policy.require_machine_access(&mut tx, epoch).await?;
        require_target(&mut tx, &machine, epoch, target, false).await?;
        tx.commit().await?;
        return Ok(json!({"state":"unknown"}));
    };
    let registry_digest = registry_digest.to_string();
    let proof = NativeClosure {
        project: &target.project_id,
        session: &target.session_id,
        generation: target.recipient_generation,
        installation: &target.installation,
        domain: target.provider.desktop_scope().ok_or(Error::Unauthorized)?,
        provider: target.provider.name(),
        process_state,
        registry_digest: Some(&registry_digest),
        basis: ClosureBasis::ProcessAndRegistry { registry_state },
    };
    let prepared: checklist_store_authority::PreparedClosure = prepare_closure(&mut tx, &proof)
        .await
        .map_err(closure_error)?;
    let machine = policy.require_machine_access(&mut tx, epoch).await?;
    require_target(&mut tx, &machine, epoch, target, true).await?;
    let result = reconcile_closure(&mut tx, &prepared, &proof)
        .await
        .map_err(closure_error)?;
    mark_semantic(&mut tx).await?;
    finish_transaction(tx, result.events, result.wake_jobs).await?;
    Ok(result.outcome)
}

fn closure_proof(
    provider: DesktopProvider,
    process: ProcessProof,
    registry: RegistryProof,
) -> Option<(&'static str, &'static str, Digest)> {
    // Only the dedicated Claude Desktop process has a per-conversation registry.
    if provider != DesktopProvider::Claude {
        return None;
    }
    let (process_state, process_digest) = match process {
        ProcessProof::Gone { digest } => ("gone", digest),
        ProcessProof::Replaced { digest } => ("replaced", digest),
        _ => return None,
    };
    let (registry_state, registry_digest) = match registry {
        RegistryProof::Absent { digest } => ("absent", digest),
        RegistryProof::Replaced { digest } => ("replaced", digest),
        _ => return None,
    };
    (process_digest != registry_digest).then_some((process_state, registry_state, registry_digest))
}

fn closure_error(error: ReadError) -> Error {
    match error {
        ReadError::Auth(error) => error.into(),
        ReadError::Rule(..) => Error::Unauthorized,
    }
}
