//! Scoped invalidations. The caller persists a cursor only after reconciliation.

use crate::commands::{Error, Session, check_encoding, media_type, send};
use reqwest::{Method, Response, header::HeaderValue};
use serde_json::Value;

const MAX_EVENT_BYTES: usize = 256 * 1024;
const CURSOR_BYTES: usize = 4096;

pub enum Start<'a> {
    Current,
    Bootstrap(&'a str),
    Resume(&'a str),
}

#[derive(Debug, PartialEq)]
pub enum Event {
    Ready { cursor: String },
    Change { cursor: String, data: Value },
    Checkpoint { cursor: String },
    Reset,
}

pub struct Events(Option<Sse>);

impl Events {
    pub async fn connect(session: &Session, start: Start<'_>) -> Result<Self, Error> {
        let query = if let Start::Bootstrap(cursor) = start {
            validate_cursor(cursor)?;
            vec![("cursor".to_owned(), cursor.to_owned())]
        } else {
            Vec::new()
        };
        let mut request = session
            .request_with_query(Method::GET, &["v1", "events"], &query)
            .header("accept", "text/event-stream");
        match start {
            Start::Current | Start::Bootstrap(_) => {}
            Start::Resume(cursor) => {
                validate_cursor(cursor)?;
                let mut value = HeaderValue::from_str(cursor)
                    .map_err(|_| Error::Invalid("invalid event cursor"))?;
                value.set_sensitive(true);
                request = request.header("last-event-id", value);
            }
        }
        let response = send(request).await?;
        if !response.status().is_success() {
            return Err(Error::Http(response.status()));
        }
        Ok(Self(Some(Sse::new(response, MAX_EVENT_BYTES)?)))
    }

    /// On a disconnect reconnect from the last applied cursor. After Reset,
    /// discard the cursor and re-bootstrap. A 401/403 requires renewed authority.
    pub async fn next(&mut self) -> Result<Option<Event>, Error> {
        let Some(stream) = &mut self.0 else {
            return Ok(None);
        };
        while let Some(frame) = stream.next().await? {
            let cursor = || {
                let cursor = frame.id.ok_or(Error::Protocol("missing event cursor"))?;
                validate_cursor(&cursor)?;
                Ok::<_, Error>(cursor)
            };
            match frame.event.as_str() {
                "ready" => return Ok(Some(Event::Ready { cursor: cursor()? })),
                "change" => {
                    let data = serde_json::from_str(&frame.data)
                        .map_err(|_| Error::Protocol("invalid invalidation frame"))?;
                    return Ok(Some(Event::Change {
                        cursor: cursor()?,
                        data,
                    }));
                }
                "checkpoint" => return Ok(Some(Event::Checkpoint { cursor: cursor()? })),
                "reset" => {
                    self.0 = None;
                    return Ok(Some(Event::Reset));
                }
                _ => {}
            }
        }
        self.0 = None;
        Ok(None)
    }
}

fn validate_cursor(cursor: &str) -> Result<(), Error> {
    if cursor.is_empty()
        || cursor.len() > CURSOR_BYTES
        || !cursor.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(Error::Invalid("invalid event cursor"));
    }
    Ok(())
}

#[derive(Default)]
pub(crate) struct Frame {
    pub(crate) event: String,
    pub(crate) id: Option<String>,
    pub(crate) data: String,
    has_data: bool,
}

pub(crate) struct Sse {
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
    pub(crate) fn new(response: Response, limit: usize) -> Result<Self, Error> {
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

    pub(crate) async fn next(&mut self) -> Result<Option<Frame>, Error> {
        loop {
            self.skip_pending_lf();
            let end = self.buffer[self.scanned..]
                .iter()
                .position(|byte| matches!(byte, b'\r' | b'\n'))
                .map(|offset| self.scanned + offset);
            if end.is_none() && !self.read_chunk().await? {
                return Ok(None);
            }
            if let Some(end) = end
                && let Some(frame) = self.consume_line(end)?
            {
                return Ok(Some(frame));
            }
        }
    }

    fn skip_pending_lf(&mut self) {
        if self.skip_lf && self.consumed < self.buffer.len() {
            if self.buffer[self.consumed] == b'\n' {
                self.consumed += 1;
                self.scanned = self.consumed;
            }
            self.skip_lf = false;
        }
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
            "data" => {
                if self.frame.has_data {
                    self.frame.data.push('\n');
                }
                self.frame.has_data = true;
                self.frame.data.push_str(value);
            }
            _ => {}
        }
        Ok(None)
    }
}
