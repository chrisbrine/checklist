use super::{
    BAD_GATEWAY,
    control::Guard,
    request::{Destination, MediaRequest, Range},
    stage::Verified,
    watch::Watch,
};
use axum::{
    body::{Body, Bytes},
    http::{HeaderValue, StatusCode, header},
    response::Response,
};
use checklist_domain::browser_media::{Representation, Resolved, Selector};
use std::{io, sync::Arc};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub(super) fn inline_destination(mime: &str) -> Option<Destination> {
    match mime {
        "image/png" | "image/jpeg" | "image/webp" => Some(Destination::Image),
        "video/mp4" | "video/webm" => Some(Destination::Video),
        "audio/mpeg" | "audio/ogg" | "audio/wav" => Some(Destination::Audio),
        _ => None,
    }
}

pub(super) fn format_matches(mime: &str, bytes: &[u8]) -> bool {
    match mime {
        "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n") && marker(bytes, 12, b"IHDR"),
        "image/jpeg" => bytes.starts_with(b"\xff\xd8\xff"),
        "image/webp" => riff(bytes, b"WEBP"),
        _ => stream_format(mime, bytes),
    }
}

fn stream_format(mime: &str, bytes: &[u8]) -> bool {
    match mime {
        "video/mp4" => marker(bytes, 4, b"ftyp"),
        "video/webm" => {
            bytes.starts_with(b"\x1a\x45\xdf\xa3")
                && bytes.windows(4).any(|window| window == b"webm")
        }
        "audio/mpeg" => bytes.starts_with(b"ID3") || bytes.get(..4).is_some_and(mpeg),
        "audio/ogg" => {
            bytes.starts_with(b"OggS")
                && bytes
                    .windows(8)
                    .any(|window| window == b"OpusHead" || window == b"\x01vorbis\x00")
        }
        "audio/wav" => riff(bytes, b"WAVE"),
        _ => false,
    }
}

fn riff(bytes: &[u8], kind: &[u8]) -> bool {
    bytes.starts_with(b"RIFF") && marker(bytes, 8, kind)
}

fn marker(bytes: &[u8], offset: usize, marker: &[u8]) -> bool {
    bytes.get(offset..offset + marker.len()) == Some(marker)
}

fn mpeg(header: &[u8]) -> bool {
    header[0] == 0xff
        && header[1] & 0xe0 == 0xe0
        && header[1] & 0x18 != 0x08
        && header[1] & 0x06 != 0
        && !matches!(header[2] & 0xf0, 0 | 0xf0)
        && header[2] & 0x0c != 0x0c
}

pub(super) struct Presentation {
    content_type: HeaderValue,
    disposition: Option<HeaderValue>,
}

impl Presentation {
    pub(super) fn new(
        request: &MediaRequest,
        resolved: &Resolved,
        prefix: &[u8],
        ranged: bool,
    ) -> Result<Self, StatusCode> {
        let inline = !request.download
            && inline_destination(&resolved.content_type) == Some(request.destination)
            && format_matches(&resolved.content_type, prefix);
        if inline {
            let content_type =
                HeaderValue::from_str(&resolved.content_type).map_err(|_| BAD_GATEWAY)?;
            return Ok(Self {
                content_type,
                disposition: None,
            });
        }
        let fallback = matches!(
            request.selector,
            Selector::Attachment {
                representation: Representation::Preview,
                ..
            }
        ) && resolved.representation == Representation::Original;
        if ranged || (fallback && !request.download) {
            return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
        }
        Ok(Self {
            content_type: HeaderValue::from_static("application/octet-stream"),
            disposition: Some(disposition(&resolved.filename)),
        })
    }
}

fn disposition(filename: &str) -> HeaderValue {
    let sanitized: String = filename
        .chars()
        .take(120)
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, ' ' | '.' | '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let name = sanitized.trim_matches([' ', '.']);
    let name = if name.is_empty() { "download" } else { name };
    HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")).expect("ASCII filename")
}

pub(super) struct DeliveryBody {
    pub verified: Verified,
    pub authority: Watch,
    pub _guard: Guard,
    pub _permit: (OwnedSemaphorePermit, OwnedSemaphorePermit),
}

pub(super) fn response(
    body: DeliveryBody,
    presentation: Presentation,
    range: Option<Range>,
    size: u64,
) -> Response {
    let state = (Some(body), Arc::new(Semaphore::new(1)));
    let stream = futures_util::stream::unfold(state, next_frame);
    let mut response = Response::new(Body::from_stream(stream));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, presentation.content_type);
    headers.insert(header::CONNECTION, HeaderValue::from_static("close"));
    if let Some(disposition) = presentation.disposition {
        headers.insert(header::CONTENT_DISPOSITION, disposition);
    }
    let length = range.map_or(size, Range::length);
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    if let Some(range) = range {
        headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        headers.insert(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&range.content_range(size)).expect("ASCII range"),
        );
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
    }
    response
}

type FrameState = (Option<DeliveryBody>, Arc<Semaphore>);

async fn next_frame((state, queue): FrameState) -> Option<(io::Result<Bytes>, FrameState)> {
    let mut body = state?;
    match body.next(queue.clone()).await {
        Ok(None) => None,
        Ok(Some(chunk)) => Some((Ok(chunk), (Some(body), queue))),
        Err(error) => Some((Err(error), (None, queue))),
    }
}

impl DeliveryBody {
    async fn next(&mut self, queue: Arc<Semaphore>) -> io::Result<Option<Bytes>> {
        if !self.authority.fresh() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let invalid = self.authority.invalid.clone();
        let pending = self.verified_chunk(queue);
        tokio::select! {
            biased;
            () = invalid.cancelled() => Err(io::ErrorKind::PermissionDenied.into()),
            _output = tokio::time::timeout(crate::transport::WRITE_TIME, pending) =>
                _output.map_err(io::Error::other)?,
        }
    }
    async fn verified_chunk(&mut self, queue: Arc<Semaphore>) -> io::Result<Option<Bytes>> {
        let permit = queue.acquire_owned().await.map_err(io::Error::other)?;
        let chunk = self.verified.next().await?;
        if !self.authority.fresh() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(chunk.map(|bytes| {
            Bytes::from_owner(Pending {
                bytes,
                _permit: permit,
            })
        }))
    }
}

struct Pending {
    bytes: Bytes,
    _permit: OwnedSemaphorePermit,
}

impl AsRef<[u8]> for Pending {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}
