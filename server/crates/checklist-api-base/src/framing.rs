use crate::{JsonSyntax, limits};
use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use checklist_wire::json_input::UniqueJsonSyntax as InputSyntax;
use serde::{Serialize, de::DeserializeOwned};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{io, ops::Deref, sync::Arc, time::Duration};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
#[cfg(test)]
mod budget_tests;
pub mod charged;
#[cfg(test)]
mod framing_tests;
pub use charged::{ChargedWriter, PROJECTION_CHUNK_BYTES};
const INGRESS_TIMEOUT: Duration = Duration::from_secs(10);
#[derive(Clone, Copy, Debug)]
pub enum FrameKind {
    Ordinary,
    Document,
    Framed(usize),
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
impl From<limits::BodyError> for FrameError {
    fn from(error: limits::BodyError) -> Self {
        match error {
            limits::BodyError::Interrupted => Self::Interrupted,
            limits::BodyError::TooLarge => Self::TooLarge,
            limits::BodyError::Busy => Self::Busy,
            limits::BodyError::Length => Self::Length,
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
            ordinary: Arc::new(Semaphore::new(limits::ORDINARY_REQUESTS)),
            documents: Arc::new(Semaphore::new(limits::DOCUMENT_REQUESTS)),
            bytes: Arc::new(Semaphore::new(limits::TRANSIENT_BYTES)),
        }
    }
}
pub struct JsonFrame {
    text: String,
    charge: usize,
    used_for_decode: AtomicBool,
    _slot: Option<OwnedSemaphorePermit>,
    _input: OwnedSemaphorePermit,
    _decoded: OwnedSemaphorePermit,
}
impl JsonFrame {
    pub fn as_bytes(&self) -> &[u8] {
        self.text.as_bytes()
    }
    pub fn as_str(&self) -> &str {
        &self.text
    }
    pub fn decoded_charge(&self) -> usize {
        self.charge
    }
    pub fn decode<T: DeserializeOwned>(self: Arc<Self>) -> Result<DecodedJson<T>, FrameError> {
        if self.used_for_decode.swap(true, Ordering::AcqRel) {
            return Err(FrameError::Busy);
        }
        let value = serde_json::from_str(&self.text).map_err(|_| FrameError::Json)?;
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
    pub fn admit(&self, kind: FrameKind) -> Result<OwnedSemaphorePermit, FrameError> {
        let slots = match kind {
            FrameKind::Ordinary => &self.ordinary,
            FrameKind::Document => &self.documents,
            FrameKind::Framed(_) => return Err(FrameError::Busy),
        };
        slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| FrameError::Busy)
    }
    pub async fn receive(
        &self,
        headers: &HeaderMap,
        body: Body,
        kind: FrameKind,
    ) -> Result<JsonFrame, FrameError> {
        let (limit, slotted) = match kind {
            FrameKind::Ordinary => (limits::ORDINARY_FRAME_BYTES, true),
            FrameKind::Document => (limits::DOCUMENT_FRAME_BYTES, true),
            FrameKind::Framed(limit) => (limit, false),
        };
        check_encoding(headers)?;
        let length = declared_length(headers)?;
        if length.is_some_and(|l| l > limit as u64) {
            return Err(FrameError::TooLarge);
        }
        let capacity = length.map_or(limit, |l| l as usize);
        let slot = slotted.then(|| self.admit(kind)).transpose()?;
        let mut input = self.reserve(capacity)?;
        let read = limits::read_charged_body(body, capacity, length, |b| self.reserve(b).ok());
        let bytes = tokio::time::timeout(INGRESS_TIMEOUT, read)
            .await
            .map_err(|_| FrameError::Timeout)??;
        input = input.split(bytes.capacity().max(1)).unwrap_or(input);
        self.validated_json(bytes, input, slot)
    }
    pub fn validated_json(
        &self,
        bytes: Vec<u8>,
        input: OwnedSemaphorePermit,
        slot: Option<OwnedSemaphorePermit>,
    ) -> Result<JsonFrame, FrameError> {
        let max_decoded = limits::TRANSIENT_BYTES - input.num_permits();
        let charge =
            limits::decoded_json_charge(&bytes, max_decoded).map_err(|_| FrameError::TooLarge)?;
        let decoded = self.reserve(charge)?;
        let text = String::from_utf8(bytes).map_err(|_| FrameError::Json)?;
        serde_json::from_str::<JsonSyntax<InputSyntax>>(&text).map_err(|_| FrameError::Json)?;
        Ok(JsonFrame {
            text,
            charge,
            used_for_decode: AtomicBool::new(false),
            _slot: slot,
            _input: input,
            _decoded: decoded,
        })
    }
    pub fn admit_raw_json(&self, mut text: String) -> Result<Projection, FrameError> {
        if text.len() > limits::ORDINARY_OUTPUT_BYTES {
            return Err(FrameError::TooLarge);
        }
        if text.capacity() > limits::ORDINARY_OUTPUT_BYTES {
            text.shrink_to_fit();
        }
        let permit = self.reserve(text.capacity().max(1))?;
        Ok(Projection {
            bytes: text.into_bytes(),
            _permit: permit,
            json: true,
        })
    }
    pub fn project_json<T: Serialize>(&self, value: &T) -> Result<Projection, FrameError> {
        let mut projection =
            self.project(|o| serde_json::to_writer(o, value).map_err(io::Error::other))?;
        projection.json = true;
        Ok(projection)
    }
    pub fn reserve(&self, bytes: usize) -> Result<OwnedSemaphorePermit, FrameError> {
        let bytes = u32::try_from(bytes).map_err(|_| FrameError::TooLarge)?;
        self.bytes
            .clone()
            .try_acquire_many_owned(bytes)
            .map_err(|_| FrameError::Busy)
    }
    pub fn project(
        &self,
        encode: impl FnOnce(&mut dyn io::Write) -> io::Result<()>,
    ) -> Result<Projection, FrameError> {
        let mut w = ChargedWriter::new(
            Some(self),
            limits::ORDINARY_OUTPUT_BYTES,
            PROJECTION_CHUNK_BYTES,
        )?;
        let encoded = encode(&mut w);
        if let Some(error) = w.error() {
            return Err(error);
        }
        encoded.map_err(|_| FrameError::Interrupted)?;
        let (bytes, permit) = w.finish(None)?;
        Ok(Projection {
            bytes,
            _permit: permit.expect("budgeted writer always holds permit"),
            json: false,
        })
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
pub struct BudgetedOutput;
impl IntoResponse for Projection {
    fn into_response(self) -> Response {
        let json = self.json;
        let mut response = Body::from(Bytes::from_owner(self)).into_response();
        if json {
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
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
            .is_ok_and(|e| e.trim().eq_ignore_ascii_case("identity"));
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
    if length.is_empty() || !length.bytes().all(|b| b.is_ascii_digit()) {
        return Err(FrameError::Length);
    }
    length.parse().map(Some).map_err(|_| FrameError::TooLarge)
}
