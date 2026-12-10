use super::{
    Disposition, LiveBinding,
    source::{PendingCapture, REPLAY_WINDOW, SourceSelection, execution::run_source},
};
use crate::commands::{
    Admission, BrokerBinding, Session, canonical_id, known_outcome,
    mcp::{Mcp, rpc_error, tool_error},
    read_reply,
};
use checklist_client_transport::mcp::setup_result;
use serde_json::{Value, json};
use std::{collections::HashMap, io, sync::Arc, time::Duration};
use tokio::{
    runtime::Handle,
    sync::oneshot,
    task::JoinHandle,
    time::{Instant, timeout_at},
};
use uuid::Uuid;

use super::SourceCapture;

impl<V: AsyncFnMut(bool) -> io::Result<Option<Value>>> super::Renewal<'_, V> {
    pub(super) async fn before_source(
        &mut self,
        io: &mut super::BrokerIo<
            '_,
            impl tokio::io::AsyncBufRead + Unpin,
            impl tokio::io::AsyncWrite + Unpin,
        >,
        mcp: &mut Mcp,
        source: Option<&Arc<dyn SourceCapture>>,
        request: &Value,
        deadline: Instant,
    ) -> io::Result<Option<Disposition>> {
        if mcp.source_operations.busy()
            || !source
                .is_some_and(|source| super::source::source_enabled(self.binding, source.as_ref()))
            || !super::source::source_refresh_needed(request, *self.at)
        {
            return Ok(None);
        }
        match io
            .before_renewal(&request["id"], deadline, self.refresh(mcp))
            .await?
        {
            super::BeforeDispatch::Finished(Ok(())) => return Ok(None),
            super::BeforeDispatch::Closed => return Ok(Some(Disposition::Closing)),
            super::BeforeDispatch::Cancelled => {
                io.reply(&super::cancelled(request["id"].clone())).await?;
                return Ok(Some(Disposition::Continue));
            }
            _ => io.reply(&super::refresh_failure(request)).await?,
        }
        Ok(Some(Disposition::Closing))
    }
}

pub(super) const CAPTURE_BUDGET: Duration = Duration::from_secs(4 * 60);
const REPLY_MARGIN: Duration = Duration::from_millis(250);
type Completed = (Value, Option<PendingCapture>);

#[derive(Default)]
pub(in crate::commands::mcp) struct CaptureOperations(HashMap<Uuid, Operation>);

impl CaptureOperations {
    pub(super) fn prune(&mut self, pending: &mut HashMap<Uuid, PendingCapture>) {
        let now = Instant::now();
        self.0.retain(|_, operation| operation.expires_at > now);
        pending.retain(|_, entry| entry.expires_at > now);
    }

    pub(super) async fn make_room(&mut self, pending: &mut HashMap<Uuid, PendingCapture>) -> bool {
        let independent = pending.keys().filter(|id| !self.0.contains_key(id)).count();
        if self.0.len() + independent < crate::commands::mcp::MAX_PENDING {
            return true;
        }
        let done: Vec<_> = self
            .0
            .iter()
            .filter_map(|(id, operation)| match &operation.state {
                State::Running(work, _) if work.is_finished() => Some(*id),
                _ => None,
            })
            .collect();
        for id in done {
            self.wait(id, Instant::now(), pending).await;
        }
        let oldest = self
            .0
            .iter()
            .filter(|(id, operation)| {
                !pending.contains_key(id) && matches!(operation.state, State::Finished(_))
            })
            .min_by_key(|(_, operation)| operation.expires_at)
            .map(|(id, _)| *id);
        oldest.is_some_and(|id| self.0.remove(&id).is_some())
    }

    pub(super) fn busy(&self) -> bool {
        self.0.values().any(|operation| match &operation.state {
            State::Running(work, _) => !work.is_finished(),
            State::Finished(_) => false,
        })
    }

    pub(super) fn get(&self, command: Uuid) -> Option<&Operation> {
        self.0.get(&command)
    }

    pub(super) fn insert(&mut self, command: Uuid, operation: Operation) {
        self.0.insert(command, operation);
    }

    pub(super) fn update(&mut self, command: Uuid, result: &Value) {
        if let Some(operation) = self.0.get_mut(&command) {
            operation.state = State::Finished(result.clone());
        }
    }

    pub(super) async fn wait(
        &mut self,
        command: Uuid,
        deadline: Instant,
        pending: &mut HashMap<Uuid, PendingCapture>,
    ) -> Value {
        let operation = self.0.get_mut(&command).expect("known capture operation");
        let Some((result, replay)) = operation.collect(deadline).await else {
            return operation.result(command);
        };
        if let Some(replay) = replay {
            pending.insert(command, replay);
        }
        operation.state = State::Finished(result);
        operation.result(command)
    }
}

enum State {
    Running(JoinHandle<Completed>, Option<oneshot::Sender<()>>),
    Finished(Value),
}

pub(super) struct Operation {
    pub(super) selection: SourceSelection,
    expires_at: Instant,
    state: State,
}

impl Operation {
    pub(super) fn start(
        session: &Session,
        binding: &BrokerBinding,
        source: &Arc<dyn SourceCapture>,
        selection: SourceSelection,
        registration: Admission,
    ) -> Self {
        let deadline = Instant::now() + CAPTURE_BUDGET;
        let runtime = Handle::current();
        let (stop, stopped) = oneshot::channel();
        let (session, binding, host, args) = (
            session.clone(),
            binding.clone(),
            Arc::clone(source),
            selection.clone(),
        );
        // The existing broker exchange futures can hold thread-local supervisor borrows.
        // Drive this owned operation on the blocking lane with the broker's I/O driver.
        let work = tokio::task::spawn_blocking(move || {
            let capture = run_source(session, binding, host, args, registration, deadline);
            runtime.block_on(while_attached(stopped, capture))
        });
        Self {
            selection,
            expires_at: deadline + REPLAY_WINDOW,
            state: State::Running(work, Some(stop)),
        }
    }

    async fn collect(&mut self, deadline: Instant) -> Option<Completed> {
        let State::Running(work, _) = &mut self.state else {
            return None;
        };
        let deadline = deadline.checked_sub(REPLY_MARGIN).unwrap_or(deadline);
        let completion = timeout_at(deadline, work).await.ok()?;
        Some(completion.unwrap_or_else(|_| failed()))
    }

    fn result(&self, command: Uuid) -> Value {
        match &self.state {
            State::Finished(reply) => reply.clone(),
            State::Running(_, _) => setup_result(json!({
                "command_id":command,"command_outcome":"accepted",
                "operation_id":command,"state":"running",
            })),
        }
    }
}

async fn while_attached(
    stopped: oneshot::Receiver<()>,
    capture: impl Future<Output = Completed>,
) -> Completed {
    tokio::select! {
        biased;
        _ = stopped => failed(),
        _result = capture => _result,
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        if let State::Running(work, stop) = &mut self.state {
            // Dropping the sender wakes an already running operation.
            drop(stop.take());
            work.abort();
        }
    }
}

fn failed() -> Completed {
    let error = tool_error(
        Value::Null,
        "SOURCE_CAPTURE_FAILED",
        "Source capture failed.",
        None,
    );
    (error["result"].clone(), None)
}

pub(super) async fn read(
    mcp: &mut Mcp,
    request: &Value,
    deadline: Instant,
    check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Option<Value> {
    let params = &request["params"];
    let wait = match params["name"].as_str()? {
        "operation_get" => false,
        "operation_wait" => true,
        _ => return None,
    };
    let args = &params["arguments"];
    let command = canonical_id(args["operation_id"].as_str()?).ok()?;
    mcp.source_operations.prune(&mut mcp.source_stages);
    let selection = mcp.source_operations.get(command)?.selection.clone();
    let id = &request["id"];
    if request["jsonrpc"] != "2.0" || !(id.is_string() || id.is_i64() || id.is_u64()) {
        return Some(rpc_error(id.clone(), -32600, "Invalid Request"));
    }
    let Some(end) = read_deadline(args, wait, deadline) else {
        return Some(rpc_error(id.clone(), -32602, "Invalid params"));
    };
    if check.verify().await.is_err()
        || args
            .get("project_id")
            .is_some_and(|requested| requested != &selection.project_id)
    {
        return Some(tool_error(
            id.clone(),
            "OPERATION_NOT_FOUND",
            "Operation not found.",
            None,
        ));
    }
    let result = mcp
        .source_operations
        .wait(command, end, &mut mcp.source_stages)
        .await;
    if let Err(error) = authorize_result(&mcp.session, command, &selection, &result, check).await {
        return Some(super::source::failure_reply(id.clone(), error));
    }
    Some(json!({"jsonrpc":"2.0","id":id,"result":read_result(command, result, wait)}))
}

pub(super) async fn authorize_result(
    session: &Session,
    command: Uuid,
    selection: &SourceSelection,
    result: &Value,
    check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Result<(), super::source::CaptureFailure> {
    let applied = |value| {
        matches!(
            known_outcome(value, command),
            Some("succeeded" | "committed")
        )
    };
    if !applied(&result["structuredContent"]) {
        selection.read_ticket(session, check).await?;
        return Ok(());
    }
    let query = [("project_id".into(), selection.project_id.clone())];
    let request = session.request_with_query(
        reqwest::Method::GET,
        &["v1", "commands", &command.to_string()],
        &query,
    );
    let receipt = check.send(read_reply(request)).await?;
    if !applied(&receipt) {
        return Err(super::source::refusal("OPERATION_NOT_FOUND"));
    }
    Ok(())
}

fn read_deadline(args: &Value, wait: bool, deadline: Instant) -> Option<Instant> {
    let seconds = match (wait, args.get("timeout_seconds")) {
        (false, None) => 0.0,
        (true, None) => 45.0,
        (true, Some(value)) => value.as_f64().filter(|n| (0.0..=45.0).contains(n))?,
        _ => return None,
    };
    Some(deadline.min(Instant::now() + Duration::from_secs_f64(seconds) + REPLY_MARGIN))
}

fn read_result(command: Uuid, mut result: Value, wait: bool) -> Value {
    let error = result["isError"] == true;
    let data = &mut result["structuredContent"];
    let finished = data["command_outcome"] != "accepted";
    data["command_id"] = json!(command);
    data["operation_id"] = json!(command);
    if finished {
        set_finished_state(data, error);
    }
    if wait {
        data["wait"] = json!({"finished":finished});
    }
    result["content"][0]["text"] = json!(data.to_string());
    result
}

fn set_finished_state(data: &mut Value, error: bool) {
    let state = match data["command_outcome"].as_str() {
        Some("unknown") => "unknown",
        _ if error => "failed",
        _ => "succeeded",
    };
    data["state"] = json!(state);
}

#[cfg(test)]
mod tests;
