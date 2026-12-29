//! MCP `/mcp` HTTP/SSE transport, JSON-RPC exchange, tool dispatch, and output framing.

use axum::{
    Router,
    body::{Body, Bytes},
    extract::{Request, State},
    http::{Extensions, HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use checklist_api::activity::StreamAuthority;
use checklist_api::base::mcp::{MODERN, STATUS_URI, status_request};
use checklist_api_catalog::{Tool, find_tool, worker_read};
use checklist_api_objects::object_routes::{AttachmentCommand, ObjectCommands};
use checklist_api_registry_core::{
    BOUNDED_RAW_BYTES, Input, ReceiptWaitDeadline, RegistryCore, RegistryDispatch, bearer,
    no_store, single,
};
use checklist_domain::identity::Audience;
use checklist_store_activity_service::activity::HistoryQuery;
use checklist_store_admission::CommandId;
use checklist_store_communication_service::communication::InboxBudget;
use checklist_store_core::{AuthError, Error};
use checklist_store_projects::ReadError;
use checklist_store_runtime::identity::{
    ActivityAuthority, CommunicationProjection, CommunicationRead, Mutation, ReceiptLocator,
    Subject,
};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

const LEGACY: [&str; 2] = ["2025-11-25", "2025-03-26"];
const IDLE: Duration = Duration::from_secs(1800);
const SESSION_LIMIT: usize = 128;
const PROJECTS_URI: &str = "checklist://projects";

#[derive(Clone)]
pub struct McpService {
    pub(crate) core: RegistryCore,
    pub(crate) dispatch: Arc<dyn RegistryDispatch>,
    pub(crate) sessions: Arc<Sessions>,
}

impl McpService {
    pub fn new(core: RegistryCore, dispatch: Arc<dyn RegistryDispatch>) -> Self {
        Self {
            core,
            dispatch,
            sessions: Arc::new(Sessions::default()),
        }
    }
}

#[derive(Default)]
pub(crate) struct Sessions(Mutex<BTreeMap<Uuid, Session>>);

struct Session {
    issuer: String,
    generation: i64,
    protocol: &'static str,
    touched: Instant,
}

struct LegacyBinding {
    id: Uuid,
    issuer: String,
    generation: i64,
    protocol: &'static str,
}

impl Sessions {
    fn open(&self, subject: &Subject, protocol: &'static str) -> Result<LegacyBinding, Error> {
        let mut sessions = self.0.lock().map_err(|_| Error::Conflict)?;
        sessions.retain(|_, session| session.touched.elapsed() < IDLE);
        if sessions.len() >= SESSION_LIMIT {
            return Err(Error::Conflict);
        }
        let id = Uuid::new_v4();
        sessions.insert(
            id,
            Session {
                issuer: subject.issuer_id().into(),
                generation: subject.generation(),
                protocol,
                touched: Instant::now(),
            },
        );
        Ok(LegacyBinding {
            id,
            issuer: subject.issuer_id().into(),
            generation: subject.generation(),
            protocol,
        })
    }

    fn check(
        &self,
        headers: &HeaderMap,
        subject: &Subject,
        close: bool,
    ) -> Result<LegacyBinding, Error> {
        let id = single(headers, "mcp-session-id")?
            .ok_or(Error::NotFound)?
            .parse::<Uuid>()
            .map_err(|_| Error::NotFound)?;
        let protocol = single(headers, "mcp-protocol-version")?;
        let mut sessions = self.0.lock().map_err(|_| Error::Conflict)?;
        let session = sessions.get_mut(&id).ok_or(Error::NotFound)?;
        if session.issuer != subject.issuer_id()
            || session.generation != subject.generation()
            || session.touched.elapsed() >= IDLE
        {
            return Err(Error::NotFound);
        }
        if protocol.is_some_and(|protocol| protocol != session.protocol) {
            return Err(Error::InvalidInput);
        }
        let binding = LegacyBinding {
            id,
            issuer: session.issuer.clone(),
            generation: session.generation,
            protocol: session.protocol,
        };
        if close {
            sessions.remove(&id);
        } else {
            session.touched = Instant::now();
        }
        Ok(binding)
    }

    fn current(&self, binding: &LegacyBinding) -> bool {
        self.0.lock().is_ok_and(|sessions| {
            sessions.get(&binding.id).is_some_and(|session| {
                session.issuer == binding.issuer
                    && session.generation == binding.generation
                    && session.protocol == binding.protocol
                    && session.touched.elapsed() < IDLE
            })
        })
    }
}

impl LegacyBinding {
    fn authority(self, sessions: Arc<Sessions>) -> StreamAuthority {
        let binding = Arc::new(self);
        StreamAuthority::new(move || {
            let allowed = sessions.current(&binding);
            async move { allowed }
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rpc<'a> {
    jsonrpc: &'a str,
    id: Option<Value>,
    method: &'a str,
    #[serde(borrow)]
    params: Option<&'a RawValue>,
}

fn valid_rpc_id(id: Option<&Value>) -> bool {
    id.is_none_or(|id| id.is_string() || id.is_i64() || id.is_u64())
}

pub(crate) enum RawPayload {
    Owned(String),
    Shared(Arc<str>),
}

impl RawPayload {
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Owned(s) => s,
            Self::Shared(s) => s,
        }
    }
}

#[derive(Default)]
struct ToolOutput {
    raw: Option<RawPayload>,
    raw_permit: Option<tokio::sync::OwnedSemaphorePermit>,
    receipt_id: Option<String>,
    authority: Option<StreamAuthority>,
    call: Option<(String, Value)>,
    applied_receipt: bool,
}

mod calls;
mod catalog;
mod exchange;
mod output;
mod reads;
mod transport;

use calls::ToolCall;
use exchange::*;
use output::*;
use transport::*;
pub use transport::{protect, router, stream_router};

#[cfg(test)]
mod integration_regressions {
    use super::*;

    #[test]
    fn legacy_egress_proof_does_not_extend_the_session_or_survive_its_end() {
        let sessions = Sessions::default();
        let binding = LegacyBinding {
            id: Uuid::new_v4(),
            issuer: "legacy-agent".into(),
            generation: 4,
            protocol: LEGACY[0],
        };
        let touched = Instant::now();
        let session = Session {
            issuer: binding.issuer.clone(),
            generation: binding.generation,
            protocol: binding.protocol,
            touched,
        };
        sessions.0.lock().unwrap().insert(binding.id, session);
        assert!(sessions.current(&binding));
        assert_eq!(sessions.0.lock().unwrap()[&binding.id].touched, touched);
        sessions
            .0
            .lock()
            .unwrap()
            .get_mut(&binding.id)
            .unwrap()
            .generation += 1;
        assert!(!sessions.current(&binding));
        sessions.0.lock().unwrap().remove(&binding.id);
        assert!(!sessions.current(&binding));
    }

    #[test]
    fn projection_refusal_keeps_the_proved_id_for_a_durable_size_rejection() {
        let id = Uuid::new_v4().to_string();
        let original = tool_failure(ReadError::Rule(
            "RESULT_TOO_LARGE",
            json!({"source":"details"}),
        ));
        let refusal =
            projection_refusal(&original, Some(&id), StatusCode::PAYLOAD_TOO_LARGE).unwrap();
        let data = &refusal["structuredContent"];
        assert_eq!(data["command_id"], id);
        assert_eq!(data["error"]["code"], "RECEIPT_UNAVAILABLE");
        assert_eq!(data["error"]["details"]["reason"], "result_too_large");
        assert_eq!(data["error"]["details"]["retryable"], false);
        let step = data["error"]["details"]["next_step"].as_str().unwrap();
        assert!(!step.contains("batch_get"), "{step}");
    }

    #[test]
    fn mcp_receipt_refusals_carry_a_truthful_retry_flag_and_the_kind_read() {
        let id = Uuid::new_v4().to_string();
        let details = |reply: &Value| reply["structuredContent"]["error"]["details"].clone();
        let fenced = Error::receipt_unavailable(&id, Error::Fenced);
        let refused = details(&tool_failure(ReadError::Auth(fenced.into())));
        assert_eq!(refused["reason"], "store_refused");
        assert_eq!(refused["retryable"], false);
        let lost = Error::receipt_unavailable(&id, Error::Database(None));
        let refused = details(&tool_failure(ReadError::Auth(lost.into())));
        assert_eq!(refused["reason"], "receipt_read_failed");
        assert_eq!(refused["retryable"], true);
        let receipt = json!({"isError":true,"structuredContent":{"command_id":id,
            "error":{"code":"RECEIPT_UNAVAILABLE","details":{}}}});
        let refusal = projection_refusal(&receipt, None, StatusCode::BAD_REQUEST).unwrap();
        assert_eq!(details(&refusal)["reason"], "projection_failed");
        assert_eq!(details(&refusal)["retryable"], false);
        let batch = json!({"isError":false,"structuredContent":{"command_id":id,
            "data":{"batch_id":"b","results":[]}}});
        let refusal = projection_refusal(&batch, Some(&id), StatusCode::TOO_MANY_REQUESTS).unwrap();
        assert_eq!(details(&refusal)["retryable"], true);
        let step = details(&refusal)["next_step"].as_str().unwrap().to_owned();
        assert!(step.contains("batch_get"), "{step}");
    }
}
