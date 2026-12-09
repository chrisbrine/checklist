use super::{
    Mcp, channel, existing_id, known_outcome,
    transfer_commit::{CommitRetry, in_flight},
};
use crate::commands::{Error, Session};
pub(super) use checklist_client_transport::mcp::request_body;
use reqwest::Method;
use serde_json::Value;
use std::{pin::pin, time::Duration};
use tokio::time::{Instant, timeout, timeout_at};
use uuid::Uuid;

const WRITE_ATTEMPT: Duration = Duration::from_secs(22);
const LIVE_CHECK_INTERVAL: Duration = Duration::from_secs(1);

impl Mcp {
    pub(super) async fn retry_attachment(
        &self,
        reply: Result<Value, Error>,
        id: &Value,
        params: &Value,
        (command, deadline): (Uuid, Instant),
        check: &mut channel::LiveBinding<
            '_,
            impl AsyncFnMut(bool) -> std::io::Result<Option<Value>>,
        >,
    ) -> Result<Value, Error> {
        let mut reply = reply?;
        let mut retry = CommitRetry::new(deadline);
        while in_flight(&reply["result"]["structuredContent"], command) && retry.ready().await {
            let attempt = self.replay_attachment(id, params, (command, deadline), check);
            match timeout_at(retry.cutoff, attempt).await {
                Ok(result) => reply = result?,
                Err(_) => break,
            }
        }
        Ok(reply)
    }

    async fn replay_attachment(
        &self,
        id: &Value,
        params: &Value,
        (command, deadline): (Uuid, Instant),
        check: &mut channel::LiveBinding<
            '_,
            impl AsyncFnMut(bool) -> std::io::Result<Option<Value>>,
        >,
    ) -> Result<Value, Error> {
        check.verify().await.map_err(|_| Error::Unknown(command))?;
        self.pending_reply(id, params, command, Some(deadline), check)
            .await
            .map_err(|_| Error::Unknown(command))
    }

    pub(super) async fn pending_reply(
        &self,
        id: &Value,
        params: &Value,
        command: Uuid,
        deadline: Option<Instant>,
        check: &mut channel::LiveBinding<
            '_,
            impl AsyncFnMut(bool) -> std::io::Result<Option<Value>>,
        >,
    ) -> Result<Value, Error> {
        let attempt = post(
            &self.session,
            id,
            "tools/call",
            params,
            WRITE_ATTEMPT,
            deadline,
        );
        let mut attempt = pin!(attempt);
        let reply = loop {
            match timeout(LIVE_CHECK_INTERVAL, attempt.as_mut()).await {
                Ok(reply) => break reply,
                Err(_) => check.verify().await.map_err(|_| Error::Unknown(command))?,
            }
        };
        let reply = reply.inspect_err(|error| check.fence_http(error))?;
        let result = &reply["result"];
        let data = &result["structuredContent"];
        if let Some(server_id) = data.get("command_id")
            && existing_id(Some(server_id)).ok() != Some(Some(command))
        {
            return Err(Error::Protocol("command reply has a different ID"));
        }
        if known_outcome(data, command).is_none()
            && data["command_outcome"] != "unknown"
            && result["isError"] != true
            && reply["error"]["code"] != -32602
        {
            return Err(Error::Protocol("missing command outcome"));
        }
        Ok(reply)
    }
}

pub(super) async fn post(
    session: &Session,
    id: &Value,
    method: &str,
    params: &Value,
    budget: Duration,
    deadline: Option<Instant>,
) -> Result<Value, Error> {
    let request = session.request(Method::POST, &["mcp"]);
    checklist_client_transport::mcp::post(request, id, method, params, budget, deadline).await
}
