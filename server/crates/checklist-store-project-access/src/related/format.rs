//! Bounded excerpt formatting and stable source-reference assembly for `task_find_related`.

use super::db::{
    CandidateRow, CheckpointIssueRow, DirectionRow, FindingRow, HumanAnswerRow, HydratedEvidence,
    ManifestRow, ProjectHeader, ReviewRow, TaskRelationRow,
};
use super::input::RelatedQuery;
use checklist_store_workspace_queries::related_text::{QueryTokens, RankedDecision, RankedMatch, bound_excerpt};
use serde_json::{Value, json};

const BRIEF_EXCERPT_CHARS: usize = 280;
const EVIDENCE_EXCERPT_CHARS: usize = 240;

pub(super) struct PageMeta {
    pub limit: usize, pub offset: usize, pub total_matching: usize,
    pub pool_truncated: bool, pub has_more: bool, pub next_cursor: Option<String>,
}

pub(super) struct ResponseCtx<'a> {
    pub project: &'a str, pub header: &'a ProjectHeader, pub query: &'a RelatedQuery,
    pub signals: &'a QueryTokens, pub rows: &'a [CandidateRow],
    pub all_ranked: &'a [RankedMatch], pub page_items: &'a [&'a RankedMatch],
    pub evidence: &'a HydratedEvidence, pub decisions: &'a [RankedDecision], pub page: PageMeta,
}

pub(super) fn build_response(c: &ResponseCtx<'_>) -> Value {
    let dup = c.all_ranked.iter().filter(|x| x.classification == "likely_duplicate").count();
    let completed = c.all_ranked.iter().filter(|x| is_completed(&c.rows[x.index].status_category)).count();
    let archived = c.all_ranked.iter().filter(|x| c.rows[x.index].archived).count();
    let candidates: Vec<Value> = c.page_items.iter().map(|m| format_candidate(c.project, &c.rows[m.index], m, c.evidence, c.query.summary)).collect();
    let relevant_decisions: Vec<Value> = c.decisions.iter().map(|d| format_pinned_decision(c.project, c.header.decisions_revision, d)).collect();
    let mut result = json!({
        "read_only": true, "grants_authority": false,
        "automatic_actions": {"merged": false, "created": false, "assigned": false, "remote_model_called": false},
        "project_id": c.project, "project_key_prefix": c.header.key_prefix, "include_archived": c.query.include_archived,
        "query_summary": {
            "extracted_keys": c.signals.explicit_keys, "term_count": c.signals.all_tokens.len(),
            "path_count": c.query.paths.len(), "seed_task_id": c.query.task_id, "epic_id": c.query.epic_id
        },
        "summary": {
            "total_candidates": c.all_ranked.len(), "likely_duplicate_count": dup,
            "related_count": c.all_ranked.len().saturating_sub(dup),
            "completed_matches": completed, "archived_matches": archived,
            "relevant_decision_count": relevant_decisions.len()
        },
        "candidates": candidates, "relevant_decisions": relevant_decisions,
        "page": {
            "limit": c.page.limit, "offset": c.page.offset, "returned": c.page_items.len(),
            "total_matching": c.page.total_matching, "pool_truncated": c.page.pool_truncated,
            "has_more": c.page.has_more, "next_cursor": c.page.next_cursor
        }
    });
    if c.query.summary {
        result["projection"] = json!("summary_v1");
    }
    result
}

// Evidence IDs inherit project and ticket identity from their enclosing result.
fn summarize(candidate: &mut Value) {
    let fields = candidate.as_object_mut().expect("candidate");
    fields.retain(|key, _| !matches!(key.as_str(), "brief_excerpt" | "reasons" | "source_ref"));
    let evidence = candidate["matched_evidence"].as_object_mut().expect("evidence");
    for row in evidence.values_mut().flat_map(|rows| rows.as_array_mut().expect("evidence rows")) {
        let fields = row.as_object_mut().expect("evidence row");
        let source = fields.remove("source_ref").expect("evidence reference");
        fields.retain(|k, _| !matches!(k.as_str(), "excerpt" | "truncated" | "matched_terms" | "related_task_title"));
        if let Some(id) = source.get("record_id") { fields.insert("record_id".into(), id.clone()); }
    }
}

fn format_candidate(project: &str, r: &CandidateRow, item: &RankedMatch, ev: &HydratedEvidence, summary: bool) -> Value {
    let (brief_text, brief_trunc) = bound_excerpt(&r.brief, BRIEF_EXCERPT_CHARS);
    let reasons: Vec<Value> = item.reasons.iter().map(|m| json!({"kind": m.kind, "summary": m.summary, "weight": m.weight})).collect();
    let acc: Vec<Value> = item.matched_acceptance.iter().map(|a| {
        let (text, trunc) = bound_excerpt(&a.text, EVIDENCE_EXCERPT_CHARS);
        json!({ "item": a.item, "excerpt": text, "truncated": trunc, "matched_terms": a.matched_terms,
            "source_ref": task_ref(project, r, "acceptance_item", json!({"item": a.item})) })
    }).collect();
    let mut candidate = json!({
        "task_id": r.id, "key": r.key, "title": r.title,
        "classification": item.classification, "score": item.score,
        "classification_reason": item.classification_reason, "reasons": reasons,
        "current_status": format_status(r),
        "brief_excerpt": {"text": brief_text, "truncated": brief_trunc},
        "matched_evidence": {
            "acceptance_requirements": acc,
            "unresolved_findings": format_findings(project, r, ev.findings.get(&r.id).map_or(&[][..], Vec::as_slice)),
            "known_limitations": format_limitations(project, r, ev),
            "relations": format_relations(project, r, ev.relations.get(&r.id).map_or(&[][..], Vec::as_slice)),
            "decisions": format_ticket_decisions(project, r, ev.directions.get(&r.id).map_or(&[][..], Vec::as_slice), ev.answers.get(&r.id).map_or(&[][..], Vec::as_slice), summary)
        },
        "source_ref": task_ref(project, r, "task", json!({}))
    });
    if summary { summarize(&mut candidate); }
    candidate
}

fn format_status(r: &CandidateRow) -> Value {
    json!({
        "status_name": r.status_name, "status_category": r.status_category, "readiness": r.readiness,
        "priority": r.priority, "archived": r.archived, "previously_completed": is_completed(&r.status_category),
        "disposition": r.disposition, "canonical_task_id": r.duplicate_of_task_id.as_deref().unwrap_or(&r.id),
        "revision": r.revision, "epic_id": r.epic_id, "epic_key": r.epic_key, "epic_name": r.epic_name, "updated_at": r.updated_at
    })
}

fn format_findings(project: &str, r: &CandidateRow, rows: &[FindingRow]) -> Vec<Value> {
    rows.iter().take(5).map(|f| {
        let (text, trunc) = bound_excerpt(&f.body, EVIDENCE_EXCERPT_CHARS);
        json!({ "finding_id": f.id, "gate": f.gate, "severity": f.severity, "excerpt": text, "truncated": trunc,
            "source_ref": task_ref(project, r, "finding", json!({"finding_id": f.id})) })
    }).collect()
}

fn format_limitations(project: &str, r: &CandidateRow, ev: &HydratedEvidence) -> Vec<Value> {
    let mut out = Vec::new();
    push_manifest_lims(project, r, ev.manifests.get(&r.id).map_or(&[][..], Vec::as_slice), &mut out);
    push_review_lims(project, r, ev.reviews.get(&r.id).map_or(&[][..], Vec::as_slice), &mut out);
    push_checkpoint_lims(project, r, ev.checkpoints.get(&r.id).map_or(&[][..], Vec::as_slice), &mut out);
    out
}

fn push_manifest_lims(project: &str, r: &CandidateRow, manifests: &[ManifestRow], out: &mut Vec<Value>) {
    let rows = manifests.iter().flat_map(|m| m.acceptance_evidence.as_array().into_iter().flatten().map(move |row| (m.id.as_str(), row)));
    for (mid, row) in rows {
        if out.len() >= 5 { return; }
        let Some(lim) = row["limitation"].as_str().map(str::trim).filter(|s| !s.is_empty()) else { continue };
        let (text, trunc) = bound_excerpt(lim, EVIDENCE_EXCERPT_CHARS);
        out.push(json!({ "source": "manifest_acceptance_limitation", "item": row["item"], "excerpt": text, "truncated": trunc,
            "source_ref": task_ref(project, r, "manifest", json!({"record_id": mid})) }));
    }
}

fn push_review_lims(project: &str, r: &CandidateRow, reviews: &[ReviewRow], out: &mut Vec<Value>) {
    for rev in reviews {
        if out.len() >= 5 { return; }
        let note = rev.blocked_on.as_deref().or(rev.reason.as_deref()).map(str::trim).filter(|s| !s.is_empty());
        if rev.verdict != "pass" && let Some(msg) = note {
            let (text, trunc) = bound_excerpt(msg, EVIDENCE_EXCERPT_CHARS);
            out.push(json!({ "source": "review_verdict", "gate": rev.gate, "verdict": rev.verdict, "excerpt": text, "truncated": trunc,
                "source_ref": task_ref(project, r, "review", json!({"record_id": rev.id})) }));
        }
    }
}

fn push_checkpoint_lims(project: &str, r: &CandidateRow, checkpoints: &[CheckpointIssueRow], out: &mut Vec<Value>) {
    let issues = checkpoints.iter().flat_map(|ck| ck.open_issues.as_array().into_iter().flatten().map(move |i| (ck.id.as_str(), i)));
    for (ck_id, issue) in issues {
        if out.len() >= 5 { return; }
        let Some(sum) = issue["summary"].as_str().map(str::trim).filter(|s| !s.is_empty()) else { continue };
        let (text, trunc) = bound_excerpt(sum, EVIDENCE_EXCERPT_CHARS);
        out.push(json!({ "source": "checkpoint_open_issue", "severity": issue["severity"], "excerpt": text, "truncated": trunc,
            "source_ref": task_ref(project, r, "checkpoint", json!({"record_id": ck_id})) }));
    }
}

fn format_relations(project: &str, r: &CandidateRow, rows: &[TaskRelationRow]) -> Vec<Value> {
    rows.iter().take(5).map(|rel| {
        let (title, _) = bound_excerpt(&rel.other_title, 160);
        json!({
            "relation_id": rel.id, "relation": rel.relation, "direction": rel.direction, "required": rel.required,
            "related_task_id": rel.other_task_id, "related_task_key": rel.other_key,
            "related_task_title": title, "related_status_category": rel.other_status_category,
            "source_ref": { "kind": "relation", "project_id": project, "task_id": r.id, "task_key": r.key,
                "relation_id": rel.id, "read_tool": "relation_list", "read_args": {"project_id": project, "task_id": r.id} }
        })
    }).collect()
}

fn format_ticket_decisions(project: &str, r: &CandidateRow, dirs: &[DirectionRow], answers: &[HumanAnswerRow], summary: bool) -> Vec<Value> {
    let mut out = Vec::new();
    for d in dirs.iter().take(3) {
        let (text, extra_trunc) = bound_excerpt(&d.body, EVIDENCE_EXCERPT_CHARS);
        out.push(json!({
            "kind": "owner_direction", "id": d.id, "message_kind": d.kind, "origin": d.origin,
            "owner_verified": d.origin == "owner_verified", "created_at": d.created_at,
            "excerpt": text, "truncated": d.body_truncated || extra_trunc,
            "source_ref": task_ref(project, r, "message", json!({"record_id": d.id}))
        }));
    }
    for a in answers.iter().take(5usize.saturating_sub(out.len())) {
        let (text, trunc) = bound_excerpt(&answer_summary(&a.title, &a.response_payload), EVIDENCE_EXCERPT_CHARS);
        let mut answer = json!({
            "kind": "owner_answer", "id": a.response_id, "request_id": a.request_id, "origin": a.origin,
            "owner_verified": a.origin == "owner_verified", "excerpt": text, "truncated": trunc,
            "source_ref": { "kind": "human_request", "project_id": project, "task_id": r.id, "task_key": r.key,
                "request_id": a.request_id, "read_tool": "human_request_get", "read_args": {"project_id": project, "request_id": a.request_id} }
        });
        if summary { answer["created_at"] = json!(a.created_at); }
        out.push(answer);
    }
    out
}

fn answer_summary(title: &str, payload: &Value) -> String {
    let mut parts = Vec::new();
    if !title.trim().is_empty() { parts.push(title.trim().to_owned()); }
    for ans in payload["answers"].as_array().into_iter().flatten().take(3) {
        parts.extend(ans["selected_options"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned));
        if let Some(txt) = ans["text"].as_str().map(str::trim).filter(|s| !s.is_empty()) { parts.push(txt.to_owned()); }
    }
    if let Some(note) = payload["note"].as_str().map(str::trim).filter(|s| !s.is_empty()) { parts.push(note.to_owned()); }
    parts.join(": ")
}

fn format_pinned_decision(project: &str, rev: i64, d: &RankedDecision) -> Value {
    let (text, trunc) = bound_excerpt(&d.body, BRIEF_EXCERPT_CHARS);
    json!({
        "decision_id": d.id, "title": d.title, "origin": d.origin, "owner_verified": d.owner_verified,
        "revision": d.revision, "matched_terms": d.matched_terms, "reason": d.reason,
        "excerpt": text, "truncated": trunc,
        "source_ref": { "kind": "pinned_decision", "project_id": project, "decision_id": d.id,
            "decisions_revision": rev, "read_tool": "project_settings_get", "read_args": {"project_id": project} }
    })
}

fn task_ref(project: &str, r: &CandidateRow, kind: &str, extra: Value) -> Value {
    let mut obj = json!({
        "kind": kind, "project_id": project, "task_id": r.id, "task_key": r.key,
        "read_tool": "task_context", "read_args": {"project_id": project, "task_id": r.id}
    });
    if let (Some(dst), Some(src)) = (obj.as_object_mut(), extra.as_object()) {
        for (k, v) in src { dst.insert(k.clone(), v.clone()); }
    }
    obj
}

fn is_completed(cat: &str) -> bool {
    matches!(cat, "done" | "completed")
}
