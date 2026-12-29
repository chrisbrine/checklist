use crate::{
    Error,
    http::{check_encoding, media_type, send},
};
use checklist_domain::communication::container_relay::{
    CONTAINER_HINT_SSE_LIMIT, WAKE_CONTEXT_HEADER, WAKE_CONTEXT_VERSION,
};
use reqwest::{RequestBuilder, Response};

#[derive(Default)]
pub struct Frame {
    pub event: String,
    pub id: Option<String>,
    pub data: String,
    has_data: bool,
}

impl Frame {
    fn add_data(&mut self, value: &str) {
        if self.has_data {
            self.data.push('\n');
        }
        self.has_data = true;
        self.data.push_str(value);
    }
}

pub struct Sse {
    response: Response,
    buffer: Vec<u8>,
    consumed: usize,
    scanned: usize,
    pending: Vec<u8>,
    pending_offset: usize,
    frame: Frame,
    frame_bytes: usize,
    limit: usize,
    started: bool,
    skip_lf: bool,
}

impl Sse {
    pub fn new(response: Response, limit: usize) -> Result<Self, Error> {
        check_encoding(&response)?;
        if !media_type(&response, "text/event-stream") {
            return Err(Error::Protocol("expected an event-stream response"));
        }
        Ok(Self {
            response,
            buffer: Vec::new(),
            consumed: 0,
            scanned: 0,
            pending: Vec::new(),
            pending_offset: 0,
            frame: Frame::default(),
            frame_bytes: 0,
            limit,
            started: false,
            skip_lf: false,
        })
    }

    pub async fn next(&mut self) -> Result<Option<Frame>, Error> {
        loop {
            self.skip_pending_lf();
            let frame = match self.line_end() {
                Some(end) => self.consume_line(end)?,
                None if !self.read_chunk().await? => return Ok(None),
                None => None,
            };
            match frame {
                Some(_) => return Ok(frame),
                None => continue,
            }
        }
    }

    fn line_end(&self) -> Option<usize> {
        self.buffer[self.scanned..]
            .iter()
            .position(|byte| matches!(byte, b'\r' | b'\n'))
            .map(|offset| self.scanned + offset)
    }

    fn skip_pending_lf(&mut self) {
        if !self.skip_lf || self.consumed >= self.buffer.len() {
            return;
        }
        if self.buffer[self.consumed] == b'\n' {
            self.consumed += 1;
            self.scanned = self.consumed;
        }
        self.skip_lf = false;
    }

    async fn read_chunk(&mut self) -> Result<bool, Error> {
        self.scanned = self.buffer.len() - self.consumed;
        if self.scanned + self.frame_bytes > self.limit {
            return Err(Error::Protocol("event exceeds the frame limit"));
        }
        self.buffer.drain(..self.consumed);
        self.consumed = 0;
        while self.pending_offset >= self.pending.len() {
            self.clear_pending();
            match self.response.chunk().await.map_err(|_| Error::Network)? {
                Some(chunk) => self.pending.extend_from_slice(&chunk),
                None => return Ok(false),
            }
        }
        let step = self
            .limit
            .saturating_add(1)
            .saturating_sub(self.buffer.len())
            .max(1);
        let end = self
            .pending_offset
            .saturating_add(step)
            .min(self.pending.len());
        self.buffer
            .extend_from_slice(&self.pending[self.pending_offset..end]);
        self.pending_offset = end;
        if self.pending_offset >= self.pending.len() {
            self.clear_pending();
        }
        Ok(true)
    }

    fn clear_pending(&mut self) {
        self.pending_offset = 0;
        if self.pending.capacity() > self.limit.saturating_mul(8).max(16 * 1024) {
            self.pending = Vec::new();
        } else {
            self.pending.clear();
        }
    }

    fn consume_line(&mut self, end: usize) -> Result<Option<Frame>, Error> {
        self.frame_bytes += end - self.consumed + 1;
        if self.frame_bytes > self.limit {
            return Err(Error::Protocol("event exceeds the frame limit"));
        }
        let mut line = std::str::from_utf8(&self.buffer[self.consumed..end])
            .map_err(|_| Error::Protocol("invalid UTF-8 event"))?;
        if !self.started {
            line = line.strip_prefix('\u{feff}').unwrap_or(line);
            self.started = true;
        }
        self.skip_lf = self.buffer[end] == b'\r';
        self.consumed = end + 1;
        self.scanned = self.consumed;
        if line.is_empty() {
            self.frame_bytes = 0;
            let frame = std::mem::take(&mut self.frame);
            return Ok(frame.has_data.then_some(frame));
        }
        if line.starts_with(':') && self.frame_bytes == line.len() + 1 {
            self.frame_bytes = 0;
            return Ok(None);
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => self.frame.event = value.to_owned(),
            "id" if !value.contains('\0') => self.frame.id = Some(value.to_owned()),
            "data" => self.frame.add_data(value),
            _ => {}
        }
        Ok(None)
    }

    pub async fn open_delivery_hints(
        mut request: RequestBuilder,
        checkpoint: Option<&str>,
        wake_context: bool,
    ) -> Result<Self, Error> {
        request = request.header("accept", "text/event-stream");
        if wake_context {
            request = request.header(WAKE_CONTEXT_HEADER, WAKE_CONTEXT_VERSION);
        }
        if let Some(checkpoint) = checkpoint {
            request = request.header("last-event-id", checkpoint);
        }
        let response = send(request).await?;
        if !response.status().is_success() {
            return Err(Error::Http(response.status()));
        }
        let limit = if wake_context {
            CONTAINER_HINT_SSE_LIMIT
        } else {
            1024
        };
        Self::new(response, limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    async fn serve_sse(body: Vec<u8>, limit: usize) -> Sse {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut req = [0u8; 1024];
            let _ = socket.read(&mut req).await;
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let mut packet = header.into_bytes();
            packet.extend_from_slice(&body);
            // Send headers + full SSE payload in a single write so TCP delivers one >limit chunk.
            socket.write_all(&packet).await.unwrap();
            let _ = socket.shutdown().await;
        });
        let _ = rustls::crypto::ring::default_provider().install_default();
        let resp = reqwest::Client::new()
            .get(format!("http://{addr}/events"))
            .send()
            .await
            .unwrap();
        Sse::new(resp, limit).unwrap()
    }

    fn multi_event_payload(count: usize) -> Vec<u8> {
        let pad = "x".repeat(80);
        let mut body = Vec::new();
        for i in 0..count {
            let event = format!(
                "event: hint\nid: cp-{i}\ndata: {{\"recipient_session_id\":\"00000000-0000-0000-0000-00000000000{i}\",\"message_id\":\"11111111-1111-1111-1111-11111111111{i}\",\"padding\":\"{pad}\"}}\n\n"
            );
            body.extend_from_slice(event.as_bytes());
        }
        body
    }

    async fn collect_hint_ids(sse: &mut Sse) -> Vec<String> {
        let mut ids = Vec::new();
        while let Some(frame) = sse.next().await.unwrap() {
            assert_eq!(frame.event, "hint");
            ids.push(frame.id.unwrap());
        }
        ids
    }

    #[tokio::test]
    async fn multi_event_chunk_exceeding_single_event_limit_is_parsed_incrementally() {
        let body = multi_event_payload(8);
        assert!(body.len() > 1024, "combined chunk must exceed 1 KiB limit");
        let mut sse = serve_sse(body, 1024).await;
        let ids = collect_hint_ids(&mut sse).await;
        assert_eq!(ids.len(), 8);
        assert_eq!(ids[0], "cp-0");
        assert_eq!(ids[7], "cp-7");
    }

    #[tokio::test]
    async fn single_event_at_exact_limit_and_crlf_across_slice_boundary_succeed() {
        // Line 1: "data: " (6) + 1016 bytes + "\r\n" -> consume_line counts 1023 bytes + 1 for blank "\r\n" = 1024.
        let mut body = Vec::new();
        body.extend_from_slice(b"data: ");
        body.extend_from_slice(&vec![b'a'; 1016]);
        body.extend_from_slice(b"\r\n\r\ndata: second\r\n\r\n");
        let mut sse = serve_sse(body, 1024).await;
        let first = sse.next().await.unwrap().unwrap();
        assert_eq!(first.data.len(), 1016);
        let second = sse.next().await.unwrap().unwrap();
        assert_eq!(second.data, "second");
        assert!(sse.next().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn single_oversized_event_inside_large_chunk_is_rejected() {
        let single_line = format!("data: {}\n\n", "z".repeat(1200));
        let mut sse = serve_sse(single_line.into_bytes(), 1024).await;
        assert!(matches!(
            sse.next().await,
            Err(Error::Protocol("event exceeds the frame limit"))
        ));

        let multi_line = format!("data: {}\ndata: {}\n\n", "a".repeat(600), "b".repeat(600));
        let mut sse = serve_sse(multi_line.into_bytes(), 1024).await;
        assert!(matches!(
            sse.next().await,
            Err(Error::Protocol("event exceeds the frame limit"))
        ));
    }
}
