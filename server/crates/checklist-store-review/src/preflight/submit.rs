//! Read-only submit manifest, artifact-ref and source-capture preflight checks (CL-660).
use super::Collector;
use crate::{evidence_attachment::{self, AttachmentScope}, manifest, playtest, submit_prepare::db::SOURCE_CAPTURE_FORMAT, validation};
use checklist_store_projects::{Fault, revision};
use serde_json::{Value, json};
use sqlx::{PgConnection, types::Uuid};
use std::collections::BTreeSet;

pub struct SubmitBodyCtx<'a> {
    pub project: &'a str, pub task: Option<&'a str>, pub ticket: Option<&'a Value>, pub policy: Option<&'a Value>,
    pub attempt: Option<(&'a str, Option<&'a str>, Option<i64>, &'a Value)>, pub contributors: &'a [Value],
    pub verified_captures: &'a BTreeSet<String>, pub archive_backend: bool, pub owner: bool,
}

pub async fn validate_submit_body(db: &mut PgConnection, ctx: &SubmitBodyCtx<'_>, payload: &Value, col: &mut Collector) -> Result<(), Fault> {
    validate_manifest(db, ctx, payload, col).await?;
    super::acceptance::validate_acceptance(db, ctx, payload, col).await
}

async fn validate_manifest(db: &mut PgConnection, ctx: &SubmitBodyCtx<'_>, payload: &Value, col: &mut Collector) -> Result<(), Fault> {
    let before = col.error_count();
    let Some(mut ev) = col.inv(manifest::object(payload))? else { col.check("manifest_and_capture", false, None); return Ok(()); };
    let kind = check_manifest_envelope(&ev, col)?.map(str::to_owned);
    check_manifest_kind_and_playtest(db, ctx, payload, &mut ev, kind.as_deref(), col).await?;
    check_artifact_refs(db, ctx, &ev, kind.as_deref(), col).await?;
    if let (Some(task), Some(ticket), Some(policy), Some((_, _, _, attempt))) = (ctx.task, ctx.ticket, ctx.policy, ctx.attempt) {
        let scope = AttachmentScope { project:ctx.project, task, write:false };
        let pinned = attempt.get("policy_snapshot").filter(|p| attempt.get("council").is_some() && p.is_object())
            .map(|p| checklist_store_projects::effective_policy(p, ticket["kind"].as_str().unwrap_or("work")));
        let check = crate::council::Submission { scope, policy:pinned.as_ref().unwrap_or(policy), ticket, attempt, contributors:ctx.contributors };
        col.err("evidence_manifest.council", crate::council::verify(db, check, &mut ev).await)?;
    }
    col.check("manifest_and_capture", col.error_count() == before, None);
    Ok(())
}

fn check_manifest_envelope<'a>(ev: &'a Value, col: &mut Collector) -> Result<Option<&'a str>, Fault> {
    if ev.to_string().len() > 180_000 { col.bad("evidence_manifest", "at most 180000 bytes as JSON")?; }
    col.inv(manifest::measures(ev, "evidence_manifest.measures"))?;
    col.inv(manifest::kind(ev))
}

async fn check_manifest_kind_and_playtest(
    db: &mut PgConnection, ctx: &SubmitBodyCtx<'_>, payload: &Value, ev: &mut Value, kind: Option<&str>, col: &mut Collector,
) -> Result<(), Fault> {
    if kind == Some("decision") { check_decision_manifest(ctx, ev, col)?; }
    else if kind == Some("source") { check_source(db, ctx, payload, &ev["source_capture"], col).await?; }
    if ev.get("playtest_bundle").is_some() && let (Some(task), Some(ticket)) = (ctx.task, ctx.ticket) {
        let scope = AttachmentScope { project: ctx.project, task, write: false };
        col.err("evidence_manifest.playtest_bundle", playtest::normalize(db, scope, &ticket["kind"], ev).await)?;
    }
    Ok(())
}

fn check_decision_manifest(ctx: &SubmitBodyCtx<'_>, ev: &Value, col: &mut Collector) -> Result<(), Fault> {
    let disallowed = ctx.ticket.zip(ctx.policy).is_some_and(|(t, p)| {
        !(t["kind"] == "question" || (t["assigned_owner"] == true && p["allow_human_decision_evidence"] == true))
    });
    if disallowed {
        col.bad("evidence_manifest.kind", "artifact or source; decision requires a question ticket or owner-assigned ticket allowing human decision evidence")?;
    }
    if validation::text(&ev["decision"]["text"], 64_000).is_err() {
        col.bad("evidence_manifest.decision.text", "non-empty string up to 64000 bytes")?;
    }
    Ok(())
}

async fn check_artifact_refs(db: &mut PgConnection, ctx: &SubmitBodyCtx<'_>, ev: &Value, kind: Option<&str>, col: &mut Collector) -> Result<(), Fault> {
    let Some(rows) = col.inv(validation::array_at(ev, "artifact_refs", "evidence_manifest.artifact_refs", 1_000))? else { return Ok(()); };
    check_artifact_refs_cardinality(kind, rows, col)?;
    if col.inv(manifest::artifact_refs("evidence_manifest.artifact_refs", rows))?.is_none() { return Ok(()); }
    check_artifact_ref_attachments(db, ctx, rows, col).await
}

fn check_artifact_refs_cardinality(kind: Option<&str>, rows: &[Value], col: &mut Collector) -> Result<(), Fault> {
    if kind == Some("artifact") && rows.is_empty() {
        col.stale("evidence_manifest.artifact_refs", "artifact_refs_missing", json!({"minimum_artifact_refs":1}), json!({"artifact_refs":0}), "Attach an artifact and include its ID and digest.")?;
    }
    if kind == Some("decision") && !rows.is_empty() { col.bad("evidence_manifest.artifact_refs", "empty array for kind decision")?; }
    Ok(())
}

async fn check_artifact_ref_attachments(db: &mut PgConnection, ctx: &SubmitBodyCtx<'_>, rows: &[Value], col: &mut Collector) -> Result<(), Fault> {
    let Some(task) = ctx.task else { return Ok(()); };
    let scope = AttachmentScope { project: ctx.project, task, write: false };
    for (i, r) in rows.iter().enumerate() {
        if let Some(aid) = r["artifact_id"].as_str() {
            col.err(&format!("evidence_manifest.artifact_refs[{i}]"), evidence_attachment::attachment(db, scope, aid, &r["sha256"]).await)?;
        }
    }
    Ok(())
}

async fn check_source(db: &mut PgConnection, ctx: &SubmitBodyCtx<'_>, payload: &Value, sc: &Value, col: &mut Collector) -> Result<(), Fault> {
    let Ok(cid) = validation::text(&sc["capture_id"], 512) else { return col.bad("evidence_manifest.source_capture.capture_id", "non-empty capture_id"); };
    let (Some(task), Some(ticket), Some(attempt)) = (ctx.task, ctx.ticket, ctx.attempt) else {
        col.unavailable("source_capture_archive", "Ticket and active attempt required to verify source capture");
        return Ok(());
    };
    let row: Option<(Option<String>, Option<String>, Value)> = sqlx::query_as(
        "SELECT parent_id::text, state, details FROM checklist.workflow_records WHERE project_id=$1 AND task_id=$2 AND id=$3 AND family='source_capture'",
    ).bind(ctx.project).bind(task).bind(cid).fetch_optional(&mut *db).await?;
    let Some((parent, _, d)) = row.filter(|(_, s, _)| s.as_deref() == Some("verified")) else {
        return col.stale("evidence_manifest.source_capture.capture_id", "capture_missing", json!({"capture_id":cid,"attempt_id":attempt.0}), json!({"capture_found":false}), "Run work_source_capture on the current active attempt.");
    };
    if !check_capture_metadata(sc, &d, parent.as_deref(), attempt, col)? { return Ok(()); }
    check_capture_rev_and_archive(db, ctx, (payload, task, ticket), (cid, &d), col).await
}

fn check_capture_metadata(sc: &Value, d: &Value, parent: Option<&str>, attempt: (&str, Option<&str>, Option<i64>, &Value), col: &mut Collector) -> Result<bool, Fault> {
    let (aid, sess, auth_gen, ad) = attempt;
    if parent != Some(aid) {
        col.stale("evidence_manifest.source_capture.capture_id", "capture_attempt_mismatch", json!({"attempt_id":aid}), json!({"attempt_id":parent}), "Run work_source_capture on the current active attempt.")?;
    }
    if validation::exact_sha(&d["sha256"]).is_err() {
        col.stale("evidence_manifest.source_capture", "capture_metadata_invalid", json!({"required_field":"sha256"}), json!({"field_valid":false}), "Run work_source_capture again.")?;
        return Ok(false);
    }
    if d["format"] != SOURCE_CAPTURE_FORMAT { return Ok(false); }
    check_native_capture_binding(sc, d, (sess, auth_gen, ad), col)?;
    Ok(true)
}

fn has_capture_pair(sc: &Value) -> bool {
    sc.as_object().is_some_and(|m| m.len() == 2 && m.contains_key("capture_id") && m.contains_key("sha256"))
}

fn check_native_capture_binding(sc: &Value, d: &Value, binding: (Option<&str>, Option<i64>, &Value), col: &mut Collector) -> Result<(), Fault> {
    let (sess, auth_gen, ad) = binding;
    if !has_capture_pair(sc) { col.bad("evidence_manifest.source_capture", "object with capture_id and sha256")?; }
    else if sc["sha256"] != d["sha256"] {
        col.stale("evidence_manifest.source_capture.sha256", "digest_mismatch", json!({"sha256":d["sha256"]}), json!({"sha256":sc["sha256"]}), "Use the exact sha256 returned by work_source_capture.")?;
    }
    let exp = json!({"session_id":sess,"authorization_generation":auth_gen,"workspace_id":ad["workspace_id"],"workspace_revision":ad["workspace_revision"]});
    let act = json!({"session_id":d["session_id"],"authorization_generation":d["authorization_generation"],"workspace_id":d["workspace_id"],"workspace_revision":d["workspace_revision"]});
    if exp != act {
        col.stale("evidence_manifest.source_capture", "capture_binding_changed", exp, act, "Run work_source_capture for the current session and workspace revision.")?;
    }
    Ok(())
}

async fn check_capture_rev_and_archive(
    db: &mut PgConnection, ctx: &SubmitBodyCtx<'_>, (payload, task, ticket): (&Value, &str, &Value), (cid, d): (&str, &Value), col: &mut Collector,
) -> Result<(), Fault> {
    let up_rev = load_capture_upload_rev(db, ctx.project, task, d).await?;
    check_capture_revisions(payload, ticket, (cid, d, up_rev), col)?;
    check_capture_archive(ctx, cid, col)
}

async fn load_capture_upload_rev(db: &mut PgConnection, project: &str, task: &str, d: &Value) -> Result<Option<i64>, Fault> {
    let Some(oid) = d["archive_object_id"].as_str().and_then(|s| Uuid::parse_str(s).ok()) else { return Ok(None); };
    Ok(sqlx::query_scalar::<_, Option<i64>>(
        "SELECT u.ticket_revision::bigint FROM checklist.uploads u JOIN checklist.objects o ON o.id=u.object_id WHERE o.project_id=$1 AND o.ticket_id=$2 AND o.id=$3 AND u.state='published' AND u.previous_object_id IS NULL AND u.issuer_id=$4",
    ).bind(project).bind(task).bind(oid).bind(d["session_id"].as_str()).fetch_optional(db).await?.flatten())
}

fn acceptance_rev_matches(rec: Option<i64>, acc: i64, up_rev: Option<i64>, cur: i64) -> bool {
    rec == Some(acc) || (rec.is_none() && (up_rev == Some(cur) || acc == 1))
}

fn check_capture_revisions(payload: &Value, ticket: &Value, (cid, d, up_rev): (&str, &Value, Option<i64>), col: &mut Collector) -> Result<(), Fault> {
    let (cur, acc, rec) = (ticket["revision"].as_i64().unwrap_or(1), ticket["acceptance_revision"].as_i64().unwrap_or(1), d["acceptance_revision"].as_i64());
    if !acceptance_rev_matches(rec, acc, up_rev, cur) {
        col.stale("evidence_manifest.source_capture", "acceptance_changed", json!({"acceptance_revision":acc}), json!({"acceptance_revision":rec,"capture_id":cid}), "Take a fresh capture.")?;
    }
    if payload.get("acceptance_revision").is_none() {
        col.err("expected_revision", revision(payload, cur))?;
        if up_rev != Some(cur) {
            col.stale("evidence_manifest.source_capture", "capture_ticket_revision_changed", json!({"ticket_revision":cur}), json!({"ticket_revision":up_rev,"capture_id":cid}), "Read task_context and submit evidence for its current acceptance revision.")?;
        }
    }
    Ok(())
}

fn check_capture_archive(ctx: &SubmitBodyCtx<'_>, cid: &str, col: &mut Collector) -> Result<(), Fault> {
    if !ctx.archive_backend {
        col.unavailable("source_capture_archive", "Source archive storage verifier is unavailable; real write verifies archive bytes.");
    } else if ctx.verified_captures.contains(cid) {
        col.check("source_capture_archive", true, None);
    } else {
        col.stale("evidence_manifest.source_capture", "archive_unverified", json!({"capture_id":cid,"state":"verified"}), json!({"state":"unverified"}), "Run work_source_capture and verify managed storage.")?;
        col.check("source_capture_archive", false, Some("archive_unverified"));
    }
    Ok(())
}
