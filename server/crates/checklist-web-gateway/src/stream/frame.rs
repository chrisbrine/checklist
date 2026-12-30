use axum::body::Bytes;
use checklist_domain::gateway_metrics::SseLineBuffer;
use reqwest::Response;

pub(super) enum FrameOutcome {
    Frame(Bytes),
    Eof,
    Invalid,
}

pub(super) struct Frames {
    upstream: Response,
    chunk: Bytes,
    buf: SseLineBuffer,
}

impl Frames {
    pub(super) fn new(upstream: Response) -> Self {
        Self {
            upstream,
            chunk: Bytes::new(),
            buf: SseLineBuffer::default(),
        }
    }

    pub(super) fn needs_chunk(&self) -> bool {
        self.chunk.is_empty()
    }

    pub(super) fn at_boundary(&self) -> bool {
        self.buf.is_empty()
    }

    pub(super) async fn read_chunk(&mut self) -> Result<bool, ()> {
        loop {
            match self.upstream.chunk().await {
                Ok(Some(chunk)) if chunk.is_empty() => continue,
                Ok(Some(chunk)) => return self.store_chunk(chunk),
                Ok(None) => return Ok(false),
                Err(_) => return Err(()),
            }
        }
    }

    fn store_chunk(&mut self, chunk: Bytes) -> Result<bool, ()> {
        self.chunk = chunk;
        Ok(true)
    }

    pub(super) async fn next(&mut self) -> FrameOutcome {
        if let Some(done) = self.ensure_start().await {
            return done;
        }
        if !self.read_frame_lines().await {
            return FrameOutcome::Invalid;
        }
        match self.buf.take_validated() {
            Some(frame) => FrameOutcome::Frame(Bytes::from(frame)),
            None => FrameOutcome::Invalid,
        }
    }

    async fn ensure_start(&mut self) -> Option<FrameOutcome> {
        if !self.needs_chunk() {
            return None;
        }
        match self.read_chunk().await {
            Ok(true) => None,
            Ok(false) if self.buf.is_empty() => Some(FrameOutcome::Eof),
            Ok(false) | Err(()) => Some(FrameOutcome::Invalid),
        }
    }

    async fn read_frame_lines(&mut self) -> bool {
        loop {
            match self.step_line().await {
                Some(true) => return true,
                Some(false) => continue,
                None => return false,
            }
        }
    }

    async fn step_line(&mut self) -> Option<bool> {
        let (used, done) = self.buf.consume_line(&self.chunk)?;
        let _ = self.chunk.split_to(used);
        if done {
            return Some(true);
        }
        let ok = !self.needs_chunk() || matches!(self.read_chunk().await, Ok(true));
        ok.then_some(false)
    }
}

#[cfg(test)]
fn valid_frame(frame: &[u8]) -> bool {
    checklist_domain::gateway_metrics::valid_browser_sse_frame(frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admits_only_complete_browser_event_shapes() {
        let accepted: &[&[u8]] = &[
            b": heartbeat\n\n",
            b"event: ready\r\nid: sealed_1\r\ndata: {}\r\n\r\n",
            b"event: change\nid: sealed_2\ndata: {\"project_id\":\"p\",\"projection\":\"projects\"}\n\n",
            b"event: change\nid: sealed_3\ndata: {\"project_id\":\"p\",\"projection\":\"history\"}\n\n",
            b"event: change\nid: sealed_4\ndata: {\"project_id\":\"\",\"projection\":\"integration\"}\n\n",
            b"event: reset\ndata: {\"reason\":\"scope_or_window_changed\"}\n\n",
            b"event: reset\ndata: {\"reason\":\"CURSOR_RESET\"}\n\n",
        ];
        assert!(accepted.iter().all(|frame| valid_frame(frame)));
        let rejected: &[&[u8]] = &[
            b"event: change\nid: c\ndata: {}\n",
            b"event: ready\nid: c\ndata: {\"seq\":42}\n\n",
            b"event: reset\ndata: {\"project_id\":\"outside\"}\n\n",
            b"event: change\nid: c\ndata: {\"project_id\":\"p\",\"projection\":\"tickets\",\"seq\":42}\n\n",
            b"event: checkpoint\nid: c\ndata: {}\n\n",
            b"event: ready\nid: a b\ndata: {}\n\n",
            b"event: change\nid: c\nid: d\ndata: {}\n\n",
            b"event: change\nid: c\ndata: {\"a\":\n\n",
            b"event: change\nid: c\ndata: \xff\n\n",
        ];
        assert!(rejected.iter().all(|frame| !valid_frame(frame)));
    }
}
