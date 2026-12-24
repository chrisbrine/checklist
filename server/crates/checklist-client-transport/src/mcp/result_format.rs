//! Thin HTTP/SSE adapter and bounded stdio JSON framing for MCP results (CL-724).
use crate::{Error, FRAME_BYTES, http::{check_encoding, media_type}, sse::Sse};
use checklist_domain::mcp_result_format::{
    MAX_MCP_DECODED_BYTES, MCP_RESULT_FORMAT_HEADER, MCP_RESULT_FORMAT_STRUCTURED_V1, WireFormat,
    check_decoded_json_limits, decode_mcp_response, decode_parsed_response,
};
use reqwest::{Response, StatusCode, header::HeaderMap};
use serde_json::Value;
use std::io::{self, Write};
const SSE_OVERHEAD: usize = "event: message\ndata: \n\n".len();

pub(crate) async fn read_response(id: &Value, response: Response, compact: bool) -> Result<Value, Error> {
    let status = response.status();
    if status.is_redirection() || status.is_server_error() || matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) { return Err(Error::Http(status)); }
    let format = parse_response_format(response.headers(), compact)?;
    if status.is_success() && media_type(&response, "text/event-stream") { return read_sse(id, response, format).await; }
    if !media_type(&response, "application/json") { return Err(Error::Http(status)); }
    decode_mcp_response(id, &read_json_bytes(response).await?, format, 0).map_err(Error::Protocol)
}
async fn read_sse(id: &Value, response: Response, format: WireFormat) -> Result<Value, Error> {
    let mut stream = Sse::new(response, FRAME_BYTES)?;
    while let Some(frame) = stream.next().await? {
        check_decoded_json_limits(frame.data.as_bytes(), MAX_MCP_DECODED_BYTES).map_err(Error::Protocol)?;
        let reply: Value = serde_json::from_str(&frame.data).map_err(|_| Error::Protocol("invalid MCP event"))?;
        if reply.get("id").is_some() || reply["method"].as_str().is_none() {
            return decode_parsed_response(id, frame.data.len(), &frame.data, reply, format, SSE_OVERHEAD).map_err(Error::Protocol);
        }
    }
    Err(Error::Network)
}
pub(crate) fn parse_response_format(headers: &HeaderMap, compact: bool) -> Result<WireFormat, Error> {
    let mut vals = headers.get_all(MCP_RESULT_FORMAT_HEADER).iter();
    let Some(first) = vals.next() else { return Ok(WireFormat::LegacyDual); };
    if vals.next().is_some() { return Err(Error::Protocol("duplicate MCP result format header")); }
    match first.to_str() {
        Ok(MCP_RESULT_FORMAT_STRUCTURED_V1) if compact => Ok(WireFormat::StructuredV1),
        Ok(MCP_RESULT_FORMAT_STRUCTURED_V1) => Err(Error::Protocol("unexpected MCP result format header")),
        _ => Err(Error::Protocol("unsupported MCP result format")),
    }
}
async fn read_json_bytes(mut res: Response) -> Result<Vec<u8>, Error> {
    check_encoding(&res)?;
    let over = || Error::Protocol("response exceeds the frame limit");
    let cap = match res.content_length() { Some(n) if n > FRAME_BYTES as u64 => return Err(over()), Some(n) => (n as usize).min(4 * 1024 * 1024), None => 0 };
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(cap).map_err(|_| Error::Network)?;
    while let Some(chunk) = res.chunk().await.map_err(|_| Error::Network)? {
        if chunk.len() > FRAME_BYTES - bytes.len() { return Err(over()); }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.is_empty() { return Err(Error::Protocol("invalid JSON response")); }
    Ok(bytes)
}
pub(crate) fn write_bounded_json(value: &Value, limit: usize) -> io::Result<Vec<u8>> {
    let mut w = BoundedBuf { bytes: Vec::new(), limit, over: false };
    serde_json::to_writer(&mut w, value).map_err(|_| io::Error::other(if w.over { "Checklist JSON frame exceeds the limit" } else { "invalid Checklist JSON" }))?;
    Ok(w.bytes)
}
struct BoundedBuf { bytes: Vec<u8>, limit: usize, over: bool }
impl Write for BoundedBuf {
    fn write(&mut self, d: &[u8]) -> io::Result<usize> {
        if self.over || d.len() > self.limit.saturating_sub(self.bytes.len()) { self.over = true; self.bytes = Vec::new(); return Err(io::Error::other("Checklist JSON frame exceeds the limit")); }
        let need = self.bytes.len() + d.len();
        if need > self.bytes.capacity() {
            let cap = need.max(self.bytes.capacity().saturating_mul(2)).min(self.limit);
            self.bytes.try_reserve_exact(cap - self.bytes.len()).map_err(|_| io::Error::other("Checklist JSON frame allocation failed"))?;
        }
        self.bytes.extend_from_slice(d);
        Ok(d.len())
    }
    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}
