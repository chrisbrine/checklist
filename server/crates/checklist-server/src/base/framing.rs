//! Request-body admission for the authenticated API and MCP handlers.

use axum::{
    body::{Body, Bytes, HttpBody},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use checklist_api::base::JsonSyntax;
use checklist_api::base::limits::{
    DOCUMENT_FRAME_BYTES, DOCUMENT_REQUESTS, ORDINARY_FRAME_BYTES, ORDINARY_OUTPUT_BYTES,
    ORDINARY_REQUESTS, TRANSIENT_BYTES, decoded_json_charge,
};
use checklist_domain::json_input::JsonSyntax as InputSyntax;
use serde::{Serialize, de::DeserializeOwned};
use std::{
    future::poll_fn,
    io,
    ops::Deref,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

const INGRESS_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug)]
pub enum FrameKind {
    Ordinary,
    Document,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameError {
    Encoding,
    Length,
    Json,
    Interrupted,
    TooLarge,
    Busy,
    Timeout,
}

impl FrameError {
    pub fn status(self) -> StatusCode {
        match self {
            Self::Encoding => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Self::Length | Self::Interrupted | Self::Json => StatusCode::BAD_REQUEST,
            Self::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::Busy => StatusCode::TOO_MANY_REQUESTS,
            Self::Timeout => StatusCode::REQUEST_TIMEOUT,
        }
    }
}

#[derive(Clone)]
pub struct FrameBudget {
    ordinary: Arc<Semaphore>,
    documents: Arc<Semaphore>,
    bytes: Arc<Semaphore>,
}

impl Default for FrameBudget {
    fn default() -> Self {
        Self {
            ordinary: Arc::new(Semaphore::new(ORDINARY_REQUESTS)),
            documents: Arc::new(Semaphore::new(DOCUMENT_REQUESTS)),
            bytes: Arc::new(Semaphore::new(TRANSIENT_BYTES)),
        }
    }
}

/// The admission stays charged through use of the frame, including after ingress.
pub struct JsonFrame {
    bytes: Vec<u8>,
    used_for_decode: AtomicBool,
    _slot: Option<OwnedSemaphorePermit>,
    _input: OwnedSemaphorePermit,
    _decoded: OwnedSemaphorePermit,
}

impl JsonFrame {
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Parse one retained typed value per admission. The value retains its
    /// charge even if a task or response takes it out of the request.
    pub fn decode<T: DeserializeOwned>(self: Arc<Self>) -> Result<DecodedJson<T>, FrameError> {
        if self.used_for_decode.swap(true, Ordering::AcqRel) {
            return Err(FrameError::Busy);
        }
        let value = serde_json::from_slice(self.as_bytes()).map_err(|_| FrameError::Json)?;
        Ok(DecodedJson {
            value,
            _frame: self,
        })
    }
}

pub struct DecodedJson<T> {
    value: T,
    _frame: Arc<JsonFrame>,
}

impl<T> Deref for DecodedJson<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.value
    }
}

impl FrameBudget {
    pub(super) fn admit(&self, kind: FrameKind) -> Result<OwnedSemaphorePermit, FrameError> {
        let slots = match kind {
            FrameKind::Ordinary => &self.ordinary,
            FrameKind::Document => &self.documents,
        };
        slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| FrameError::Busy)
    }

    /// Admit after route and authority checks. Only explicitly designated routes
    /// should select the document budget.
    pub async fn receive(
        &self,
        headers: &HeaderMap,
        body: Body,
        kind: FrameKind,
    ) -> Result<JsonFrame, FrameError> {
        check_encoding(headers)?;
        let limit = match kind {
            FrameKind::Ordinary => ORDINARY_FRAME_BYTES,
            FrameKind::Document => DOCUMENT_FRAME_BYTES,
        };
        let length = declared_length(headers)?;
        if length.is_some_and(|length| length > limit as u64) {
            return Err(FrameError::TooLarge);
        }
        let capacity = length.map_or(limit, |length| length as usize);
        let slot = self.admit(kind)?;
        let input = self.reserve(capacity)?;
        let bytes = tokio::time::timeout(INGRESS_TIMEOUT, read_body(body, capacity, length))
            .await
            .map_err(|_| FrameError::Timeout)??;
        self.validated_json(bytes, input, Some(slot))
    }

    pub(super) fn validated_json(
        &self,
        bytes: Vec<u8>,
        input: OwnedSemaphorePermit,
        slot: Option<OwnedSemaphorePermit>,
    ) -> Result<JsonFrame, FrameError> {
        let charge = decoded_json_charge(&bytes, TRANSIENT_BYTES - input.num_permits())
            .map_err(|_| FrameError::TooLarge)?;
        let decoded = self.reserve(charge)?;
        std::str::from_utf8(&bytes).map_err(|_| FrameError::Json)?;
        serde_json::from_slice::<JsonSyntax<InputSyntax>>(&bytes).map_err(|_| FrameError::Json)?;
        Ok(JsonFrame {
            bytes,
            used_for_decode: AtomicBool::new(false),
            _slot: slot,
            _input: input,
            _decoded: decoded,
        })
    }

    /// Encode a bounded JSON projection without a second whole-body buffer.
    pub fn project_json<T: Serialize>(&self, value: &T) -> Result<Projection, FrameError> {
        let mut projection =
            self.project(|output| serde_json::to_writer(output, value).map_err(io::Error::other))?;
        projection.json = true;
        Ok(projection)
    }

    pub(super) fn reserve(&self, bytes: usize) -> Result<OwnedSemaphorePermit, FrameError> {
        let bytes = u32::try_from(bytes).map_err(|_| FrameError::TooLarge)?;
        self.bytes
            .clone()
            .try_acquire_many_owned(bytes)
            .map_err(|_| FrameError::Busy)
    }

    /// Reserve one bounded projection before encoding. Use the request's
    /// `FrameBudget` extension so input and output draw from the same ledger.
    pub fn project(
        &self,
        encode: impl FnOnce(&mut dyn io::Write) -> io::Result<()>,
    ) -> Result<Projection, FrameError> {
        let mut permit = self.reserve(ORDINARY_OUTPUT_BYTES)?;
        let mut writer = ProjectionWriter {
            bytes: Vec::new(),
            overflow: false,
        };
        let encoded = encode(&mut writer);
        if writer.overflow {
            return Err(FrameError::TooLarge);
        }
        encoded.map_err(|_| FrameError::Interrupted)?;
        let actual = writer.bytes.len().max(1).min(ORDINARY_OUTPUT_BYTES);
        let permit = permit.split(actual).unwrap_or(permit);
        Ok(Projection {
            bytes: writer.bytes,
            _permit: permit,
            json: false,
        })
    }
}

struct ProjectionWriter {
    bytes: Vec<u8>,
    overflow: bool,
}

impl io::Write for ProjectionWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > ORDINARY_OUTPUT_BYTES - self.bytes.len() {
            self.overflow = true;
            return Err(io::Error::other("projection limit exceeded"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub struct Projection {
    bytes: Vec<u8>,
    _permit: OwnedSemaphorePermit,
    json: bool,
}

impl AsRef<[u8]> for Projection {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

#[derive(Clone)]
pub(super) struct BudgetedOutput;

impl IntoResponse for Projection {
    fn into_response(self) -> Response {
        let json = self.json;
        let mut response = Body::from(Bytes::from_owner(self)).into_response();
        if json {
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                "application/json".parse().expect("fixed JSON content type"),
            );
        }
        response.extensions_mut().insert(BudgetedOutput);
        response
    }
}

pub fn check_encoding(headers: &HeaderMap) -> Result<(), FrameError> {
    let mut encodings = headers.get_all(header::CONTENT_ENCODING).iter();
    if let Some(value) = encodings.next() {
        let identity = value
            .to_str()
            .is_ok_and(|encoding| encoding.trim().eq_ignore_ascii_case("identity"));
        if !identity || encodings.next().is_some() {
            return Err(FrameError::Encoding);
        }
    }
    Ok(())
}

pub fn declared_length(headers: &HeaderMap) -> Result<Option<u64>, FrameError> {
    let mut lengths = headers.get_all(header::CONTENT_LENGTH).iter();
    let Some(length) = lengths.next() else {
        return Ok(None);
    };
    if lengths.next().is_some() || headers.contains_key(header::TRANSFER_ENCODING) {
        return Err(FrameError::Length);
    }
    let length = length.to_str().map_err(|_| FrameError::Length)?;
    if length.is_empty() || !length.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(FrameError::Length);
    }
    length.parse().map(Some).map_err(|_| FrameError::TooLarge)
}

pub(super) async fn read_body(
    mut body: Body,
    capacity: usize,
    declared: Option<u64>,
) -> Result<Vec<u8>, FrameError> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(capacity)
        .map_err(|_| FrameError::Busy)?;
    while let Some(frame) = poll_fn(|context| Pin::new(&mut body).poll_frame(context)).await {
        let data = frame
            .map_err(|_| FrameError::Interrupted)?
            .into_data()
            .map_err(|_| FrameError::Interrupted)?;
        if data.len() > capacity - bytes.len() {
            return Err(FrameError::TooLarge);
        }
        bytes.extend_from_slice(&data);
    }
    if declared.is_some_and(|length| length != bytes.len() as u64) {
        return Err(FrameError::Length);
    }
    Ok(bytes)
}

#[cfg(test)]
mod number_tests {
    use super::*;
    use serde_json::Value;

    type NumberCase = (
        String,
        bool,
        Option<&'static str>,
        bool,
        Option<&'static str>,
    );

    fn cases() -> Vec<NumberCase> {
        let fixture = include_str!("../../../checklist-api-base/tests/fixtures/json-numbers.json");
        serde_json::from_str(fixture).unwrap()
    }

    #[tokio::test]
    async fn json_number_frames_keep_finite_tokens_and_refuse_overflow() {
        check_frames(FrameKind::Ordinary).await;
        check_frames(FrameKind::Document).await;
    }

    async fn check_frames(kind: FrameKind) {
        let budget = FrameBudget::default();
        for (token, finite, _, _, spelling) in cases() {
            let input = format!(r#"{{"value":[{token}]}}"#);
            let result = budget
                .receive(&HeaderMap::new(), Body::from(input.clone()), kind)
                .await;
            assert_frame(result, &input, finite, spelling.unwrap_or(&token));
        }
    }

    #[cfg(feature = "difftest-fixture")]
    #[test]
    fn json_number_reassembled_parts_use_frame_admission() {
        use crate::base::parts::StoredParts;
        use ring::digest::{SHA256, digest};

        let budget = FrameBudget::default();
        for (token, finite, _, _, spelling) in cases() {
            let input = format!(r#"{{"value":[{token}]}}"#);
            let bytes = input.as_bytes();
            let sha256 = digest(&SHA256, bytes).as_ref().try_into().unwrap();
            let split = bytes.len() / 2;
            let payload = StoredParts::begin(budget.clone(), bytes.len(), 2, sha256)
                .unwrap()
                .push(0, &bytes[..split])
                .unwrap()
                .push(1, &bytes[split..])
                .unwrap()
                .finish()
                .unwrap();
            assert_frame(
                payload.into_json(),
                &input,
                finite,
                spelling.unwrap_or(&token),
            );
        }
    }

    fn assert_frame(
        result: Result<JsonFrame, FrameError>,
        input: &str,
        finite: bool,
        retained: &str,
    ) {
        if finite {
            let frame = Arc::new(result.unwrap());
            assert_eq!(frame.as_bytes(), input.as_bytes());
            assert_eq!(
                frame.decode::<Value>().unwrap().to_string(),
                format!(r#"{{"value":[{retained}]}}"#)
            );
        } else {
            assert_eq!(result.err(), Some(FrameError::Json), "{input}");
        }
    }
}
