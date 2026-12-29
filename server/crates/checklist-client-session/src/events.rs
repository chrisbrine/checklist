//! Scoped invalidations. The caller persists a cursor only after reconciliation.

use crate::{Error, Session};
use checklist_client_transport::http::send;
pub use checklist_client_transport::sse::{Frame, Sse};
use reqwest::{Method, header::HeaderValue};
use serde_json::Value;
use uuid::Uuid;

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
        let event = match &mut self.0 {
            Some(stream) => next_event(stream).await?,
            None => return Ok(None),
        };
        if matches!(event, None | Some(Event::Reset)) {
            self.0 = None;
        }
        Ok(event)
    }
}

/// The next known event, or `None` when the stream ends.
async fn next_event(stream: &mut Sse) -> Result<Option<Event>, Error> {
    while let Some(frame) = stream.next().await? {
        if let Some(event) = decode_event(frame)? {
            return Ok(Some(event));
        }
    }
    Ok(None)
}

/// The event that one frame carries; frames with an unknown event name are skipped.
fn decode_event(frame: Frame) -> Result<Option<Event>, Error> {
    let event = match frame.event.as_str() {
        "ready" => Event::Ready {
            cursor: frame_cursor(frame.id)?,
        },
        "change" => Event::Change {
            data: serde_json::from_str(&frame.data)
                .map_err(|_| Error::Protocol("invalid invalidation frame"))?,
            cursor: frame_cursor(frame.id)?,
        },
        "checkpoint" => Event::Checkpoint {
            cursor: frame_cursor(frame.id)?,
        },
        "reset" => Event::Reset,
        _ => return Ok(None),
    };
    Ok(Some(event))
}

fn frame_cursor(id: Option<String>) -> Result<String, Error> {
    let cursor = id.ok_or(Error::Protocol("missing event cursor"))?;
    validate_cursor(&cursor)?;
    Ok(cursor)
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

/// One SSE delivery-hint frame carrying an optional parsed hint and its checkpoint.
pub struct DeliveryHintFrame<T> {
    pub hint: Option<T>,
    pub checkpoint: String,
}

/// Validate a 59-character URL-safe base64 delivery-hint SSE checkpoint ID.
pub fn valid_delivery_hint_checkpoint(id: &str) -> bool {
    id.len() == 59
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
}

/// Reject nil recipient or message UUIDs in a parsed delivery-hint payload.
pub fn check_delivery_hint_ids(recipient: Uuid, message: Uuid) -> Result<(), Error> {
    if recipient.is_nil() || message.is_nil() {
        return Err(Error::Protocol("invalid delivery hint identity"));
    }
    Ok(())
}

/// Read the next `delivery` or `ready` SSE frame with a validated checkpoint.
pub async fn next_delivery_hint<T>(
    stream: &mut Sse,
    parse: impl FnOnce(&str) -> Result<T, Error>,
) -> Result<Option<DeliveryHintFrame<T>>, Error> {
    stream
        .next()
        .await?
        .map(|frame| {
            let checkpoint = frame
                .id
                .filter(|id| valid_delivery_hint_checkpoint(id))
                .ok_or(Error::Protocol("invalid delivery hint checkpoint"))?;
            let hint = match frame.event.as_str() {
                "delivery" => Some(parse(&frame.data)?),
                "ready" if frame.data == "{}" => None,
                _ => return Err(Error::Protocol("invalid delivery hint event")),
            };
            Ok(DeliveryHintFrame { hint, checkpoint })
        })
        .transpose()
}
