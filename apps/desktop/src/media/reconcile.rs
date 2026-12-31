//! Authoritative desktop journal mapping for `GET /v1/commands/{page_id}` reconciliation (`L347`).
//! Maps page-minted command IDs to the server-admitted `command_id` stored in the encrypted
//! `"commands"` journal, verifies returned identity fields, rewrites them back to `page_id`,
//! and syncs settled terminal receipts into the journal.
use crate::{auth::Session, capabilities::valid_id, journal, state::State};
use anyhow::Result;
use checklist_client_transport::command::canonical_id;
use checklist_desktop_core::TransportReply;
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) struct CommandRead {
    pub page_id: Uuid,
    pub server_id: Uuid,
    pub project: Option<String>,
    pub method: String,
    pub settled: bool,
    pub upstream_path: String,
}

pub(super) fn prepare_command_read(state: &State, path: &str) -> Result<Option<CommandRead>> {
    let Ok(url) = reqwest::Url::parse(&format!("https://localhost{path}")) else {
        return Ok(None);
    };
    let Some(raw_id) = url.path().strip_prefix("/v1/commands/") else {
        return Ok(None);
    };
    if raw_id.contains('/') {
        return Ok(None);
    }
    let Ok(page_id) = canonical_id(raw_id) else {
        return Ok(None);
    };
    let Some(project) = parse_scope_query(&url) else {
        return Ok(None);
    };
    let Some(record) = journal::lookup(state, page_id)? else {
        return Ok(None);
    };
    if record.project != project {
        return Ok(None);
    }
    let upstream_path = match url.query() {
        Some(query) => format!("/v1/commands/{}?{query}", record.server_id),
        None => format!("/v1/commands/{}", record.server_id),
    };
    Ok(Some(CommandRead {
        page_id,
        server_id: record.server_id,
        project: record.project,
        method: record.method,
        settled: record.settled,
        upstream_path,
    }))
}

fn parse_scope_query(url: &reqwest::Url) -> Option<Option<String>> {
    let mut project = None;
    for (key, value) in url.query_pairs() {
        if key != "project_id" || project.is_some() || !valid_id(&value) {
            return None;
        }
        project = Some(value.into_owned());
    }
    Some(project)
}

pub(super) fn rewrite_command_reply(
    session: &Session,
    read: &CommandRead,
    reply: &mut TransportReply,
) -> Result<()> {
    if reply.status >= 500 || matches!(reply.status, 401 | 403) {
        return Ok(());
    }
    let Some(raw) = reply.body.as_deref() else {
        return Ok(());
    };
    let Ok(mut body) = serde_json::from_str::<Value>(raw) else {
        return Ok(());
    };
    if !matches_server_identity(&body, read) {
        return Ok(());
    }
    if !read.settled && is_terminal_journal_receipt(reply.status, &body, read.server_id) {
        let _ = journal::sync_receipt(session, read.page_id, reply.clone());
    }
    if read.server_id != read.page_id {
        rewrite_ids(
            &mut body,
            &read.server_id.to_string(),
            &read.page_id.to_string(),
        );
        reply.body = Some(body.to_string());
    }
    Ok(())
}

fn matches_server_identity(body: &Value, read: &CommandRead) -> bool {
    let server = read.server_id.to_string();
    for source in [body, &body["reconciliation"]] {
        let Some(obj) = source.as_object() else {
            continue;
        };
        if !field_matches(obj, "command_id", Some(server.as_str()))
            || !field_matches(obj, "project_id", read.project.as_deref())
            || !field_matches(obj, "method", Some(read.method.as_str()))
        {
            return false;
        }
    }
    true
}

fn field_matches(obj: &serde_json::Map<String, Value>, key: &str, expected: Option<&str>) -> bool {
    match obj.get(key) {
        None | Some(Value::Null) => true,
        Some(actual) => actual.as_str() == expected,
    }
}

fn is_terminal_journal_receipt(status: u16, body: &Value, server_id: Uuid) -> bool {
    let rec = &body["reconciliation"];
    if rec["definitive"] != true || body["command_id"] != server_id.to_string() {
        return false;
    }
    let applied =
        status == 200 && rec["outcome"] == "applied" && body["command_outcome"] == "succeeded";
    let failed = (400..500).contains(&status)
        && rec["outcome"] == "failed"
        && matches!(
            body["command_outcome"].as_str(),
            Some("failed" | "rejected")
        );
    applied || failed
}

fn rewrite_ids(body: &mut Value, server: &str, page: &str) {
    if body["command_id"].as_str() == Some(server) {
        body["command_id"] = json!(page);
    }
    if body["reconciliation"]["command_id"].as_str() == Some(server) {
        body["reconciliation"]["command_id"] = json!(page);
    }
    if body["error"]["details"]["command_id"].as_str() == Some(server) {
        body["error"]["details"]["command_id"] = json!(page);
    }
}
