//! Loopback HTTP/SSE harness exercising real `checklist-api-base` wire negotiation,
//! `FrameBudget` charging/backpressure, `StreamAuthority` egress fencing, and
//! `checklist-client-transport` negotiation + compatibility reconstruction (CL-724).

use axum::{
    Router,
    body::Body,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use checklist_api::{
    activity::StreamAuthority,
    base::{
        framing::FrameBudget,
        limits::{ORDINARY_OUTPUT_BYTES, PART_BYTES},
        mcp::{
            MODERN, accepts_only_sse, sse_headers, tool_result,
            wire_format::{
                MCP_RESULT_FORMAT_HEADER, McpResultFormat, encode_bounded_refusal,
                encode_mcp_output, maybe_compact_tool_result, negotiate_result_format,
            },
        },
    },
};
use checklist_api_registry::registry::BOUNDED_RAW_BYTES;
use checklist_store_communication_service::communication::attach_pending_notes;
use reqwest::Client;
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle};

pub(crate) const VALID_BEARER: &str = "agent.access.cl724-test-token";
pub(crate) const EXPECTED_ORIGIN: &str = "https://checklist.test";

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum ServerMode {
    NewServer,
    OldServerLegacyOnly,
    /// Sends an unguarded compact payload past 16 MiB expanded size to test client boundary.
    BypassServerExpandedCheck,
}

pub(crate) type PayloadBuilder =
    Arc<dyn Fn(&str, &Value, McpResultFormat) -> BuiltReply + Send + Sync>;

#[derive(Clone)]
pub(crate) struct ServerState {
    pub(crate) mode: ServerMode,
    pub(crate) force_sse: bool,
    pub(crate) sse_notify: bool,
    pub(crate) budget: FrameBudget,
    pub(crate) authority_ok: Arc<AtomicBool>,
    pub(crate) wire_bytes: Arc<AtomicUsize>,
    pub(crate) compact_responses: Arc<AtomicUsize>,
    pub(crate) backpressure_429s: Arc<AtomicUsize>,
    pub(crate) payload_builder: PayloadBuilder,
}

pub(crate) struct BuiltReply {
    pub(crate) result: Value,
    pub(crate) raw: Option<String>,
    pub(crate) receipt_id: Option<String>,
    pub(crate) applied: bool,
    pub(crate) pending_notes: Option<Value>,
}

impl BuiltReply {
    pub(crate) fn structured(error: bool, data: Value, fmt: McpResultFormat) -> Self {
        Self {
            result: maybe_compact_tool_result(error, data, fmt),
            raw: None,
            receipt_id: None,
            applied: false,
            pending_notes: None,
        }
    }

    pub(crate) fn raw(raw: String) -> Self {
        Self {
            result: Value::Null,
            raw: Some(raw),
            receipt_id: None,
            applied: false,
            pending_notes: None,
        }
    }
}

pub(crate) struct LoopbackServer {
    pub(crate) url: String,
    pub(crate) state: ServerState,
    shutdown: Option<oneshot::Sender<()>>,
    handle: JoinHandle<()>,
}

impl Drop for LoopbackServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        self.handle.abort();
    }
}

impl LoopbackServer {
    pub(crate) async fn stop(mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        let _ = (&mut self.handle).await;
    }

    pub(crate) async fn start(
        mode: ServerMode,
        force_sse: bool,
        sse_notify: bool,
        builder: impl Fn(&str, &Value, McpResultFormat) -> BuiltReply + Send + Sync + 'static,
    ) -> Self {
        let state = ServerState {
            mode,
            force_sse,
            sse_notify,
            budget: FrameBudget::default(),
            authority_ok: Arc::new(AtomicBool::new(true)),
            wire_bytes: Arc::new(AtomicUsize::new(0)),
            compact_responses: Arc::new(AtomicUsize::new(0)),
            backpressure_429s: Arc::new(AtomicUsize::new(0)),
            payload_builder: Arc::new(builder),
        };
        let app = Router::new()
            .route("/mcp", post(handle_mcp))
            .with_state(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let (tx, rx) = oneshot::channel();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(wait_shutdown(rx))
                .await;
        });
        Self {
            url,
            state,
            shutdown: Some(tx),
            handle,
        }
    }

    pub(crate) fn client(&self) -> Client {
        let _ = rustls::crypto::ring::default_provider().install_default();
        Client::builder().no_proxy().build().unwrap()
    }
}

async fn wait_shutdown(rx: oneshot::Receiver<()>) {
    let _ = rx.await;
}

fn stream_authority(flag: Arc<AtomicBool>) -> StreamAuthority {
    StreamAuthority::new(move || {
        let flag = flag.clone();
        async move { flag.load(Ordering::SeqCst) }
    })
}

fn check_auth(headers: &HeaderMap) -> Result<(), StatusCode> {
    if headers
        .get("origin")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|origin| origin != EXPECTED_ORIGIN)
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let ok = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == format!("Bearer {VALID_BEARER}"));
    ok.then_some(()).ok_or(StatusCode::UNAUTHORIZED)
}

fn resolve_mode_format(
    mode: ServerMode,
    headers: &HeaderMap,
    version: Option<&str>,
    method: &str,
) -> Result<McpResultFormat, StatusCode> {
    if mode == ServerMode::OldServerLegacyOnly {
        return Ok(McpResultFormat::LegacyDual);
    }
    let negotiated =
        negotiate_result_format(headers, version == Some(MODERN)).ok_or(StatusCode::BAD_REQUEST)?;
    Ok(if method == "tools/call" {
        negotiated
    } else {
        McpResultFormat::LegacyDual
    })
}

async fn handle_mcp(State(state): State<ServerState>, headers: HeaderMap, body: Body) -> Response {
    if let Err(status) = check_auth(&headers) {
        return status.into_response();
    }
    let bytes = axum::body::to_bytes(body, BOUNDED_RAW_BYTES).await.unwrap();
    let req: Value = serde_json::from_slice(&bytes).unwrap();
    let (id, method) = (&req["id"], req["method"].as_str().unwrap_or(""));
    let version = headers
        .get("mcp-protocol-version")
        .and_then(|v| v.to_str().ok());
    let format = match resolve_mode_format(state.mode, &headers, version, method) {
        Ok(f) => f,
        Err(status) => return status.into_response(),
    };
    let sse = state.force_sse || accepts_only_sse(&headers);
    if method == "ping" {
        return finish_wire(
            &state,
            id,
            (sse, McpResultFormat::LegacyDual),
            Ok(json!({"jsonrpc":"2.0","id":id,"result":{}}).to_string()),
            None,
        )
        .await;
    }
    let name = req["params"]["name"].as_str().unwrap_or("");
    let args = &req["params"]["arguments"];
    let mut built = (state.payload_builder)(name, args, format);
    if let Some(notes) = built.pending_notes.take() {
        attach_pending_notes(&mut built.result, notes);
    }
    let wire = if state.mode == ServerMode::BypassServerExpandedCheck {
        let sc = built.result["structuredContent"].clone();
        let body = json!({"jsonrpc":"2.0","id":id,"result":{"isError":built.result["isError"],"structuredContent":sc}}).to_string();
        Ok(if sse {
            format!("event: message\ndata: {body}\n\n")
        } else {
            body
        })
    } else {
        encode_mcp_output(
            id,
            (sse, format),
            true,
            &mut built.result,
            built.raw.take(),
            BOUNDED_RAW_BYTES,
        )
    };
    let wire = wire.map(|w| prepend_sse_notify(w, sse && state.sse_notify));
    finish_wire(&state, id, (sse, format), wire, Some(&built)).await
}

fn prepend_sse_notify(wire: String, notify: bool) -> String {
    if !notify {
        return wire;
    }
    format!(
        "event: message\ndata: {{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{{\"step\":1}}}}\n\n{wire}"
    )
}

async fn finish_wire(
    state: &ServerState,
    id: &Value,
    (sse, format): (bool, McpResultFormat),
    wire: Result<String, checklist_api::base::mcp::wire_format::WireTooLarge>,
    built: Option<&BuiltReply>,
) -> Response {
    let authority = stream_authority(state.authority_ok.clone());
    if !authority.check().await {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let mut response = match wire {
        Ok(text) => charge_wire(state, text),
        Err(_) => StatusCode::PAYLOAD_TOO_LARGE.into_response(),
    };
    if !response.status().is_success() {
        response = apply_refusal_response(state, id, (sse, format), built, response);
    }
    if sse && response.status().is_success() {
        sse_headers(&mut response);
    }
    if response.status().is_success()
        && let Some(val) = format.header_value()
    {
        state.compact_responses.fetch_add(1, Ordering::Relaxed);
        response.headers_mut().insert(MCP_RESULT_FORMAT_HEADER, val);
    }
    response.extensions_mut().insert(authority);
    response
}

fn apply_refusal_response(
    state: &ServerState,
    id: &Value,
    (sse, format): (bool, McpResultFormat),
    built: Option<&BuiltReply>,
    response: Response,
) -> Response {
    let status = response.status();
    if status == StatusCode::TOO_MANY_REQUESTS {
        state.backpressure_429s.fetch_add(1, Ordering::Relaxed);
    }
    let Some(refusal) = build_refusal(built, status) else {
        return response;
    };
    let body = encode_bounded_refusal(id, (sse, format), refusal, BOUNDED_RAW_BYTES);
    state.wire_bytes.fetch_add(body.len(), Ordering::Relaxed);
    let mut out = Response::new(Body::from(body));
    let headers = out.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    out
}

fn charge_wire(state: &ServerState, text: String) -> Response {
    let len = text.len();
    if len > BOUNDED_RAW_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    if len <= ORDINARY_OUTPUT_BYTES {
        return match state.budget.project(|w| w.write_all(text.as_bytes())) {
            Ok(proj) => {
                state.wire_bytes.fetch_add(len, Ordering::Relaxed);
                let mut r = ([(header::CONTENT_TYPE, "application/json")], proj).into_response();
                r.headers_mut()
                    .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                r
            }
            Err(err) => err.status().into_response(),
        };
    }
    let Ok(permit) = state.budget.reserve(text.capacity()) else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    state.wire_bytes.fetch_add(len, Ordering::Relaxed);
    let owned = axum::body::Bytes::from(text.into_bytes());
    let stream =
        futures_util::stream::unfold((owned, Some(permit)), |(mut rem, permit)| async move {
            if rem.is_empty() {
                drop(permit);
                return None;
            }
            let chunk = rem.split_to(rem.len().min(PART_BYTES));
            Some((Ok::<_, std::convert::Infallible>(chunk), (rem, permit)))
        });
    let mut r = Response::new(Body::from_stream(stream));
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn build_refusal(built: Option<&BuiltReply>, status: StatusCode) -> Option<Value> {
    let built = built?;
    if let Some(cmd) = &built.receipt_id {
        let retryable = status != StatusCode::PAYLOAD_TOO_LARGE;
        let reason = if retryable {
            "projection_busy"
        } else {
            "result_too_large"
        };
        let outcome = if built.applied && !retryable {
            "applied"
        } else {
            "unknown"
        };
        return Some(tool_result(
            true,
            json!({
                "command_id": cmd,
                "command_outcome": if built.applied { "succeeded" } else { "unknown" },
                "write_outcome": outcome,
                "error": {"code": "RECEIPT_UNAVAILABLE", "details": {"reason": reason, "retryable": retryable}}
            }),
        ));
    }
    (status == StatusCode::PAYLOAD_TOO_LARGE).then(|| {
        tool_result(
            true,
            json!({"error": {"code": "RESULT_TOO_LARGE", "details": {}}}),
        )
    })
}

/// Realistic ~30 KB ticket context payload matching the ticket brief's measurement baseline.
pub(crate) fn realistic_ticket_context(approx_kb: usize) -> Value {
    let record_body =
        "Verified ticket context note with Unicode 🦀 日本語 \"quotes\" \\slash\\ and lines.\n"
            .repeat(4);
    let count = (approx_kb * 1024 / (record_body.len() + 180)).max(1);
    let records: Vec<Value> = (0..count)
        .map(|i| {
            json!({
                "id": format!("rec-{i:04}"),
                "kind": "checkpoint",
                "author": "codex-worker-1",
                "created_at": "2026-12-23T20:00:00Z",
                "summary": record_body,
                "evidence_refs": [{"kind": "report", "name": format!("check-{i}.txt")}]
            })
        })
        .collect();
    json!({
        "project_id": "a3854aea-b62c-4fbc-b86b-40ce4a4f0cd6",
        "task": {
            "id": "2410234c-a1b1-4bf3-95c1-4e042ef8fd68",
            "key": "CL-724",
            "revision": 2,
            "title": "Send one internal MCP result representation when both endpoints support it",
            "brief": "Measured ~30 KB ticket context — Unicode 🦀 日本語 — structured JSON vs MCP envelope.",
            "acceptance": ["Item 0", "Item 1", "Item 2"]
        },
        "records": records
    })
}
