use super::{
    ATTEMPT, Attempt, PREPARATION, Workspace, attempt_key, check_scope, latest_attempt,
    lock_ticket, preparation_key, set_fallback, start_data, ticket_event,
};
use crate::{
    Error,
    desktop_observations::{DesktopProvider, Target, require_target},
    events::{EventDraft, finish_transaction},
    identity::{AuthError, IdentityService},
    projects::lock_project_work,
};
use checklist_domain::identity::Digest;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Observation {
    CodexHandoffStart {
        task_id: String,
        attempt_id: Uuid,
        outcome: StartOutcome,
    },
    CodexHandoffOwnerSend {
        task_id: String,
        preparation_id: Uuid,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum StartOutcome {
    Created { thread_id: Uuid },
    Unavailable {},
    Refused {},
    Failed {},
}

impl IdentityService {
    pub async fn native_handoff_observe(
        &self,
        access: &str,
        target: &Target,
        observation: Observation,
    ) -> Result<Value, AuthError> {
        if target.provider != DesktopProvider::Codex {
            return Err(Error::Unauthorized.into());
        }
        let task = match &observation {
            Observation::CodexHandoffStart {
                task_id,
                attempt_id,
                ..
            } if !attempt_id.is_nil() => task_id,
            Observation::CodexHandoffOwnerSend {
                task_id,
                preparation_id,
            } if !preparation_id.is_nil() => task_id,
            _ => return Err(Error::InvalidInput.into()),
        };
        let project = &target.project_id;
        check_scope(project, task)?;
        let (mut tx, machine, epoch) = self.desktop_transaction(access, target, false).await?;
        sqlx::query("SELECT epoch FROM checklist.store_removal_fence FOR SHARE")
            .fetch_one(&mut *tx)
            .await?;
        sqlx::query(
            "SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$1 FOR SHARE",
        )
        .bind(project)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::Unauthorized)?;
        lock_project_work(&mut tx, project).await?;
        require_target(&mut tx, &machine, epoch, target, false).await?;
        let (reply, event) = match &observation {
            Observation::CodexHandoffStart {
                task_id,
                attempt_id,
                outcome,
            } => {
                record_start(
                    &mut tx,
                    machine.issuer_id(),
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
                    machine.issuer_id(),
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
}

async fn record_start(
    db: &mut PgConnection,
    machine: &str,
    target: &Target,
    task: &str,
    id: Uuid,
    outcome: &StartOutcome,
) -> Result<(Value, Option<EventDraft>), Error> {
    let project = &target.project_id;
    let ticket = lock_ticket(db, project, task).await?;
    let row = attempt_key(id);
    let Attempt { state, mut details } = lock_attempt(db, project, task, &row).await?;
    if details["target"] != json!(target) {
        return Err(Error::Unauthorized);
    }
    let reported = json!(outcome);
    if state != "prepared" {
        return if details["reported"] == reported {
            Ok((details["outcome"].clone(), None))
        } else {
            Err(Error::Conflict)
        };
    }
    // A host action may already have happened if the ticket changed. Preserve
    // the observed result. Any later preparation or attachment checks the ticket again.
    let mut response = start_data(project, task, &ticket.key, id);
    let state = match outcome {
        StartOutcome::Created { thread_id } => {
            if thread_id.is_nil() || *thread_id == target.conversation {
                return Err(Error::InvalidInput);
            }
            reserve_thread(db, machine, target, task, *thread_id, id).await?;
            response["state"] = json!("host_created");
            response["started"] = json!(true);
            response["thread_id"] = json!(thread_id);
            response["attachment_state"] = json!("pending_self_attach");
            "host_created"
        }
        StartOutcome::Unavailable {} => "unavailable",
        StartOutcome::Refused {} => "refused",
        StartOutcome::Failed {} => "failed",
    };
    if state != "host_created" {
        set_fallback(&mut response, state);
    }
    details["reported"] = reported;
    details["outcome"] = response.clone();
    update_attempt(db, project, task, &row, state, &details).await?;
    Ok((
        response.clone(),
        Some(ticket_event(
            project,
            task,
            ticket.revision,
            machine,
            "codex_thread_requested",
            response,
        )),
    ))
}

async fn record_owner_send(
    db: &mut PgConnection,
    machine: &str,
    target: &Target,
    task: &str,
    preparation_id: Uuid,
) -> Result<(Value, Option<EventDraft>), Error> {
    let project = &target.project_id;
    let ticket = lock_ticket(db, project, task).await?;
    let prepared: Value = sqlx::query_scalar(
        "SELECT details::jsonb FROM checklist.workflow_records
         WHERE project_id=$1 AND task_id=$2 AND id=$3 AND family=$4 AND state='prepared'",
    )
    .bind(project)
    .bind(task)
    .bind(preparation_key(preparation_id))
    .bind(PREPARATION)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::NotFound)?;
    // require_target already verified and locked this enrollment and its grant.
    let workspace: Workspace = sqlx::query_as(
        "SELECT workspace_id::text AS id,workspace_revision::bigint AS revision
         FROM checklist.identity_broker_sessions WHERE session_id=$1",
    )
    .bind(&target.session_id)
    .fetch_one(&mut *db)
    .await?;
    if prepared["workspace"] != json!(workspace) {
        return Err(Error::Unauthorized);
    }
    let attempt_id = serde_json::from_value::<Uuid>(prepared["attempt_id"].clone())
        .map_err(|_| Error::Conflict)?;
    let row = attempt_key(attempt_id);
    let mut attempt = lock_attempt(db, project, task, &row).await?;
    let previous = &attempt.details["owner_send_receipt"];
    if !previous.is_null() {
        return if previous["preparation_id"] == json!(preparation_id)
            && attempt.details["owner_send_target"] == json!(target)
        {
            Ok((previous.clone(), None))
        } else {
            Err(Error::Conflict)
        };
    }
    if !ticket.open
        || prepared["revision"] != ticket.revision
        || prepared["key"] != ticket.key
        || !attempt.fallback()
        || !latest_attempt(db, project, task)
            .await?
            .is_some_and(|current| current.details["attempt_id"] == json!(attempt_id))
    {
        return Err(Error::Conflict);
    }
    if attempt.details["target"]["conversation"] == json!(target.conversation)
        && attempt.details["target"]["installation"] == target.installation
    {
        return Err(Error::InvalidInput);
    }
    let receipt_id = Uuid::new_v4();
    reserve_thread(db, machine, target, task, target.conversation, receipt_id).await?;
    let receipt = json!({
        "state":"sent","project_id":project,"task_id":task,"attempt_id":attempt_id,
        "preparation_id":preparation_id,"receipt_id":receipt_id,"thread_id":target.conversation,
    });
    attempt.details["owner_send_receipt"] = receipt.clone();
    attempt.details["owner_send_target"] = json!(target);
    update_attempt(db, project, task, &row, &attempt.state, &attempt.details).await?;
    Ok((
        receipt.clone(),
        Some(ticket_event(
            project,
            task,
            ticket.revision,
            machine,
            "codex_owner_send_observed",
            receipt,
        )),
    ))
}

async fn lock_attempt(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    id: &str,
) -> Result<Attempt, Error> {
    let (state, details) = sqlx::query_as(
        "SELECT state,details::jsonb FROM checklist.workflow_records
         WHERE project_id=$1 AND task_id=$2 AND id=$3 AND family=$4 FOR UPDATE",
    )
    .bind(project)
    .bind(task)
    .bind(id)
    .bind(ATTEMPT)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound)?;
    Ok(Attempt { state, details })
}

async fn update_attempt(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    id: &str,
    state: &str,
    details: &Value,
) -> Result<(), Error> {
    let result = sqlx::query(
        "UPDATE checklist.workflow_records SET state=$5,revision=revision+1,details=$6
         WHERE project_id=$1 AND task_id=$2 AND id=$3 AND family=$4",
    )
    .bind(project)
    .bind(task)
    .bind(id)
    .bind(ATTEMPT)
    .bind(state)
    .bind(details)
    .execute(db)
    .await?;
    if result.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

async fn reserve_thread(
    db: &mut PgConnection,
    machine: &str,
    target: &Target,
    task: &str,
    thread: Uuid,
    receipt: Uuid,
) -> Result<(), Error> {
    let digest = Digest::canonical(&(machine, &target.installation, thread))?;
    let result = sqlx::query(
        "INSERT INTO checklist.workflow_records
          (id,project_id,task_id,family,revision,state,actor,created_at,details)
         VALUES ($1,$2,$3,'codex_handoff_thread',1,'observed',$4,clock_timestamp(),$5)
         ON CONFLICT(id) DO NOTHING",
    )
    .bind(format!("codex-handoff-thread:{digest}"))
    .bind(&target.project_id)
    .bind(task)
    .bind(machine)
    .bind(json!({"receipt":receipt}))
    .execute(db)
    .await?;
    if result.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}
