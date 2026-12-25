use super::{ReceiptWaitDeadline, Registry, bearer, commands, no_store, single};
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
use checklist_api_objects::object_routes::{AttachmentCommand, ObjectCommands};
use checklist_domain::identity::{Audience, Permission};
use checklist_store_activity_service::activity::HistoryQuery;
use checklist_store_admission::CommandId;
use checklist_store_communication_service::communication::InboxBudget;
use checklist_store_core::{AuthError, Error};
use checklist_store_projects::ReadError;
use checklist_store_runtime::{
    communication::pickup_actions,
    identity::{
        ActivityAuthority, AgentAction, CommunicationProjection, CommunicationRead, Mutation,
        ReceiptLocator, Subject,
    },
};
use serde::Deserialize;
use serde_json::{Map, Value, json, value::RawValue};
use std::{
    collections::BTreeMap,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};
use uuid::Uuid;

use checklist_api::base::mcp::{MODERN, STATUS_URI, status_request};
const LEGACY: [&str; 2] = ["2025-11-25", "2025-03-26"];
const IDLE: Duration = Duration::from_secs(1800);
const SESSION_LIMIT: usize = 128;
const PROJECTS_URI: &str = "checklist://projects";

#[derive(Default)]
pub(super) struct Sessions(Mutex<BTreeMap<Uuid, Session>>);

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
    fn authority(self, registry: Registry) -> StreamAuthority {
        let binding = std::sync::Arc::new(self);
        StreamAuthority::new(move || {
            let allowed = registry.0.mcp.current(&binding);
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
#[derive(Default)]
struct ToolOutput {
    raw: Option<String>,
    receipt_id: Option<String>,
    authority: Option<StreamAuthority>,
    call: Option<(String, Value)>,
    applied_receipt: bool,
}
mod transport;
use transport::*;
pub(super) use transport::{protect, router, stream_router};
mod exchange;
use exchange::*;
mod output;
use output::*;
mod families;
mod schema;
pub(super) use families::registered_command_actions;
use families::{Tool, find_tool, tools, worker_read};
mod catalog;
pub use catalog::catalog_capabilities;
pub(super) use catalog::known_agent_capability;
mod calls;
use calls::ToolCall;
mod reads;

pub(super) fn named_read_schema(method: &str) -> Option<&'static Value> {
    find_tool(method)
        .filter(|tool| tool.read_only)
        .map(|tool| &tool.schema)
        .or_else(|| {
            (method == "agent_resolve")
                .then(|| schema::wire_definition(method))
                .flatten()
                .and_then(|definition| definition.get("inputSchema"))
        })
}

#[cfg(test)]
pub(super) fn published_names() -> impl Iterator<Item = &'static str> {
    tools().iter().map(|tool| tool.name)
}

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
    fn policy_and_session_contract_pairs_are_registered() {
        let routes = super::super::routes::deployment_routes().unwrap();
        let expected = [
            (
                "policy_preview",
                "POST",
                "/v1/commands/policy_preview",
                true,
            ),
            (
                "policy_propose",
                "POST",
                "/v1/commands/policy_propose",
                false,
            ),
            ("policy_apply", "POST", "/v1/commands/policy_apply", false),
            (
                "policy_acknowledge",
                "POST",
                "/v1/commands/policy_acknowledge",
                false,
            ),
            (
                "session_list",
                "GET",
                "/v1/projects/{project_id}/sessions",
                true,
            ),
            (
                "session_update",
                "POST",
                "/v1/commands/session_update",
                false,
            ),
        ];
        for (name, verb, path, read_only) in expected {
            assert!(
                routes
                    .iter()
                    .any(|route| route.method == verb && route.path == path),
                "{verb} {path}"
            );
            let tool = tools().iter().find(|tool| tool.name == name).expect(name);
            assert_eq!(tool.read_only, read_only, "{name}");
            assert!(
                tool.actions.iter().any(|action| action.role == "worker"),
                "{name}"
            );
        }
    }

    #[test]
    fn every_pickup_role_can_list_and_acknowledge_deliveries() {
        for role in ["worker", "reviewer", "orchestrator"] {
            let capabilities = catalog_capabilities(role);
            assert!(capabilities.contains("session_inbox"), "{role} inbox");
            assert!(
                capabilities.contains("message_ack"),
                "{role} acknowledgment"
            );
        }
        assert!(!catalog_capabilities("assistant").contains("session_inbox"));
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
