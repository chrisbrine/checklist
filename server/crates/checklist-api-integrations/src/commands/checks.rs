//! On-demand `integration_check_start` admitting caller-scoped observer operations (§3.2, §7.2–§7.3).

use axum::http::StatusCode as S;
use checklist_domain::identity::{Audience as A, identifier_valid};
use checklist_store_admission::{
    CommandOutcome, OperationState as Os, Receipt, ReceiptBody, ReceiptOutcome, TransactionWork,
};
use checklist_store_integrations::{
    CheckRunScopeKind as Sk, CheckRunTrigger as Tr, StartCheckRunInput,
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::IntegrationApiService as Svc;
use crate::auth::{authenticate_caller, parse_client_audience};
use crate::commands::{CommandInput, submit_command};
use crate::error::{ApiError, ApiRes, bad};
use crate::queries::{is_active_run, parse_args};
use crate::types::receipt_to_wire;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckStartArgs {
    scope: Sk,
}

#[derive(Debug, PartialEq)]
pub struct CheckStartOutcome {
    pub command_id: String,
    pub receipt: Receipt,
    pub run_id: Option<String>,
    pub joined: Option<bool>,
    pub scope: Sk,
    pub project_id: Option<String>,
}

pub(crate) async fn integration_check_start(svc: &Svc, input: CommandInput<'_>) -> ApiRes<Receipt> {
    Ok(start_check_with_observer(svc, input).await?.receipt)
}

pub async fn start_check_with_observer(
    svc: &Svc,
    input: CommandInput<'_>,
) -> ApiRes<CheckStartOutcome> {
    let args: CheckStartArgs = parse_args(input.args)?;
    match (args.scope, input.project_id) {
        (Sk::Global, None) => {}
        (Sk::Project, Some(p)) if identifier_valid(p) => {}
        _ => return Err(bad("project_id", "invalid project_id for scope")),
    }
    let tr = match parse_client_audience(input.access)? {
        A::Owner => Tr::Owner,
        A::Agent => Tr::Agent,
        _ => return Err(ApiError::browser_forbidden()),
    };
    let caller = authenticate_caller(&svc.identity, input.access).await?;
    let (scope, project_id, pid_ref) = (
        args.scope,
        input.project_id.map(str::to_owned),
        input.project_id,
    );
    let intent = json!({ "scope": scope, "project_id": project_id });
    let receipt = submit_command(
        svc,
        input,
        "integration_check_start",
        pid_ref,
        move |_, _, _| {
            let body = ReceiptBody::Inline(intent.clone());
            Box::pin(
                async move { Ok(TransactionWork::new(CommandOutcome::Queue { intent: body })) },
            )
        },
    )
    .await?;
    let cid = receipt.command_id.clone();
    let (run_id, joined) = attach_observer(
        svc,
        &receipt,
        (scope, project_id.as_deref(), tr, caller.subject.principal()),
    )
    .await?;
    Ok(CheckStartOutcome {
        command_id: cid,
        receipt,
        run_id,
        joined,
        scope,
        project_id,
    })
}

pub fn check_start_wire_json(o: &CheckStartOutcome) -> (S, Value) {
    if let ReceiptOutcome::Operation(op) = &o.receipt.outcome
        && matches!(op.state, Os::Queued | Os::Running)
    {
        let st = if op.state == Os::Queued {
            "queued"
        } else {
            "running"
        };
        let body = json!({
            "command_id": o.command_id, "command_outcome": "accepted", "operation_id": op.id,
            "data": { "id": op.id, "operation_id": op.id, "run_id": o.run_id, "joined": o.joined.unwrap_or(false), "scope": o.scope, "project_id": o.project_id, "state": st, "revision": op.revision },
        });
        return (S::ACCEPTED, body);
    }
    receipt_to_wire(&o.receipt)
}

async fn attach_observer(
    svc: &Svc,
    receipt: &Receipt,
    (kind, pid, trigger, by): (Sk, Option<&str>, Tr, &str),
) -> ApiRes<(Option<String>, Option<bool>)> {
    let ReceiptOutcome::Operation(op) = &receipt.outcome else {
        return Ok((None, None));
    };
    if !matches!(op.state, Os::Queued | Os::Running) {
        return Ok((None, None));
    }
    if let Some((r, j)) = find_observer(svc, op.id, kind, pid).await? {
        return Ok((Some(r), Some(j)));
    }
    let inp = StartCheckRunInput {
        scope_kind: kind,
        project_id: pid.map(str::to_owned),
        trigger,
        triggered_by: by.to_owned(),
        observer_operation_id: Some(op.id),
    };
    let s = svc
        .store
        .integrations()
        .start_or_join_check_run(&inp)
        .await?;
    Ok((Some(s.run.id), Some(s.joined)))
}

async fn find_observer(
    svc: &Svc,
    op_id: Uuid,
    kind: Sk,
    pid: Option<&str>,
) -> ApiRes<Option<(String, bool)>> {
    let store = svc.store.integrations();
    let mut cands = Vec::new();
    if let Some(r) = store.latest_check_run(kind, pid).await? {
        cands.push(r);
    }
    if kind == Sk::Project
        && let Some(g) = store.latest_check_run(Sk::Global, None).await?
    {
        cands.push(g);
    }
    for run in cands.into_iter().filter(|r| is_active_run(r.state)) {
        let obs = store.list_run_observers(&run.id).await?;
        if let Some(o) = obs.into_iter().find(|o| o.operation_id == op_id) {
            return Ok(Some((run.id, o.joined)));
        }
    }
    Ok(None)
}
