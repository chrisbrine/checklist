use crate::assembly::Assembly;
use checklist_client::commands::{
    Error,
    events::{Event, Start},
};
use reqwest::{Response, header};

/// The Rust agent client refuses owner credentials. Use the signed app's
/// wire contract directly for the owner SSE cases.
pub(super) struct OwnerEvents {
    response: Response,
    buffer: Vec<u8>,
}

impl OwnerEvents {
    pub(super) async fn connect(server: &Assembly, start: Start<'_>) -> Result<Self, Error> {
        let response = Self::request(server, start)
            .header(header::ACCEPT, "text/event-stream")
            .send()
            .await
            .map_err(|_| Error::Network)?;
        if !response.status().is_success() {
            return Err(Error::Http(response.status()));
        }
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/event-stream"
        );
        assert!(
            response
                .headers()
                .get(header::CONTENT_ENCODING)
                .is_none_or(|value| value == "identity")
        );
        assert_eq!(response.headers()["x-accel-buffering"], "no");
        Ok(Self {
            response,
            buffer: Vec::new(),
        })
    }

    pub(super) fn request(server: &Assembly, start: Start<'_>) -> reqwest::RequestBuilder {
        let owner = &server.db.owner;
        match start {
            Start::Current => server.get("/v1/events", owner),
            Start::Bootstrap(cursor) => {
                server.get_query("/v1/events", owner, &[("cursor", cursor)])
            }
            Start::Resume(cursor) => server
                .get("/v1/events", owner)
                .header("Last-Event-ID", cursor),
        }
    }

    pub(super) async fn next(&mut self) -> Result<Option<Event>, Error> {
        read_next_event(self).await
    }

    async fn frame_end(&mut self) -> Result<Option<usize>, Error> {
        read_frame_end(self).await
    }

    fn read_frame(&mut self, end: usize) -> Result<Option<Event>, Error> {
        let frame = std::str::from_utf8(&self.buffer[..end])
            .map_err(|_| Error::Protocol("invalid SSE frame"))?;
        let event = parse_frame(frame)?;
        self.buffer.drain(..end + 2);
        Ok(event)
    }
}

async fn read_next_event(events: &mut OwnerEvents) -> Result<Option<Event>, Error> {
    loop {
        let Some(end) = events.frame_end().await? else {
            return Ok(None);
        };
        let event = events.read_frame(end)?;
        if event.is_some() {
            return Ok(event);
        }
    }
}

async fn read_frame_end(events: &mut OwnerEvents) -> Result<Option<usize>, Error> {
    loop {
        if let Some(end) = events.buffer.windows(2).position(|bytes| bytes == b"\n\n") {
            return Ok(Some(end));
        }
        let Some(chunk) = events.response.chunk().await.map_err(|_| Error::Network)? else {
            return Ok(None);
        };
        if events.buffer.len() + chunk.len() > 512 * 1024 {
            return Err(Error::Protocol("oversized SSE frame"));
        }
        events.buffer.extend_from_slice(&chunk);
    }
}

fn parse_frame(frame: &str) -> Result<Option<Event>, Error> {
    let field = |prefix| frame.lines().find_map(|line| line.strip_prefix(prefix));
    let cursor = || {
        field("id: ")
            .filter(|token| !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()))
            .map(str::to_owned)
            .ok_or(Error::Protocol("missing sealed event cursor"))
    };
    let data = || field("data: ").ok_or(Error::Protocol("missing event data"));
    match field("event: ") {
        Some("change") => Ok(Some(Event::Change {
            cursor: cursor()?,
            data: serde_json::from_str(data()?)
                .map_err(|_| Error::Protocol("invalid invalidation"))?,
        })),
        Some("ready") => {
            assert_eq!(data()?, "{}");
            Ok(Some(Event::Ready { cursor: cursor()? }))
        }
        Some("checkpoint") => Ok(Some(Event::Checkpoint { cursor: cursor()? })),
        Some("reset") => {
            assert!(field("id: ").is_none());
            Ok(Some(Event::Reset))
        }
        _ => Ok(None),
    }
}
