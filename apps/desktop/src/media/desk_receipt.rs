//! Authoritative read and receipt reconciliation for `RoundDesk` (`L347`).
//! Settles pending locks only on authenticated server command receipts or
//! two-step observed change/deletion plus authoritative `NOT_FOUND`.
use super::{
    MediaNotice,
    desk::RoundDesk,
    desk_types::{CommandState, ObservedChange, TrackedCommand},
};
use serde_json::Value;
use std::collections::HashMap;
use uuid::Uuid;

impl RoundDesk {
    pub fn observe_read(
        &mut self,
        view: Uuid,
        path: &str,
        status: u16,
        body: Option<&str>,
    ) -> Option<MediaNotice> {
        let url = reqwest::Url::parse(&format!("https://localhost{path}")).ok()?;
        let params: HashMap<String, String> = url.query_pairs().into_owned().collect();
        let project = params.get("project_id")?.as_str();
        let payload: Value = serde_json::from_str(body?).ok()?;
        if let Some(raw_id) = url.path().strip_prefix("/v1/commands/") {
            let cmd_id = Uuid::parse_str(raw_id).ok()?;
            return self.observe_command_receipt(view, project, cmd_id, status, &payload);
        }
        self.observe_query(view, url.path(), project, &params, status, &payload)
    }

    fn observe_query(
        &mut self,
        view: Uuid,
        route: &str,
        project: &str,
        params: &HashMap<String, String>,
        status: u16,
        payload: &Value,
    ) -> Option<MediaNotice> {
        match route {
            "/v1/queries/media_round_header" => {
                let round = params.get("round_id")?.as_str();
                self.observe_round_header(project, round, status, payload);
                None
            }
            "/v1/queries/media_item_get" => {
                let round = params.get("round_id")?.as_str();
                let item = params.get("item_id")?.as_str();
                self.observe_item(project, round, item, status, payload);
                None
            }
            "/v1/queries/media_bulk_get" if status == 200 => {
                self.observe_bulk_get(view, project, &payload["data"])
            }
            _ => None,
        }
    }

    fn observe_bulk_get(&mut self, view: Uuid, project: &str, plan: &Value) -> Option<MediaNotice> {
        if plan["project_id"].as_str() != Some(project) {
            return None;
        }
        self.learn_bulk_plan(project, plan);
        let round_id = plan["round_id"].as_str()?.to_owned();
        let mut settled_any = false;
        for chunk in plan["chunk_results"].as_array()? {
            if !matches!(
                chunk["state"].as_str().unwrap_or(""),
                "committed" | "failed" | "superseded"
            ) {
                continue;
            }
            if let Some(cmd) = chunk["command_id"]
                .as_str()
                .and_then(|s| Uuid::parse_str(s).ok())
                && self.is_pending_for(cmd, project)
            {
                self.entries.remove(&cmd);
                settled_any = true;
            }
        }
        settled_any.then(|| MediaNotice {
            project: project.to_owned(),
            round_id,
            source: Some(view),
        })
    }

    fn is_pending_for(&self, cmd: Uuid, project: &str) -> bool {
        self.entries
            .get(&cmd)
            .is_some_and(|e| e.state == CommandState::Pending && e.project_id == project)
    }

    fn observe_round_header(&mut self, project: &str, round_id: &str, status: u16, body: &Value) {
        if status == 404 && body["error"]["code"] == "NOT_FOUND" {
            self.mark_round_deleted(project, round_id);
            return;
        }
        if status != 200 {
            return;
        }
        let round = &body["data"];
        if round["project_id"].as_str() != Some(project) || round["id"].as_str() != Some(round_id) {
            return;
        }
        let current_rev = round["revision"].as_i64();
        let current_token = round["observed_context_token"].as_str();
        for entry in self.entries.values_mut() {
            if entry.state != CommandState::Pending
                || entry.project_id != project
                || entry.round_id != round_id
            {
                continue;
            }
            let rev_moved = entry
                .expected_round_rev
                .zip(current_rev)
                .is_some_and(|(expected, actual)| actual > expected);
            let token_moved = entry
                .expected_context_token
                .as_deref()
                .zip(current_token)
                .is_some_and(|(expected, actual)| actual != expected);
            if rev_moved || token_moved {
                entry.observed_change = ObservedChange::Changed;
            }
        }
    }

    fn mark_round_deleted(&mut self, project: &str, round_id: &str) {
        for entry in self.entries.values_mut() {
            if entry.state == CommandState::Pending
                && entry.project_id == project
                && entry.round_id == round_id
            {
                entry.observed_change = ObservedChange::RoundDeleted;
            }
        }
    }

    fn observe_item(
        &mut self,
        project: &str,
        round_id: &str,
        item_id: &str,
        status: u16,
        body: &Value,
    ) {
        if status != 200 {
            return;
        }
        let item = &body["data"];
        if item["project_id"].as_str() != Some(project)
            || item["round_id"].as_str() != Some(round_id)
            || item["id"].as_str() != Some(item_id)
        {
            return;
        }
        let Some(current_rev) = item["revision"].as_i64() else {
            return;
        };
        for entry in self.entries.values_mut() {
            if entry.state == CommandState::Pending
                && entry.project_id == project
                && entry.round_id == round_id
                && entry
                    .expected_item_revs
                    .get(item_id)
                    .is_some_and(|expected| current_rev > *expected)
            {
                entry.observed_change = ObservedChange::Changed;
            }
        }
    }

    fn observe_command_receipt(
        &mut self,
        view: Uuid,
        project: &str,
        cmd_id: Uuid,
        status: u16,
        body: &Value,
    ) -> Option<MediaNotice> {
        let entry = self.entries.get(&cmd_id)?;
        if entry.state != CommandState::Pending || entry.project_id != project {
            return None;
        }
        if !receipt_settles(status, body, entry) {
            return None;
        }
        let settled = self.entries.remove(&cmd_id)?;
        Some(MediaNotice {
            project: settled.project_id,
            round_id: settled.round_id,
            source: Some(view),
        })
    }
}

fn receipt_settles(status: u16, body: &Value, entry: &TrackedCommand) -> bool {
    if status >= 500 || !scope_matches(body, entry) || !body["reconciliation"].is_object() {
        return false;
    }
    let rec = &body["reconciliation"];
    is_expired_receipt(status, body, rec, entry)
        || is_absent_receipt(status, body, rec, entry)
        || is_terminal_receipt(status, body, rec, entry)
}

fn is_expired_receipt(status: u16, body: &Value, rec: &Value, entry: &TrackedCommand) -> bool {
    status == 410
        && body["error"]["code"] == "COMMAND_RESULT_EXPIRED"
        && (rec["outcome"] == "expired" || body["command_id"] == entry.command_id.to_string())
}

fn is_absent_receipt(status: u16, body: &Value, rec: &Value, entry: &TrackedCommand) -> bool {
    status == 404
        && entry.observed_change != ObservedChange::Unchanged
        && body["error"]["code"] == "NOT_FOUND"
        && rec["outcome"] == "unavailable"
        && rec["stop_condition"]["reason"] == "not_found"
        && body.get("command_outcome").is_none_or(Value::is_null)
}

fn is_terminal_receipt(status: u16, body: &Value, rec: &Value, entry: &TrackedCommand) -> bool {
    if rec["definitive"] != true || body["command_id"] != entry.command_id.to_string() {
        return false;
    }
    let applied =
        status == 200 && rec["outcome"] == "applied" && body["command_outcome"] == "succeeded";
    let failed = rec["outcome"] == "failed"
        && matches!(
            body["command_outcome"].as_str(),
            Some("failed" | "rejected")
        );
    applied || failed
}

fn scope_matches(body: &Value, entry: &TrackedCommand) -> bool {
    let cmd = entry.command_id.to_string();
    for source in [body, &body["reconciliation"]] {
        let Some(obj) = source.as_object() else {
            continue;
        };
        for (key, expected) in [
            ("command_id", cmd.as_str()),
            ("project_id", entry.project_id.as_str()),
            ("method", entry.method.as_str()),
        ] {
            if let Some(actual) = obj.get(key)
                && actual.as_str() != Some(expected)
            {
                return false;
            }
        }
    }
    true
}
