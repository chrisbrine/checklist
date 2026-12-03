use super::{ReceiptWaitDeadline, Registry, bearer, commands, no_store, single};
use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::{Request, State},
    http::{Extensions, HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use checklist_api::object_routes::{AttachmentCommand, ObjectCommands};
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

const MODERN: &str = "2026-07-28";
const LEGACY: [&str; 2] = ["2025-11-25", "2025-03-26"];
const IDLE: Duration = Duration::from_secs(1800);
const SESSION_LIMIT: usize = 128;
const STATUS_URI: &str = "checklist://service/status";
const PROJECTS_URI: &str = "checklist://projects";

const READS: &[&str] = &[
    "project_list",
    "project_resolve",
    "project_settings_get",
    "policy_get",
    "policy_preview",
    "taxonomy_get",
    "task_list",
    "task_get",
    "task_context",
    "epic_list",
    "triage_list",
    "relation_list",
    "session_inbox",
    "session_list",
    "message_delivery_list",
    "review_context",
    "review_prepare",
    "review_request_get",
    "history_list",
    "work_health_get",
    "batch_list",
    "batch_get",
    "review_batch_inputs",
    "import_receipt_get",
    "ticket_cleanup_receipts",
    "cleanup_job_list",
    "cleanup_job_get",
    "backup_retention_status",
    "command_status",
    "operation_get",
    "operation_wait",
];

#[derive(Default)]
pub(super) struct Sessions(Mutex<BTreeMap<Uuid, Session>>);

struct Session {
    issuer: String,
    generation: i64,
    protocol: &'static str,
    touched: Instant,
}

impl Sessions {
    fn open(&self, subject: &Subject, protocol: &'static str) -> Result<Uuid, Error> {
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
        Ok(id)
    }

    fn check(&self, headers: &HeaderMap, subject: &Subject, close: bool) -> Result<(), Error> {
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
        if close {
            sessions.remove(&id);
        } else {
            session.touched = Instant::now();
        }
        Ok(())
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
#[derive(Default)]
struct ToolOutput {
    raw: Option<String>,
    receipt_id: Option<String>,
}
struct Tool {
    name: &'static str,
    read_only: bool,
    schema: Value,
}

mod transport;
use transport::*;
pub(super) use transport::{protect, router, stream_router};
mod exchange;
use exchange::*;
mod output;
use output::*;
mod schema;
use schema::*;
mod catalog;
pub use catalog::catalog_capabilities;
use catalog::*;
mod calls;
use calls::ToolCall;
mod reads;

#[cfg(test)]
mod integration_regressions {
    use super::*;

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
                tool_actions(tool)
                    .iter()
                    .any(|action| action.role == "worker"),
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
        let refusal = projection_refusal(&original, Some(&id)).unwrap();
        let data = &refusal["structuredContent"];
        assert_eq!(data["command_id"], id);
        assert_eq!(data["error"]["code"], "RECEIPT_UNAVAILABLE");
        assert_eq!(data["error"]["details"], json!({}));
    }
}
