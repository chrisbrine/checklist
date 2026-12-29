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
        let Some(chunk) = self.response.chunk().await.map_err(|_| Error::Network)? else {
            return Ok(false);
        };
        // HTTP chunks may contain multiple complete events.
        if chunk.len() > self.limit {
            return Err(Error::Protocol("event-stream chunk exceeds the limit"));
        }
        self.buffer.extend_from_slice(&chunk);
        Ok(true)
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
