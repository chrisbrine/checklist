use super::*;
use crate::commands::Session;
use tokio::sync::watch;

/// MCP state for one proven thread, selected by the host before dispatch.
pub struct SharedEnrollment {
    /// The enrollment that this entry serves: its session and generation. Read only.
    pub enrolled: Enrollment,
    source: Option<Arc<dyn SourceCapture>>,
    mcp: Mcp,
    refresh_at: Instant,
}

impl SharedEnrollment {
    pub fn new(enrolled: Enrollment, source: Option<Arc<dyn SourceCapture>>) -> Self {
        let refresh_at = refresh_deadline(&enrolled);
        let mcp = Mcp::new(enrolled.session.clone());
        Self {
            enrolled,
            source,
            mcp,
            refresh_at,
        }
    }

    /// Enroll one conversation on a shared channel with optional local file staging.
    pub async fn enroll(
        machine: &Machine,
        binding: &BrokerBinding,
        verify: &mut impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
        source: Option<Arc<dyn SourceCapture>>,
    ) -> Result<Self, Error> {
        let mut check = LiveBinding::new(source.as_ref(), verify);
        let enrolled = machine
            .enroll(binding, &mut check)
            .await
            .map_err(|e| check.bootstrap_error(e))?;
        Ok(Self::new(enrolled, source))
    }

    pub fn expired(&self) -> bool {
        Instant::from_std(self.enrolled.expires_at) <= Instant::now()
    }
    pub fn live_session(&self) -> watch::Receiver<Session> {
        self.mcp.live_session.subscribe()
    }
    pub fn can_release_checkout(&mut self) -> bool {
        self.mcp.can_release_checkout()
    }
    pub(crate) fn refresh_due(&self) -> bool {
        Instant::now() >= self.refresh_at
    }

    /// Refresh a resumed enrollment when due, keeping its authorization generation.
    pub async fn refresh_if_due(
        &mut self,
        machine: &Machine,
        verify: &mut impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
    ) -> Result<(), Error> {
        if !self.refresh_due() {
            return Ok(());
        }
        let binding = self.enrolled.binding.clone();
        let mut check = LiveBinding::new(self.source.as_ref(), verify);
        let refresh = machine.refresh_session(&mut self.enrolled, &binding, &mut check);
        timeout(REFRESH_BUDGET, refresh)
            .await
            .map_err(|_| Error::Protocol("session refresh timed out"))?
            .map_err(|error| check.bootstrap_error(error))?;
        update_session(&mut self.mcp, &self.enrolled);
        self.refresh_at = refresh_deadline(&self.enrolled);
        Ok(())
    }

    pub async fn discover(
        &mut self,
        verify: &mut impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
    ) -> Result<Vec<Value>, Error> {
        let deadline = Instant::now() + REFRESH_BUDGET;
        let mut check = LiveBinding::new(self.source.as_ref(), verify);
        let discover = super::super::catalog::tool_definitions(&mut self.mcp, deadline, &mut check);
        let mut tools = timeout_at(deadline, discover)
            .await
            .map_err(|_| Error::Protocol("tool catalog discovery timed out"))?
            .map_err(|error| check.bootstrap_error(error))?;
        if self
            .source
            .as_ref()
            .is_some_and(|s| source::source_enabled(&self.enrolled.binding, s.as_ref()))
        {
            tools.push(source::source_tool());
        }
        Ok(tools)
    }

    fn refresh_needed(&self, binding: &BrokerBinding, request: &Value, deadline: Instant) -> bool {
        if Instant::now() >= self.refresh_at {
            return true;
        }
        if (attachment_byte_call(request) || source_operation::is_wait(request))
            && deadline >= Instant::from_std(self.enrolled.expires_at)
        {
            return true;
        }
        !self.mcp.source_operations.busy()
            && self
                .source
                .as_ref()
                .is_some_and(|s| source::source_enabled(binding, s.as_ref()))
            && source::source_refresh_needed(request, self.refresh_at)
    }

    pub async fn exchange(
        &mut self,
        machine: &mut Machine,
        io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        mut verify: impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
        request: Value,
        deadline: Instant,
    ) -> io::Result<Option<BrokerReply>> {
        let binding = self.enrolled.binding.clone();
        let due = self.refresh_needed(&binding, &request, deadline);
        let outcome = if due {
            let mut check = LiveBinding::new(self.source.as_ref(), &mut verify);
            let renewal = renew(machine, &mut self.enrolled, &binding, &mut check);
            io.before_renewal(&request["id"], deadline, renewal).await?
        } else {
            BeforeDispatch::Finished(Ok(()))
        };
        match outcome {
            BeforeDispatch::Closed => return Ok(None),
            BeforeDispatch::Finished(Ok(())) if due => {
                update_session(&mut self.mcp, &self.enrolled);
                self.refresh_at = refresh_deadline(&self.enrolled);
            }
            BeforeDispatch::Finished(Ok(())) => {}
            BeforeDispatch::Cancelled => {
                update_session(&mut self.mcp, &self.enrolled);
                self.refresh_at = refresh_deadline(&self.enrolled);
                return Ok(Some((
                    cancelled(request["id"].clone()),
                    Disposition::Continue,
                )));
            }
            _ => return Ok(Some((refresh_failure(&request), Disposition::Revoked))),
        }
        let window = RequestWindow {
            id: request["id"].clone(),
            replay: requested_write_id(&request),
            deadline,
        };
        io.exchange(
            &mut self.mcp,
            &binding,
            (self.source.as_ref(), &mut verify),
            request,
            window,
        )
        .await
    }
}

impl Mcp {
    pub(in crate::commands::mcp) fn can_release_checkout(&mut self) -> bool {
        self.stages.prune();
        self.source_operations.prune(&mut self.source_stages);
        self.pending.is_empty()
            && self.stages.is_empty()
            && self.source_stages.is_empty()
            && self.source_operations.is_empty()
    }
}

impl<'a, R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin> BrokerIo<'a, R, W> {
    pub(super) async fn before_renewal(
        &mut self,
        id: &Value,
        deadline: Instant,
        renewal: impl Future<Output = io::Result<()>>,
    ) -> io::Result<BeforeDispatch<io::Result<()>>> {
        let mut renewal = pin!(renewal);
        match self.before_dispatch(id, deadline, &mut renewal).await? {
            BeforeDispatch::Cancelled => Ok(
                match checklist_client_transport::frames::while_shim_idle(self.reader, renewal)
                    .await
                {
                    Some(Ok(())) => BeforeDispatch::Cancelled,
                    Some(error) => BeforeDispatch::Finished(error),
                    None => BeforeDispatch::Closed,
                },
            ),
            other => Ok(other),
        }
    }

    pub fn new(reader: &'a mut R, writer: &'a mut W) -> Self {
        Self {
            reader,
            writer,
            buffer: Vec::new(),
        }
    }

    pub async fn next_request(&mut self) -> io::Result<Option<Value>> {
        let frame = read_frame_into(self.reader, FRAME_BYTES, &mut self.buffer).await?;
        frame.as_deref().map(decode_frame).transpose()
    }

    pub async fn before_dispatch<T>(
        &mut self,
        id: &Value,
        deadline: Instant,
        effect: impl Future<Output = T>,
    ) -> io::Result<BeforeDispatch<T>> {
        tokio::select! {
            biased;
            _frame = self.next_request() => match _frame? {
                None => Ok(BeforeDispatch::Closed),
                Some(frame) if frame == cancel_request(id) => Ok(BeforeDispatch::Cancelled),
                _ => Err(io::Error::other("unexpected Checklist broker control frame")),
            },
            _ = sleep_until(deadline) => Ok(BeforeDispatch::Expired),
            _result = effect => Ok(BeforeDispatch::Finished(_result)),
        }
    }
}

pub enum BeforeDispatch<T> {
    Finished(T),
    Cancelled,
    Expired,
    Closed,
}
