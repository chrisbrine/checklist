use super::{Observation, check_scope};
use crate::desktop_observations::{
    DesktopProvider, DesktopTransaction, NativePolicy, Target, require_target,
};
use checklist_store_core::{AuthError, Error, lock_project_work};
use checklist_store_events::finish_transaction;
use checklist_store_native::handoff::observation::{record_owner_send, record_start};
use serde_json::Value;

pub async fn native_handoff_observe(
    context: DesktopTransaction,
    target: &Target,
    observation: Observation,
    policy: &impl NativePolicy,
) -> Result<Value, AuthError> {
    let project = &target.project_id;
    let DesktopTransaction { mut tx, epoch } = context;
    sqlx::query("SELECT epoch FROM checklist.store_removal_fence FOR SHARE")
        .fetch_one(&mut *tx)
        .await?;
    sqlx::query("SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$1 FOR SHARE")
        .bind(project)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::Unauthorized)?;
    lock_project_work(&mut tx, project).await?;
    let machine = policy.require_machine_access(&mut tx, epoch).await?;
    require_target(&mut tx, &machine, epoch, target, false).await?;
    let (reply, event) = match &observation {
        Observation::CodexHandoffStart {
            task_id,
            attempt_id,
            outcome,
        } => {
            record_start(
                &mut tx,
                machine.id.as_str(),
                target,
                task_id,
                *attempt_id,
                outcome,
            )
            .await?
        }
        Observation::CodexHandoffOwnerSend {
            task_id,
            preparation_id,
        } => {
            record_owner_send(
                &mut tx,
                machine.id.as_str(),
                target,
                task_id,
                *preparation_id,
            )
            .await?
        }
    };
    finish_transaction(tx, event.into_iter().collect(), false).await?;
    Ok(reply)
}

pub fn validate_observation(target: &Target, observation: &Observation) -> Result<(), Error> {
    if target.provider != DesktopProvider::Codex {
        return Err(Error::Unauthorized);
    }
    let task = match observation {
        Observation::CodexHandoffStart {
            task_id,
            attempt_id,
            ..
        } if !attempt_id.is_nil() => task_id,
        Observation::CodexHandoffOwnerSend {
            task_id,
            preparation_id,
        } if !preparation_id.is_nil() => task_id,
        _ => return Err(Error::InvalidInput),
    };
    let project = &target.project_id;
    check_scope(project, task)?;
    Ok(())
}
