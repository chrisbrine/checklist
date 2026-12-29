//! One broker request, including cancellation and dispatch acknowledgment.

use super::{Channel, Instant, StdioInput, Value, io, listen, unsent::timed_out, write_frame};
use checklist_client::{
    commands::mcp::channel::{
        cancel_request, dispatch_acknowledgment, dispatched_command, stamp_deadline,
    },
    shim_protocol::validate_broker_response,
};
use uuid::Uuid;

impl Channel {
    pub(super) async fn exchange_frame(
        &mut self,
        request: &Value,
        cutoff: Instant,
        mut stdio: Option<&mut StdioInput>,
        cancelled: &mut bool,
        dispatched: &mut Option<Uuid>,
    ) -> io::Result<Option<Value>> {
        let id = &request["id"];
        if Instant::now() >= cutoff {
            return Ok(Some(timed_out(request)));
        }
        if !self.handshake(&mut stdio, id).await? {
            return Ok(None);
        }
        if Instant::now() >= cutoff {
            return Ok(Some(timed_out(request)));
        }
        let mut outgoing = request.clone();
        stamp_deadline(&mut outgoing, cutoff)?;
        write_frame(&mut self.output, &outgoing).await?;
        self.receive_reply(id, cutoff, &mut stdio, cancelled, dispatched)
            .await
    }

    async fn receive_reply(
        &mut self,
        id: &Value,
        cutoff: Instant,
        stdio: &mut Option<&mut StdioInput>,
        cancelled: &mut bool,
        dispatched: &mut Option<Uuid>,
    ) -> io::Result<Option<Value>> {
        let mut response = tokio::select! {
            biased;
            _cancellation = listen(stdio, Some(id)) => {
                _cancellation?;
                *cancelled = true;
                write_frame(&mut self.output, &cancel_request(id)).await?;
                self.read().await?
            }
            _response = self.read() => _response?,
        };
        let notice = dispatched_command(&response, id)?;
        if let Some(command) = notice
            && !*cancelled
        {
            self.acknowledge(id, command, cutoff, dispatched).await?;
        }
        if notice.is_some() {
            response = self.read_dispatched(stdio).await?;
        }
        validate_broker_response(&response, id)?;
        Ok((!*cancelled).then_some(response))
    }

    async fn read_dispatched(&mut self, stdio: &mut Option<&mut StdioInput>) -> io::Result<Value> {
        tokio::select! {
            _stdin_error = listen(stdio, None) => {
                _stdin_error?;
                unreachable!("listening without a request ID cannot cancel");
            }
            _response = self.read() => _response,
        }
    }

    async fn acknowledge(
        &mut self,
        id: &Value,
        command: Option<Uuid>,
        cutoff: Instant,
        dispatched: &mut Option<Uuid>,
    ) -> io::Result<()> {
        if Instant::now() >= cutoff {
            return Err(io::Error::other(
                "Checklist broker dispatch notice arrived late",
            ));
        }
        // Once acknowledgment starts, the write may have committed.
        *dispatched = command;
        write_frame(&mut self.output, &dispatch_acknowledgment(id, command)).await
    }
}
