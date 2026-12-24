//! Read-only preflight validation shared by `work_validate` (CL-660).
mod acceptance;
pub mod helpers;
mod review;
mod review_findings;
mod submit;
#[cfg(test)]
mod tests;

pub use review::{ReviewBodyCtx, validate_review_body};
pub use submit::{SubmitBodyCtx, validate_submit_body};

use crate::{claim, submit_prepare::db as shared_db, validation};
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use sqlx::PgConnection;

const MAX_ISSUES: usize = 100;

pub struct Collector {
    operation: &'static str,
    current_revision: Option<i64>,
    total_issues: usize,
    error_count: usize,
    issues: Vec<Value>,
    checks: Vec<Value>,
    unavailable: Vec<Value>,
    missing_evidence: Vec<Value>,
}

impl Collector {
    pub fn new(operation: &'static str) -> Self {
        Self {
            operation, current_revision: None, total_issues: 0, error_count: 0,
            issues: Vec::new(), checks: Vec::new(), unavailable: Vec::new(), missing_evidence: Vec::new(),
        }
    }
    pub fn set_revision(&mut self, rev: i64) { self.current_revision = Some(rev); }
    pub fn error_count(&self) -> usize { self.error_count }
    pub(super) fn add_missing(&mut self, item: Value) { self.missing_evidence.push(item); }
    pub fn code(&mut self, path: &str, code: &'static str) -> Result<(), Fault> { self.push_fault(path, Fault::code(code), None) }
    pub fn bad(&mut self, path: &str, expected: &str) -> Result<(), Fault> {
        self.push_fault(path, Fault::Rule("INVALID_INPUT", json!({"field": path, "expected": expected})), None)
    }
    pub(super) fn stale(&mut self, path: &str, reason: &str, exp: Value, act: Value, next: &str) -> Result<(), Fault> {
        self.push_fault(path, Fault::stale_evidence(reason, exp, act, next), None)
    }
    pub fn err<T>(&mut self, path: &str, r: Result<T, Fault>) -> Result<Option<T>, Fault> {
        match r { Ok(v) => Ok(Some(v)), Err(e) => { self.push_fault(path, e, None)?; Ok(None) } }
    }
    pub(super) fn inv<T>(&mut self, r: Result<T, validation::Invalid>) -> Result<Option<T>, Fault> {
        match r { Ok(v) => Ok(Some(v)), Err(i) => { self.push_fault(&i.field, Fault::Rule("INVALID_INPUT", i.details()), None)?; Ok(None) } }
    }
    pub fn check(&mut self, name: &str, passed: bool, reason: Option<&str>) {
        let mut row = json!({"check": name, "status": if passed { "passed" } else { "failed" }});
        if let Some(r) = reason { row["reason"] = json!(r); }
        self.checks.push(row);
    }
    pub fn unavailable(&mut self, name: &str, reason: impl Into<String>) {
        let r = reason.into();
        self.checks.push(json!({"check": name, "status": "unavailable", "reason": &r}));
        self.unavailable.push(json!({"check": name, "reason": r}));
    }
    pub fn push(&mut self, path: &str, severity: &str, code: &'static str, msg: impl Into<String>, extra: Value) {
        if severity == "error" { self.error_count += 1; }
        self.total_issues += 1;
        if self.issues.len() >= MAX_ISSUES { return; }
        let mut row = json!({"path": path, "severity": severity, "code": code, "message": msg.into()});
        if let Some(rev) = self.current_revision { row["current_revision"] = json!(rev); }
        merge_extra(&mut row, &extra);
        self.issues.push(row);
    }
    pub fn push_fault(&mut self, fallback: &str, fault: Fault, next: Option<Value>) -> Result<(), Fault> {
        let Fault::Rule(code, d) = fault else { return Err(fault); };
        if let Some(r) = d["current_revision"].as_i64() { self.current_revision.get_or_insert(r); }
        let path = fault_path(fallback, &d);
        let missing = d.get("uncovered_items").or_else(|| d.get("missing_evidence_types")).cloned();
        if let Some(arr) = missing.as_ref().and_then(Value::as_array) { self.missing_evidence.extend(arr.iter().cloned()); }
        let extra = fault_extra(code, &d, missing, next);
        let msg = d["message"].as_str().or(d["reason"].as_str()).or(d["next_step"].as_str())
            .map(str::to_owned).unwrap_or_else(|| format!("Validation failed with {code}"));
        self.push(&path, "error", code, msg, extra);
        Ok(())
    }
    pub fn merge_member(&mut self, prefix: &str, child: Self) {
        self.error_count += child.error_count;
        self.total_issues += child.total_issues;
        let room = MAX_ISSUES.saturating_sub(self.issues.len());
        for mut issue in child.issues.into_iter().take(room) {
            issue["path"] = json!(prefixed_path(prefix, issue["path"].as_str().unwrap_or_default()));
            self.issues.push(issue);
        }
        for mut c in child.checks { c["check"] = json!(format!("{prefix}{}", c["check"].as_str().unwrap_or_default())); self.checks.push(c); }
        for mut u in child.unavailable { u["check"] = json!(format!("{prefix}{}", u["check"].as_str().unwrap_or_default())); self.unavailable.push(u); }
        self.missing_evidence.extend(child.missing_evidence);
    }
    pub fn finish(self) -> Value {
        let status = if self.error_count > 0 { "invalid" } else if !self.unavailable.is_empty() { "incomplete_checks" } else { "valid" };
        json!({
            "read_only": true, "mutates_state": false, "operation": self.operation,
            "valid": status == "valid", "status": status, "current_revision": self.current_revision,
            "issue_count": self.total_issues, "truncated": self.total_issues > MAX_ISSUES,
            "issues": self.issues, "checks": self.checks, "unavailable_checks": self.unavailable,
            "missing_evidence": self.missing_evidence, "rechecks_on_write": true,
        })
    }
}

fn fault_path(fallback: &str, details: &Value) -> String {
    if let Some(field) = details["field"].as_str() && (!fallback.contains(['.', '[']) || field.starts_with(fallback)) {
        return field.to_owned();
    }
    if fallback == "acceptance_evidence" && let Some(i) = details["item_index"].as_u64() {
        return format!("acceptance_evidence[{i}]");
    }
    fallback.to_owned()
}
fn fault_extra(code: &str, details: &Value, missing: Option<Value>, next: Option<Value>) -> Value {
    let mut extra = json!({});
    if let Some(v) = details.get("expected") { extra["expected"] = v.clone(); }
    if let Some(v) = details.get("actual") { extra["actual"] = v.clone(); }
    if let Some(m) = missing { extra["missing_evidence"] = m; }
    if let Some(step) = next.or_else(|| default_next_step(code, details)) { extra["next_step"] = step; }
    extra
}
fn merge_extra(row: &mut Value, extra: &Value) {
    if let (Some(dst), Some(src)) = (row.as_object_mut(), extra.as_object()) {
        for (k, v) in src { dst.entry(k.clone()).or_insert_with(|| v.clone()); }
    }
}
fn prefixed_path(prefix: &str, cur: &str) -> String {
    if cur.is_empty() { prefix.trim_end_matches('.').to_owned() } else { format!("{prefix}{cur}") }
}

pub async fn read_binding(db: &mut PgConnection, project: &str, session: &str) -> Result<Option<claim::Binding>, Fault> {
    shared_db::read_binding(db, project, session).await
}
pub async fn load_ticket(db: &mut PgConnection, project: &str, task: &str) -> Result<Value, Fault> {
    shared_db::load_ticket(db, project, task).await
}
pub async fn has_blocking_requests(db: &mut PgConnection, project: &str, task: &str) -> Result<bool, Fault> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM checklist.human_requests WHERE project_id=$1 AND task_id=$2 AND task_id IS NOT NULL AND blocking AND state NOT IN ('answered','resolved','canceled','cancelled','superseded'))").bind(project).bind(task).fetch_one(db).await?)
}
pub async fn has_active_source_executions(db: &mut PgConnection, project: &str, task: &str, attempt: &str) -> Result<bool, Fault> {
    Ok(sqlx::query_scalar("WITH RECURSIVE tree AS (SELECT id FROM checklist.attempts WHERE project_id=$1 AND task_id=$2 AND id=$3 UNION SELECT child.id FROM checklist.attempts child JOIN tree t ON child.parent_attempt_id=t.id WHERE child.project_id=$1 AND child.task_id=$2 AND child.state='active') SELECT EXISTS(SELECT 1 FROM tree t JOIN checklist.workflow_records w ON w.project_id=$1 AND w.family='source_execution' AND w.parent_id=t.id WHERE w.state IN ('queued','running','interrupted') OR w.details->'process_stop_unverified'='true'::jsonb)").bind(project).bind(task).bind(attempt).fetch_one(db).await?)
}

const NEXT_STEPS: &[(&[&str], &str, &str)] = &[
    (&["REVISION_CONFLICT", "REVISION_REQUIRED", "DIRECTION_CURSOR_REQUIRED", "CURSOR_RESET"], "task_context", "Read task_context to refresh revision and direction_cursor."),
    (&["USER_DIRECTION_PENDING"], "work_checkpoint", "Address unresolved owner directions with work_checkpoint."),
    (&["CLAIM_RECOVERY_REQUIRED", "STALE_CLAIM"], "work_takeover", "Verify or recover the active claim and refresh claim_token."),
    (&["REVIEW_INDEPENDENCE"], "review_prepare", "Assign a separate independent non-contributor reviewer session."),
    (&["ACCEPTANCE_EVIDENCE_MISSING", "EVIDENCE_STALE"], "work_submit_prepare", "Run work_submit_prepare to inspect fresh captures, attachments and missing acceptance proof."),
    (&["FINDINGS_UNRESOLVED"], "review_context", "Resolve or address open blocking findings before recording pass."),
    (&["REVIEW_ASSESSMENT_REQUIRED", "REVIEW_ASSESSMENT_INCOMPLETE", "REVIEW_EVIDENCE_MISSING", "IMAGE_INSPECTION_REQUIRED", "REVIEW_TARGET_MISMATCH"], "review_prepare_assessment", "Run review_prepare_assessment to refresh the pinned contract, eligible evidence and images."),
    (&["CHILD_WRITERS_ACTIVE", "SOURCE_EXECUTION_ACTIVE"], "work_resume", "Finish or release active child writers and source executions."),
];

pub(super) fn default_next_step(code: &str, d: &Value) -> Option<Value> {
    if code == "POLICY_ACK_REQUIRED" {
        return Some(json!({"tool": d["next_tool"].as_str().unwrap_or("policy_acknowledge"), "arguments": {}, "description": "Acknowledge the pending project policy revision."}));
    }
    if let Some(step) = checklist_store_core::evidence_mismatch::target_mismatch_next_step(code, d) {
        return Some(step);
    }
    NEXT_STEPS.iter().find(|(cs, _, _)| cs.contains(&code)).map(|(_, t, desc)| json!({"tool": t, "arguments": {}, "description": desc}))
}
