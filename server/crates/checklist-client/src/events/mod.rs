//! Scoped invalidations. The caller persists a cursor only after reconciliation.

use crate::commands::{Error, Session, send};
pub use checklist_client_transport::sse::{Frame, Sse};
use reqwest::{Method, header::HeaderValue};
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
