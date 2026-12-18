//! Read-only review verdict, assessment and rubric preflight (CL-660).
use super::Collector;
use super::review_findings::{check_findings, check_images, check_refs};
use crate::{completion, helpers, playtest, rubric, submit_prepare::db as shared_db, validation};
use checklist_domain::review::Verdict;
use checklist_store_projects::{Actor, Fault};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;

pub struct ReviewBodyCtx<'a> {
    pub project: &'a str, pub task: Option<&'a str>, pub ticket: Option<&'a Value>, pub policy: Option<&'a Value>,
    pub attempt_id: Option<&'a str>, pub gate: Option<&'a str>, pub actor: &'a Actor, pub review_ctx: Option<&'a Value>,
}

pub async fn validate_review_body(db: &mut PgConnection, ctx: &ReviewBodyCtx<'_>, payload: &Value, col: &mut Collector) -> Result<(), Fault> {
    let verdict = check_verdict_checks(db, ctx, payload, col).await?;
    if let Some(rctx) = ctx.review_ctx {
        let (m, c) = (&rctx["target_manifest"], &rctx["review_contract"]);
        let playtest = verdict.is_some_and(|v| playtest::requires_judgments(&m["evidence"], v));
        let (req, before) = (verdict == Some(Verdict::Pass) || playtest, col.error_count());
        check_assessment(db, ctx, (payload, m, c), (verdict, playtest, req), col).await?;
        col.check("review_assessment", col.error_count() == before, None);
        check_rubric(db, ctx, (payload, m, c), (verdict, req), col).await?;
        check_images(db, ctx, (payload, m), verdict, col).await?;
    } else {
        col.unavailable("review_assessment", "Pinned review contract unavailable because target manifest or review request is missing or stale");
        col.unavailable("rubric_evidence", "Rubric evidence check unavailable without target manifest and pinned review contract");
        col.unavailable("inspected_images", "Image inspection check unavailable without target manifest");
    }
    check_findings(db, ctx, payload, verdict, col).await
}

async fn check_verdict_checks(db: &mut PgConnection, ctx: &ReviewBodyCtx<'_>, payload: &Value, col: &mut Collector) -> Result<Option<Verdict>, Fault> {
    let before = col.error_count();
    let verdict = col.err("verdict", validation::verdict(payload).map_err(|c| Fault::Rule(c, json!({"field":"verdict","expected":"valid verdict with matching reason, blocked_on, check, and findings"}))))?;
    if let Some(rows) = col.err("checks", validation::array(payload, "checks", 100).map_err(Fault::code))? {
        for (i, chk) in rows.iter().enumerate() { check_one_check(db, ctx, i, chk, col).await?; }
    }
    check_verdict_extras(db, ctx, payload, verdict, col).await?;
    col.check("verdict_and_checks", col.error_count() == before, None);
    Ok(verdict)
}

async fn check_verdict_extras(db: &mut PgConnection, ctx: &ReviewBodyCtx<'_>, payload: &Value, verdict: Option<Verdict>, col: &mut Collector) -> Result<(), Fault> {
    if payload.get("supersedes_verdict_id").is_some() && let (Some(t), Some(g)) = (ctx.task, ctx.gate) {
        col.err("supersedes_verdict_id", completion::superseded_verdict(db, ctx.project, t, payload, g).await)?;
    }
    if payload.get("release_set").is_some() || payload.get("hold_reason").is_some() { check_release_hold(ctx, payload, verdict, col)?; }
    Ok(())
}

async fn check_one_check(db: &mut PgConnection, ctx: &ReviewBodyCtx<'_>, i: usize, chk: &Value, col: &mut Collector) -> Result<(), Fault> {
    let p = format!("checks[{i}]");
    if !chk.is_object() { return col.bad(&p, "object"); }
    let Some(Some(other)) = col.err(&p, helpers::validate_cause_task(chk, ctx.task.unwrap_or_default()))? else { return Ok(()); };
    let cp = format!("{p}.cause_task_id");
    if let Some(t) = col.err(&cp, shared_db::load_ticket(db, ctx.project, other).await)? && t["purged"] == true { col.code(&cp, "NOT_FOUND")?; }
    Ok(())
}

fn check_release_hold(ctx: &ReviewBodyCtx<'_>, payload: &Value, verdict: Option<Verdict>, col: &mut Collector) -> Result<(), Fault> {
    if verdict != Some(Verdict::Pass) || payload.get("release_set").is_none() { return col.bad("release_set", "non-empty release_set on a pass verdict"); }
    if ctx.policy.is_some_and(|p| p["release_set_holds"] != true) { col.code("release_set", "POLICY_DENIED")?; }
    let rs = col.err("release_set", helpers::text_field(payload, "release_set", 120))?;
    col.err("hold_reason", helpers::text_field(payload, "hold_reason", 4_000))?;
    if let (Some(rs), Some(t)) = (rs, ctx.ticket) && t["release_hold"].is_object() && t["release_hold"]["release_set"] != rs {
        col.code("release_set", "RELEASE_HOLD_ACTIVE")?;
    }
    Ok(())
}

async fn check_assessment(
    db: &mut PgConnection, ctx: &ReviewBodyCtx<'_>, (payload, m, c): (&Value, &Value, &Value),
    (verdict, playtest, req): (Option<Verdict>, bool, bool), col: &mut Collector,
) -> Result<(), Fault> {
    let Some(a) = payload.get("review_assessment") else {
        if req { col.code("review_assessment", "REVIEW_ASSESSMENT_REQUIRED")?; }
        return Ok(());
    };
    check_assessment_header(a, m, c, playtest, col)?;
    check_assessment_evidence_refs(db, ctx, (payload, m, a), req, col).await?;
    check_sections(db, ctx, (m, c, a), verdict, col).await
}

fn check_assessment_header(a: &Value, m: &Value, c: &Value, playtest: bool, col: &mut Collector) -> Result<(), Fault> {
    let mid = m["id"].as_str().unwrap_or_default();
    let (manifest_ok, contract_ok) = (a["target_manifest_id"] == mid, a["contract_sha256"] == c["sha256"]);
    if !manifest_ok {
        col.push_fault("review_assessment.target_manifest_id", Fault::Rule("REVIEW_ASSESSMENT_REQUIRED", json!({"field":"review_assessment.target_manifest_id","expected":mid})), None)?;
    }
    if !contract_ok {
        col.push_fault("review_assessment.contract_sha256", Fault::Rule("REVIEW_ASSESSMENT_REQUIRED", json!({"field":"review_assessment.contract_sha256","expected":c["sha256"]})), None)?;
    }
    if manifest_ok && contract_ok { col.err("review_assessment", helpers::validate_assessment_shape(a, mid, &c["sha256"]))?; }
    col.err("review_assessment.acceptance", playtest::validate_judgments(playtest, a, false))?;
    Ok(())
}

async fn check_assessment_evidence_refs(
    db: &mut PgConnection, ctx: &ReviewBodyCtx<'_>, (payload, m, a): (&Value, &Value, &Value), req: bool, col: &mut Collector,
) -> Result<(), Fault> {
    if !check_refs(db, ctx, m, a.get("evidence_refs"), ("review_assessment.evidence_refs", None), col).await? && req {
        col.code("review_assessment.evidence_refs", "REVIEW_ASSESSMENT_INCOMPLETE")?;
    }
    for (i, chk) in validation::array(payload, "checks", 100).unwrap_or(&[]).iter().enumerate() {
        let p = format!("checks[{i}].evidence_refs");
        if !check_refs(db, ctx, m, chk.get("evidence_refs"), (&p, None), col).await? { col.code(&p, "REVIEW_ASSESSMENT_INCOMPLETE")?; }
    }
    Ok(())
}

async fn check_sections(db: &mut PgConnection, ctx: &ReviewBodyCtx<'_>, (m, c, a): (&Value, &Value, &Value), verdict: Option<Verdict>, col: &mut Collector) -> Result<(), Fault> {
    for sec in ["acceptance", "project_requirements"] {
        let (rows, want) = (validation::array(a, sec, 1_000).unwrap_or(&[]), validation::distinct(validation::array(c, sec, 1_000).unwrap_or(&[]), "id").unwrap_or_default());
        if validation::distinct(rows, "requirement_id").ok().as_ref() != Some(&want) { col.code(&format!("review_assessment.{sec}"), "REVIEW_ASSESSMENT_INCOMPLETE")?; }
        for (i, row) in rows.iter().enumerate() { check_row(db, ctx, m, row, (&format!("review_assessment.{sec}[{i}]"), verdict), col).await?; }
    }
    check_instruction_coverage(db, ctx, m, (c, a, verdict), col).await
}

async fn check_instruction_coverage(db: &mut PgConnection, ctx: &ReviewBodyCtx<'_>, m: &Value, (c, a, verdict): (&Value, &Value, Option<Verdict>), col: &mut Collector) -> Result<(), Fault> {
    let (inst, cov, add) = (validation::array(c, "project_instruction_refs", 1_000).unwrap_or(&[]), validation::array(a, "instruction_coverage", 1_000).unwrap_or(&[]), validation::array(a, "additional_requirements", 100).unwrap_or(&[]));
    if !instruction_coverage_complete(a, inst, cov, add) { col.code("review_assessment", "REVIEW_ASSESSMENT_INCOMPLETE")?; }
    for (i, row) in add.iter().enumerate() {
        let p = format!("review_assessment.additional_requirements[{i}]");
        col.err(&format!("{p}.requirement"), helpers::text_field(row, "requirement", 16_000))?;
        col.err(&format!("{p}.source"), helpers::text_field(row, "source", 4_000))?;
        check_row(db, ctx, m, row, (&p, verdict), col).await?;
    }
    Ok(())
}

fn instruction_coverage_complete(a: &Value, inst: &[Value], cov: &[Value], add: &[Value]) -> bool {
    let (exp_s, cov_s): (BTreeSet<_>, BTreeSet<_>) = (inst.iter().map(Value::to_string).collect(), cov.iter().map(Value::to_string).collect());
    a["all_applicable_project_requirements_assessed"] == true && exp_s == cov_s && cov.len() == inst.len() && (inst.is_empty() || !add.is_empty())
}

async fn check_row(db: &mut PgConnection, ctx: &ReviewBodyCtx<'_>, m: &Value, row: &Value, (path, verdict): (&str, Option<Verdict>), col: &mut Collector) -> Result<(), Fault> {
    if !helpers::text_field(row, "result", 30).is_ok_and(|r| matches!(r, "pass" | "fail" | "blocked" | "not_applicable") && !(verdict == Some(Verdict::Pass) && matches!(r, "fail" | "blocked"))) {
        col.code(&format!("{path}.result"), "REVIEW_ASSESSMENT_INCOMPLETE")?;
    }
    col.err(&format!("{path}.rationale"), helpers::text_field(row, "rationale", 8_000))?;
    check_refs(db, ctx, m, row.get("evidence_refs"), (&format!("{path}.evidence_refs"), None), col).await?;
    Ok(())
}

async fn check_rubric(
    db: &mut PgConnection, ctx: &ReviewBodyCtx<'_>, (payload, m, c): (&Value, &Value, &Value), (verdict, req): (Option<Verdict>, bool), col: &mut Collector,
) -> Result<(), Fault> {
    if !req && payload.get("review_assessment").is_none() { col.check("rubric_evidence", true, None); return Ok(()); }
    let (Some(a), Some(aid), Some(task)) = (payload.get("review_assessment"), ctx.attempt_id, ctx.task) else {
        col.unavailable("rubric_evidence", "Active review attempt and review_assessment required for rubric evaluation");
        return Ok(());
    };
    let (before, scope) = (col.error_count(), rubric::RubricScope {
        project: ctx.project, task, write: false, attempt_id: aid, actor_issuer: &ctx.actor.issuer,
        manifest_id: m["id"].as_str().unwrap_or_default(), manifest_details: m, contract: c,
    });
    if let Some(st) = col.err("review_assessment.evidence_refs", rubric::assess(db, &scope, validation::array(a, "evidence_refs", 100).unwrap_or(&[])).await)?
        && verdict == Some(Verdict::Pass) && rubric::has_gaps(&st)
    {
        col.push_fault("review_assessment.evidence_refs", Fault::Rule("REVIEW_EVIDENCE_MISSING", st), None)?;
    }
    col.check("rubric_evidence", col.error_count() == before, None);
    Ok(())
}
